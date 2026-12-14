use std::net::{IpAddr, Ipv4Addr};

use camino::Utf8PathBuf;
use color_eyre::Result;
use color_eyre::eyre::{Context, eyre};
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error};
use url::Url;

use crate::entities::{self};
use crate::executor::config::{self, PacmanRepo};
use crate::{executor, git};
use crate::{queries, storage};

pub async fn build(
    db: DatabaseConnection,
    build: entities::builds::WithIterationAndBuildspace,
    data_dir: Option<Utf8PathBuf>,
    api_server_url: Url,
    cancellation_token: CancellationToken,
) -> () {
    let result = try_build(&db, &build, data_dir, api_server_url, cancellation_token).await;

    // Build failures inside the VM will already be caught downstream;
    // In case something goes wrong with creating the VM etc., reset the "dispatched_to" status
    // so we'll retry dispatching it later on.
    // This matches our behavior when creating gitlab pipelines
    if let Err(e) = result {
        error!("Could not run local build: {e}");
        let _ = queries::builds::update_dispatched_to(build.id, None)
            .exec(&db)
            .await;
    }
}

/// Run a build locally
pub async fn try_build(
    db: &DatabaseConnection,
    build: &entities::builds::WithIterationAndBuildspace,
    data_dir: Option<Utf8PathBuf>,
    api_server_url: Url,
    cancellation_token: CancellationToken,
) -> Result<()> {
    // Prepare project build dir
    let package_source_dir = storage::package_source_dir(&data_dir, build.pkgbase.clone())?;
    let build_dir = camino_tempfile::Builder::new()
        .prefix("buildbtw-build-dir-")
        .tempdir()?;
    git::shallow_clone_local_repo_for_build(
        package_source_dir,
        build_dir.path().to_path_buf(),
        build.commit_hash.clone(),
    )
    .await?;

    // Upload API config
    let tx = crate::db::begin_immediate(db).await?;
    let token = queries::sessions::upsert_system_user_api_token(&tx).await?;
    let api_config = Some(config::RunBuildScriptApiConfig {
        api_server_url: api_server_url.clone(),
        api_token: token.secret_token.0,
        build_id: build.id.0,
    });
    tx.0.commit().await?;

    debug!(?build.pkgbase, ?build.architecture, "Running build");
    let mut server_url_in_vm = api_server_url.clone();
    server_url_in_vm
        .set_ip_host(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2)))
        .map_err(|()| eyre!("Cannot set host of base URL"))?;
    executor::run::build_script(
        100,
        config::RunBuildScript {
            ci_project_dir: build_dir.path().to_path_buf(),
            architecture: build.architecture,
            // TODO: This currently taints all artifacts built locally at all times. This is a safe
            // default for now but perhaps we want to allow for locally built artifacts to be
            // publishable later on?
            taint_build_artifacts: true,
            pacman_repository: Some(PacmanRepo {
                buildspace: build.iteration.buildspace.name.clone(),
                iteration: build.iteration.sequence,
                architecture: build.architecture,
                pacman_repository_base_url: server_url_in_vm,
            }),
            api_config,
        },
        cancellation_token,
    )
    .await
    .wrap_err(format!(
        "Failed to build {} ({})",
        build.pkgbase, build.architecture
    ))?;

    Ok(())
}
