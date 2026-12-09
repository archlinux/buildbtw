use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use alpm_package::Package;
use alpm_pkginfo::package_info::PackageInfo;
use alpm_types::PackageType;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::response::Response;
use axum::{Json, extract::Query};
use camino::Utf8Path;
use color_eyre::eyre::Context;
use color_eyre::eyre::OptionExt;
use reqwest::header;
use sea_orm::PaginatorTrait;
use sea_orm::TransactionTrait;
use tokio::fs::{self, OpenOptions};
use tokio_util::io::ReaderStream;
use tracing::debug;
use tracing::warn;

use crate::input;
use crate::pacman_repository::pacman_repo_add;
use crate::permissions;
use crate::server_state::ServerState;
use crate::{api, entities, response_error::ResponseError};
use crate::{builds, from_request, package, storage};
use crate::{db, queries, response_error::ResponseResult};

pub async fn list(
    _: api::builds::List,
    Query(api::builds::ListQuery {
        buildspace: buildspace_name,
        iteration: iteration_sequence,
        architecture,
        pkgbase,
        status,
        max_results,
    }): Query<api::builds::ListQuery>,
    db::Tx(tx): db::Tx,
) -> ResponseResult<Json<api::builds::ListBuildsResponse>> {
    let buildspace = queries::buildspaces::by_name(buildspace_name)
        .one(&tx)
        .await?
        .ok_or(ResponseError::NotFound("buildspace".to_string()))?;

    let iteration: entities::iterations::Model = if let Some(sequence) = iteration_sequence {
        queries::iterations::by_sequence(buildspace.id, sequence)
    } else {
        queries::iterations::newest_for_buildspace(buildspace.id)
    }
    .one(&tx)
    .await?
    .ok_or(ResponseError::NotFound("iteration".to_string()))?;

    let builds = queries::builds::list(
        iteration.id,
        architecture,
        pkgbase.clone(),
        status,
        max_results,
    )
    .all(&tx)
    .await?
    .into_iter()
    .map(Into::into)
    .collect();

    let total_build_count =
        queries::builds::list(iteration.id, architecture, pkgbase, status, None)
            .count(&tx)
            .await?;

    Ok(Json(api::builds::ListBuildsResponse {
        total_build_count,
        builds,
    }))
}

pub async fn get(
    api::builds::Get { id: build_id }: api::builds::Get,
    Query(api::builds::GetQuery {}): Query<api::builds::GetQuery>,
    db::Tx(tx): db::Tx,
) -> ResponseResult<Json<api::builds::GetBuildResponse>> {
    let build = queries::builds::by_id(build_id.into())
        .one(&tx)
        .await?
        .ok_or_else(|| ResponseError::NotFound(format!("Build with id {build_id}")))?;

    Ok(Json(api::builds::GetBuildResponse {
        build: build.into(),
    }))
}

pub async fn set_status(
    path: api::builds::SetStatus,
    auth_user: from_request::AuthUser,
    db::TxImmediate(tx): db::TxImmediate,
    Json(body): Json<input::builds::SetStatus>,
) -> ResponseResult<()> {
    permissions::builds::check_set_status(&auth_user)?;

    let build_id = path.id;
    let build = queries::builds::load_by_id(build_id.into())
        .with((entities::iterations::Entity, entities::buildspaces::Entity))
        .one(&tx)
        .await?
        .ok_or_else(|| ResponseError::NotFound(format!("Build with id {build_id}")))?;

    // Check build status transition
    let status = body.status;
    let valid_transition = match build.status {
        package::BuildStatus::Scheduled => status == package::BuildStatus::Building,
        // Built is set exclusively by the artifact upload verifier
        package::BuildStatus::Building => status == package::BuildStatus::Failed,
        _ => false,
    };
    if !valid_transition {
        let build_status = build.status;
        return Err(ResponseError::UnprocessableEntity(
            format!(
                "Build status in wrong state, cannot transition from {build_status} to {status}"
            )
            .to_string(),
        ));
    }

    // Update the build status.
    queries::builds::update_build_status(build.id, status)
        .exec(&tx)
        .await?;
    tx.commit().await?;

    Ok(())
}

#[allow(clippy::too_many_lines)]
pub async fn upload_package(
    _: api::builds::UploadPackage,
    Query(api::builds::UploadPackageQuery { build_id, pkgname }): Query<
        api::builds::UploadPackageQuery,
    >,
    State(server_state): State<ServerState>,
    auth_user: from_request::AuthUser,
    db::Tx(tx): db::Tx,
    request: Request,
) -> ResponseResult<()> {
    permissions::builds::check_upload_package(&auth_user)?;

    let build =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build_id.into()))
            .require_one(&tx)
            .await?;

    // Required database metadata has been read, commit transaction to release locks before streaming data.
    tx.commit().await?;

    // The provided `pkgname` is either one of the expected packages of the `build` or a debug
    // package of one of them. Debug packages are generated by makepkg (and might not even exist at
    // all) and cannot be declared before the build has run, so we'll have to infer them from the declared package
    // names.
    let declared_filename = build.pkgnames_filenames.0.get(&pkgname);
    let is_debug_package = declared_filename.is_none();
    let filename = match declared_filename {
        Some(filename) => filename.clone(),
        // Check if the pkgname is a debug variant of one of the pkgnames we expect to be uploaded
        None => package::base_package_of_debug_package(&pkgname)
            .and_then(|base| build.pkgnames_filenames.0.get(&base))
            .and_then(|base_file_name| package::debug_package_file_name(&pkgname, base_file_name))
            .ok_or_else(|| {
                ResponseError::UnprocessableEntity(format!(
                    "Build package '{pkgname}' not expected"
                ))
            })?,
    };
    debug!("Received data stream for build_id {build_id} pkgname {pkgname} filename {filename}");

    // Create destination directory
    let dest_dir = builds::build_repo_path(
        &build.iteration.buildspace.name,
        build.iteration.sequence,
        &build.architecture,
        &server_state.data_dir,
    )?;
    fs::create_dir_all(dest_dir.as_std_path())
        .await
        .wrap_err_with(|| format!("Failed to create build artifact dir {dest_dir}"))?;

    // Abort if artifact has already been uploaded
    let dest = dest_dir.join(&filename);
    if dest.exists() {
        warn!("Build artifact {dest:#?} has already been uploaded");
        return Err(ResponseError::Conflict(
            "Build artifact already exists".into(),
        ));
    }

    // Create temporary destination directory
    let artifact_tmp_path = storage::data_tmp_dir(&server_state.data_dir)
        .wrap_err("Failed to get artifact tmp storage path")?;
    fs::create_dir_all(&artifact_tmp_path)
        .await
        .wrap_err_with(|| format!("Failed to create build artifact tmp dir {artifact_tmp_path}"))?;

    // Write uploaded body data to temp file and atomically move to destination
    let named_temp_dir = camino_tempfile::Builder::new()
        .prefix("buildbtw-artifact-upload-")
        .tempdir_in(&artifact_tmp_path)?;
    let temp_file = named_temp_dir.path().join(&filename);
    fs::File::create(&temp_file).await?;
    crate::web::utils::stream_to_file(
        &temp_file,
        &mut OpenOptions::new(),
        request.into_body().into_data_stream(),
    )
    .await
    .wrap_err_with(|| format!("Failed to write artifact to {temp_file:?}"))?;

    // Check uploaded file validity and metadata. Don't expect a full file validation,
    // just checking basic expectations like the pkgname and extract version to avoid
    // accidental uploads.
    let package = Package::try_from(temp_file.as_std_path())?;
    let PackageInfo::V2(pkginfo) = package.read_pkginfo()? else {
        return Err(ResponseError::UnprocessableEntity(
            "Unsupported PKGINFO version, expected v2".into(),
        ))?;
    };
    if pkgname != package::Name::from(pkginfo.pkgname.clone()) {
        return Err(ResponseError::UnprocessableEntity(format!(
            "Package tarball pkgname '{}' does not match expected pkgname '{}'",
            pkginfo.pkgname, pkgname
        )));
    }
    if build.version != package::Version::from(pkginfo.pkgver.clone()) {
        return Err(ResponseError::UnprocessableEntity(format!(
            "Package tarball pkgver '{:?}' does not match expected pkgver '{:?}'",
            pkginfo.pkgver, build.version
        )));
    }
    if is_debug_package && pkginfo.xdata.pkg_type() != PackageType::Debug {
        return Err(ResponseError::UnprocessableEntity(format!(
            "Package tarball pkgtype for pkgname '{}' must be debug",
            pkginfo.pkgname
        )));
    }

    // Ensure consistent permissions as used for mirrorlist by default without relying on umask
    fs::set_permissions(&temp_file, std::fs::Permissions::from_mode(0o644))
        .await
        .wrap_err_with(|| format!("Failed to set permissions for temp artifact {temp_file:?}"))?;

    // Rename temporary file to final destination
    fs::rename(&temp_file, &dest)
        .await
        .wrap_err_with(|| format!("Failed to rename artifact from {temp_file:?} to {dest}"))?;

    // Add build artifact to pacman database repo.
    // Debug packages aren't added to the pacman repo.
    if pkginfo.xdata.pkg_type() != PackageType::Debug {
        pacman_repo_add(
            &build.iteration.buildspace.name,
            build.iteration.sequence,
            &build.architecture,
            &[dest],
            &server_state.data_dir,
        )
        .await?;
    }

    // Update build status if all artifacts were uploaded and exist in the storage
    if builds::build_fully_uploaded(&build, &server_state.data_dir) {
        let tx = server_state.db.begin().await?;
        queries::builds::update_build_status(build_id.into(), package::BuildStatus::Built)
            .exec(&tx)
            .await?;
        tx.commit().await?;
    }

    Ok(())
}

pub async fn download_package(
    _: api::builds::DownloadPackage,
    Query(api::builds::DownloadPackageQuery { build_id, pkgname }): Query<
        api::builds::DownloadPackageQuery,
    >,
    State(server_state): State<ServerState>,
    db::Tx(tx): db::Tx,
) -> ResponseResult<Response> {
    let build =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build_id.into()))
            .one(&tx)
            .await?
            .ok_or_else(|| ResponseError::NotFound(format!("Build with id {build_id}")))?;

    let filename = build.pkgnames_filenames.0.get(&pkgname).ok_or_else(|| {
        ResponseError::NotFound(format!("Package '{pkgname}' not found in build"))
    })?;

    // Resolve and open build artifact path
    let package_path = builds::build_artifact_path(&build, &pkgname, &server_state.data_dir)?;
    let file = fs::File::open(&package_path)
        .await
        .map_err(|_e| ResponseError::Conflict("Build artifact not uploaded yet".into()))?;
    let len = file.metadata().await?.len();
    debug!(
        "Downloading {len} bytes from build-id {build_id} pkgname {pkgname} filename {filename}",
    );

    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, len)
        .header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{filename:?}\""))
                .wrap_err("Invalid filename for header value")?,
        )
        .body(Body::from_stream(ReaderStream::new(file)))
        .wrap_err("Failed to build response stream")?)
}

pub async fn upload_log(
    api::builds::UploadLog { id: build_id }: api::builds::UploadLog,
    Query(api::builds::UploadLogQuery {}): Query<api::builds::UploadLogQuery>,
    State(server_state): State<ServerState>,
    auth_user: from_request::AuthUser,
    db::Tx(tx): db::Tx,
    request: Request,
) -> ResponseResult<()> {
    permissions::builds::check_upload_log(&auth_user)?;

    let build =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build_id.into()))
            .one(&tx)
            .await?
            .ok_or_else(|| ResponseError::NotFound(format!("Build with id {build_id}")))?;

    // Required database metadata has been read, commit transaction to release locks before streaming data.
    tx.commit().await?;
    debug!("Received log data stream for build_id {build_id}",);

    // Abort if artifact has already been uploaded
    let dest = builds::build_log_path(&build, &server_state.data_dir)?;
    if dest.exists() {
        warn!("Build log {dest:#?} has already been uploaded");
        return Err(ResponseError::Conflict("Build log already exists".into()));
    }

    // Create destination directory
    let dest_dir = &dest
        .parent()
        .ok_or_eyre("Failed to get parent path from build log path")?;
    fs::create_dir_all(dest_dir)
        .await
        .wrap_err_with(|| format!("Failed to create build log dir {dest_dir}"))?;

    // Signal concurrent downloads the real EOF after uploading finished
    let (upload_finished_tx, upload_finished_rx) = tokio::sync::watch::channel(false);
    server_state
        .build_log_upload
        .write()
        .await
        .insert(build.id.0, Arc::new(upload_finished_rx));

    // Write uploaded body data to destination
    fs::File::create(&dest).await?;
    let stream_result = crate::web::utils::stream_to_file(
        &dest,
        &mut OpenOptions::new(),
        request.into_body().into_data_stream(),
    )
    .await
    .wrap_err_with(|| format!("Failed to write build log to {dest:?}"));

    // Signal upload finished
    upload_finished_tx.send_replace(true);
    server_state
        .build_log_upload
        .write()
        .await
        .remove(&build.id.0);
    stream_result?;

    Ok(())
}

pub async fn download_log(
    api::builds::DownloadLog { id: build_id }: api::builds::DownloadLog,
    Query(api::builds::DownloadLogQuery {}): Query<api::builds::DownloadLogQuery>,
    State(server_state): State<ServerState>,
    db::Tx(tx): db::Tx,
) -> ResponseResult<Response> {
    let build =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build_id.into()))
            .one(&tx)
            .await?
            .ok_or_else(|| ResponseError::NotFound(format!("Build with id {build_id}")))?;

    // Resolve and open build artifact path
    let log_path = builds::build_log_path(&build, &server_state.data_dir)?;
    let file = fs::File::open(&log_path)
        .await
        .map_err(|_e| ResponseError::Conflict("Build log not uploaded yet".into()))?;
    let filename = log_path
        .file_name()
        .ok_or_else(|| ResponseError::InternalServer("Log file has no filename".into()))?;
    debug!("Downloading build log from build-id {build_id}",);

    // Get upload signal to indicate EOF when the log is still being uploaded
    let upload_signal = server_state
        .build_log_upload
        .read()
        .await
        .get(&build.id.0)
        .cloned();
    let log_upload_finished = move || match &upload_signal {
        // No shared signal exists, content on disk is final
        None => true,
        // Check for completion or closed channel
        Some(rx) => *rx.borrow() || rx.has_changed().is_err(),
    };

    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("inline; filename=\"{filename:?}\""))
                .wrap_err("Invalid filename for header value")?,
        )
        .body(Body::from_stream(crate::web::utils::tail_file_stream(
            file,
            log_upload_finished,
        )))
        .wrap_err("Failed to build response stream")?)
}

pub async fn serve_repo_file(
    api::builds::ServeRepoFile {
        buildspace,
        iteration,
        architecture,
        filename,
    }: api::builds::ServeRepoFile,
    Query(api::builds::ServeRepoFileQuery {}): Query<api::builds::ServeRepoFileQuery>,
    State(server_state): State<ServerState>,
    db::Tx(_tx): db::Tx,
) -> ResponseResult<Response> {
    // Check the repo directory has not been escaped
    if Utf8Path::new(&filename).file_name() != Some(filename.as_str()) {
        return Err(ResponseError::BadRequest("Invalid filename".into()));
    }

    let repo_path = builds::build_repo_path(
        &buildspace,
        iteration,
        &architecture,
        &server_state.data_dir,
    )?
    .join(&filename);
    debug!("Opening {filename} at {repo_path}");

    let file = fs::File::open(&repo_path)
        .await
        .map_err(|_e| ResponseError::NotFound("Pacman repo DB not found".into()))?;
    let len = file.metadata().await?.len();

    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, len)
        .header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!("attachment; filename=\"{filename:?}\""))
                .wrap_err("Invalid filename for header value")?,
        )
        .body(Body::from_stream(ReaderStream::new(file)))
        .wrap_err("Failed to build response stream")?)
}
