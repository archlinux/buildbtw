use std::collections::HashSet;

use alpm_types::PackageType;
use buildbtw::api;
use buildbtw::buildspace;
use buildbtw::entities;
use buildbtw::input;
use buildbtw::package;
use buildbtw::pacman_repository;
use buildbtw::queries;
use camino::{Utf8Path, Utf8PathBuf};
use color_eyre::eyre::OptionExt;
use color_eyre::eyre::Result;
use reqwest::StatusCode;
use rstest::rstest;
use sea_orm::TransactionTrait;
use uuid::Uuid;

use crate::factories;
use crate::test_ctx::{TestCtx, ctx};

/// List builds with various status filters, when no builds exist yet
#[rstest]
#[case(Some(package::BuildStatus::Building))]
#[case(Some(package::BuildStatus::Pending))]
#[case(Some(package::BuildStatus::Built))]
#[case(Some(package::BuildStatus::Failed))]
#[case(Some(package::BuildStatus::Blocked))]
#[case(Some(package::BuildStatus::Scheduled))]
#[case(None)]
#[tokio::test]
async fn test_list_builds_by_status_empty(
    #[case] status: Option<package::BuildStatus>,
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let tx = ctx.state.db.begin().await?;
    let (buildspace, _) = factories::buildspace_with_iteration(&tx, "target").await?;
    tx.commit().await?;

    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: None,
            architecture: None,
            pkgbase: None,
            status,
            max_results: None,
        })
        .await;

    response.assert_status_ok();
    let body: api::builds::ListBuildsResponse = response.json();
    assert!(
        body.builds.is_empty(),
        "Should return no builds because none exist"
    );
    assert_eq!(body.total_build_count, 0);

    Ok(())
}

/// List builds for an existing namespace
#[rstest]
// Only test the "pending" status since that's what builds get when they don't have dependencies
#[case(Some(package::BuildStatus::Pending))]
#[case(None)]
#[tokio::test]
async fn test_list_builds_by_status_and_namespace(
    #[case] status: Option<package::BuildStatus>,
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let tx = ctx.state.db.begin().await?;
    let (_, other_iteration) = factories::buildspace_with_iteration(&tx, "other").await?;
    factories::build(&tx, other_iteration.id, "other_build").await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "target").await?;
    let build_one = factories::build(&tx, iteration.id, "one").await?;
    let build_two = factories::build(&tx, iteration.id, "two").await?;
    tx.commit().await?;

    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: None,
            architecture: None,
            pkgbase: None,
            status,
            max_results: None,
        })
        .await;

    response.assert_status_ok();
    let body: api::builds::ListBuildsResponse = response.json();
    assert!(!body.builds.is_empty(), "Should return some builds");
    assert_eq!(body.builds.len(), 2);
    assert_eq!(body.total_build_count, 2);

    let build_ids: HashSet<_> = body.builds.into_iter().map(|build| build.id).collect();
    let expected_ids = HashSet::from([build_one.id.into(), build_two.id.into()]);
    assert_eq!(build_ids, expected_ids);

    Ok(())
}

/// Check that the max_results filter limits the number of results when listing builds.
#[rstest]
#[tokio::test]
async fn test_list_builds_max_results(#[future(awt)] ctx: TestCtx) -> Result<()> {
    // Create buildspace, iteration, and three builds
    let tx = ctx.state.db.begin().await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "buildspace").await?;
    factories::build(&tx, iteration.id, "one").await?;
    factories::build(&tx, iteration.id, "two").await?;
    factories::build(&tx, iteration.id, "three").await?;
    tx.commit().await?;

    // Get the builds limited to two max_results
    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: None,
            architecture: None,
            pkgbase: None,
            status: None,
            max_results: Some(2),
        })
        .await;

    // Check that we got two builds
    response.assert_status_ok();
    let body: api::builds::ListBuildsResponse = response.json();
    assert!(!body.builds.is_empty(), "Should return at least one build");
    assert_eq!(body.builds.len(), 2);
    assert_eq!(body.total_build_count, 3);

    Ok(())
}

/// Check that the total_count field is correct when listing builds.
#[rstest]
#[case::more_builds_than_max_results(3, Some(2))]
#[case::less_builds_than_max_results(2, Some(5))]
#[case::no_max_results(3, None)]
#[tokio::test]
async fn test_list_builds_total_count(
    #[case] total_builds: usize,
    #[case] max_results: Option<u64>,
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    // Create buildspace, iteration and `factories::builds` builds.
    let tx = ctx.state.db.begin().await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "buildspace").await?;
    let pkg_names = ["one", "two", "three"];
    for pkgbase in &pkg_names[..total_builds] {
        factories::build(&tx, iteration.id, pkgbase).await?;
    }
    tx.commit().await?;

    // Query the backend
    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: None,
            architecture: None,
            pkgbase: None,
            status: None,
            max_results,
        })
        .await;

    // Check that the total build count matches the number of builds created
    response.assert_status_ok();
    let body: api::builds::ListBuildsResponse = response.json();
    assert_eq!(
        body.total_build_count, total_builds as u64,
        "total_build_count should equal the total number of builds in the DB"
    );

    Ok(())
}

/// Check that by default, only builds from the latest iteration are returned.
#[rstest]
#[tokio::test]
async fn test_list_builds_defaults_to_latest_iteration(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let tx = ctx.state.db.begin().await?;

    // Create builds we don't want to see
    let (buildspace, older_iteration) = factories::buildspace_with_iteration(&tx, "target").await?;
    factories::build(&tx, older_iteration.id, "old_pkg").await?;

    // Create latest iteration with builds we want to see
    let latest_iteration = queries::iterations::insert(
        buildspace.id.0,
        2,
        Vec::new().into(),
        entities::iterations::NewIterationReason::CreatedByUser,
    )
    .exec_with_returning(&tx)
    .await?;
    let latest_build_one = factories::build(&tx, latest_iteration.id, "new_pkg_one").await?;
    let latest_build_two = factories::build(&tx, latest_iteration.id, "new_pkg_two").await?;
    tx.commit().await?;

    // Send request
    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: None,
            architecture: None,
            pkgbase: None,
            status: None,
            max_results: None,
        })
        .await;

    response.assert_status_ok();

    // Check that the expected builds were returned
    let body: api::builds::ListBuildsResponse = response.json();

    let returned_ids: HashSet<_> = body.builds.iter().map(|b| b.id).collect();
    let expected_ids: HashSet<_> =
        HashSet::from([latest_build_one.id.into(), latest_build_two.id.into()]);
    assert_eq!(
        returned_ids, expected_ids,
        "Only latest iteration builds should be returned"
    );
    assert_eq!(body.total_build_count, 2);

    Ok(())
}

/// Check that filtering by iteration only returns builds from that iteration.
#[rstest]
#[tokio::test]
async fn test_list_builds_for_specific_iteration(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let tx = ctx.state.db.begin().await?;

    // Create target iteration
    let (buildspace, target_iteration) =
        factories::buildspace_with_iteration(&tx, "target").await?;
    let build_1a = factories::build(&tx, target_iteration.id, "pkg_1a").await?;
    let build_1b = factories::build(&tx, target_iteration.id, "pkg_1b").await?;

    // Create latest iteration
    let other_iteration = queries::iterations::insert(
        buildspace.id.0,
        2,
        Vec::new().into(),
        entities::iterations::NewIterationReason::CreatedByUser,
    )
    .exec_with_returning(&tx)
    .await?;
    factories::build(&tx, other_iteration.id, "pkg_2a").await?;

    tx.commit().await?;

    // Act
    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: Some(target_iteration.sequence),
            architecture: None,
            pkgbase: None,
            status: None,
            max_results: None,
        })
        .await;

    response.assert_status_ok();

    // Check that the expected builds were returned
    let body: api::builds::ListBuildsResponse = response.json();

    assert_eq!(body.builds.len(), 2);
    assert_eq!(body.total_build_count, 2);

    let expected_ids: HashSet<_> = HashSet::from([build_1a.id.into(), build_1b.id.into()]);

    let returned_ids: HashSet<_> = body.builds.iter().map(|b| b.id).collect();
    assert_eq!(
        returned_ids, expected_ids,
        "Only builds from iteration 1 should be returned"
    );

    Ok(())
}

/// List builds by architecture
#[rstest]
#[case(Some(package::BuildArchitecture::X86_64))]
#[case(Some(package::BuildArchitecture::X86_64V3))]
#[case(None)]
#[tokio::test]
async fn test_list_builds_by_architecture(
    #[case] architecture: Option<package::BuildArchitecture>,
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    use std::collections::HashMap;

    let tx = ctx.state.db.begin().await?;
    let (_, other_iteration) = factories::buildspace_with_iteration(&tx, "other").await?;
    factories::build(&tx, other_iteration.id, "other_build").await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "target").await?;

    let build_one = factories::build_with_architecture(
        &tx,
        iteration.id,
        "one",
        package::BuildArchitecture::X86_64,
    )
    .await?;
    let build_two = factories::build_with_architecture(
        &tx,
        iteration.id,
        "two",
        package::BuildArchitecture::X86_64V3,
    )
    .await?;

    tx.commit().await?;

    let mut builds = HashMap::new();
    builds.insert(build_one.architecture, build_one.clone());
    builds.insert(build_two.architecture, build_two.clone());

    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: None,
            architecture,
            pkgbase: None,
            status: None,
            max_results: None,
        })
        .await;

    response.assert_status_ok();
    let body: api::builds::ListBuildsResponse = response.json();
    assert!(!body.builds.is_empty(), "Should return some builds");

    let build_ids: HashSet<_> = body.builds.iter().map(|build| build.id).collect();
    if let Some(architecture) = architecture {
        assert_eq!(body.builds.len(), 1);
        assert_eq!(body.total_build_count, 1);

        let expected_ids = HashSet::from([builds
            .get(&architecture)
            .ok_or_eyre("No build for architecture")?
            .id
            .into()]);
        assert_eq!(build_ids, expected_ids);
    } else {
        assert_eq!(body.builds.len(), 2);
        assert_eq!(body.total_build_count, 2);

        let expected_ids = HashSet::from([build_one.id.into(), build_two.id.into()]);
        assert_eq!(build_ids, expected_ids);
    }

    Ok(())
}

/// List builds by pkgbase
#[rstest]
#[tokio::test]
async fn test_list_builds_by_pkgbase(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let expected_pkgbase = "one";

    let tx = ctx.state.db.begin().await?;
    let (_, other_iteration) = factories::buildspace_with_iteration(&tx, "other").await?;
    factories::build(&tx, other_iteration.id, "other_build").await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "target").await?;

    let build_one = factories::build_with_architecture(
        &tx,
        iteration.id,
        expected_pkgbase,
        package::BuildArchitecture::X86_64,
    )
    .await?;
    let build_two = factories::build_with_architecture(
        &tx,
        iteration.id,
        expected_pkgbase,
        package::BuildArchitecture::X86_64V3,
    )
    .await?;
    let _other_build = factories::build_with_architecture(
        &tx,
        iteration.id,
        "other",
        package::BuildArchitecture::X86_64,
    )
    .await?;

    tx.commit().await?;

    let response = ctx
        .server
        .typed_get(&api::builds::List {})
        .add_query_params(api::builds::ListQuery {
            buildspace: buildspace.name,
            iteration: None,
            architecture: None,
            pkgbase: Some(expected_pkgbase.parse()?),
            status: None,
            max_results: None,
        })
        .await;

    response.assert_status_ok();
    let body: api::builds::ListBuildsResponse = response.json();
    assert!(!body.builds.is_empty(), "Should return some builds");
    assert_eq!(body.builds.len(), 2);
    assert_eq!(body.total_build_count, 2);

    let build_ids: HashSet<_> = body.builds.iter().map(|build| build.id).collect();
    let expected_ids = HashSet::from([build_one.id.into(), build_two.id.into()]);
    assert_eq!(build_ids, expected_ids);

    Ok(())
}

/// Call endpoint with invalid query parameters
#[rstest]
#[tokio::test]
async fn test_list_builds_invalid_status(#[future(awt)] ctx: TestCtx) {
    // Test with invalid status string directly
    let response = ctx.server.get("/api/v1/builds?status=InvalidStatus").await;

    // Should return bad request for invalid enum value
    response.assert_status(StatusCode::BAD_REQUEST);
}

/// Check the get call returns expected build data
#[rstest]
#[tokio::test]
async fn test_get_build(#[future(awt)] ctx: TestCtx) -> Result<()> {
    // Queried pkgname
    let pkgname: package::Name = "foo".parse()?;

    // Create buildspace, iteration and `factories::builds` builds.
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "buildspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;

    // Add other builds so we know the endpoints returns the correct one
    let other_pkg_names = ["one", "two", "three"];
    for pkgbase in &other_pkg_names {
        factories::build(&tx, iteration.id, pkgbase).await?;
    }
    tx.commit().await?;

    // Query the backend
    let response = ctx
        .server
        .typed_get(&api::builds::Get {
            id: build.id.into(),
        })
        .add_query_params(api::builds::GetQuery {})
        .await;

    // Check that data matches
    response.assert_status_ok();
    let body: api::builds::GetBuildResponse = response.json();
    assert_eq!(
        body.build.id, build.id.0,
        "Returned build must match the queried one",
    );

    Ok(())
}

/// Check the queried build doesn't exist
#[rstest]
#[tokio::test]
async fn test_get_build_not_found(#[future(awt)] ctx: TestCtx) -> Result<()> {
    // Queried pkgname
    let pkgname: package::Name = "foo".parse()?;

    // Create buildspace, iteration and `factories::builds` builds.
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "buildspace").await?;
    let _build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Query the backend
    let response = ctx
        .server
        // new random UUID that doesn't exist
        .typed_get(&api::builds::Get { id: Uuid::new_v4() })
        .add_query_params(api::builds::GetQuery {})
        .await;

    // Check that data was not found
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    // Only dispatched builds can be set to "completed" on upload
    queries::builds::schedule_and_dispatch(build.id, entities::builds::DispatchedTo::Local)
        .exec(&tx)
        .await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: pkgname.clone(),
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_ok();

    let data_dir = ctx.data_dir.path().to_path_buf();
    let tx = ctx.state.db.begin().await?;
    let build_with_ctx =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build.id))
            .one(&tx)
            .await?
            .ok_or_eyre("Build not found")?;
    let dest = buildbtw::builds::build_artifact_path(&build_with_ctx, &pkgname, &Some(data_dir))?;
    let dest_bytes = tokio::fs::read(&dest.to_path_buf()).await?;
    assert_eq!(package_bytes, dest_bytes, "uploaded bytes must match");

    // Check build status update
    let build = queries::builds::by_id(build.id).one(&tx).await?.unwrap();
    assert_eq!(
        package::BuildStatus::Built,
        build.status,
        "build status must be updated"
    );

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_unauthorized(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname,
        })
        .bytes(package_bytes.into())
        .await;

    // Check uploaded artifact
    response.assert_status_unauthorized();

    Ok(())
}

/// Check that users without any roles cannot upload a build artifact.
#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_forbidden_for_normal_users(
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let session = factories::session_with_roles(&ctx.state.db, "normal-user", Vec::new()).await?;
    let pkgname: package::Name = "one".parse()?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: Uuid::new_v4(),
            pkgname,
        })
        .authorization_bearer(session.secret_token.expose_secret())
        .bytes("".into())
        .await;

    // Check uploaded artifact
    response.assert_status_forbidden();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_split_package(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgbase: package::Name = "one".parse()?;
    let pkgname: package::Name = "one-foo".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build =
        factories::build_with_split_package(&tx, iteration.id, &pkgbase.to_string()).await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgbase.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Split,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: pkgname.clone(),
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_ok();

    let data_dir = ctx.data_dir.path().to_path_buf();
    let tx = ctx.state.db.begin().await?;
    let build_with_ctx =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build.id))
            .one(&tx)
            .await?
            .ok_or_eyre("Build not found")?;
    let dest = buildbtw::builds::build_artifact_path(&build_with_ctx, &pkgname, &Some(data_dir))?;
    let dest_bytes = tokio::fs::read(&dest.to_path_buf()).await?;
    assert_eq!(package_bytes, dest_bytes, "uploaded bytes must match");

    // Check build status update
    let build = queries::builds::by_id(build.id).one(&tx).await?.unwrap();
    assert_eq!(
        package::BuildStatus::Pending,
        build.status,
        "build status must not be updated yet"
    );

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_debug_package(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;
    let debug_pkgname: package::Name = "one-debug".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create debug package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &debug_pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Debug,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: debug_pkgname.clone(),
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Undeclared debug packages must upload like any other artifact
    response.assert_status_ok();

    // Check uploaded artifact landed next to the regular packages
    let data_dir = ctx.data_dir.path().to_path_buf();
    let repo_dir = buildbtw::builds::build_repo_path(
        &buildspace.name,
        iteration.sequence,
        &build.architecture,
        &Some(data_dir),
    )?;
    let dest_bytes = tokio::fs::read(repo_dir.join("one-debug-2.1-1-any.pkg.tar.zst")).await?;
    assert_eq!(package_bytes, dest_bytes, "uploaded bytes must match");

    // Check the debug package was not added to the pacman database
    let db_path = repo_dir.join(pacman_repository::pacman_repo_database_filename(
        &buildspace.name,
    ));
    assert!(
        !db_path.exists(),
        "debug packages must not be in the repo db"
    );

    // Check build status update
    let tx = ctx.state.db.begin().await?;
    let build = queries::builds::by_id(build.id).one(&tx).await?.unwrap();
    assert_eq!(
        package::BuildStatus::Pending,
        build.status,
        "build status must not be updated yet"
    );

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_debug_package_base_not_declared(
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;
    let debug_pkgname: package::Name = "random-debug".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create debug package tarball for a package that isn't part of the build
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &debug_pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Debug,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: debug_pkgname.clone(),
        })
        .bytes(package_bytes.into())
        .await;

    // Only debug packages of declared packages may upload
    response.assert_status_unprocessable_entity();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_debug_package_wrong_pkgtype(
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;
    let debug_pkgname: package::Name = "one-debug".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create package tarball that isn't a debug package despite the name
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &debug_pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: debug_pkgname.clone(),
        })
        .bytes(package_bytes.into())
        .await;

    // Undeclared uploads must identify as debug packages
    response.assert_status_unprocessable_entity();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_build_not_found(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let _ = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            // Generate a build_id that doesn't exist.
            build_id: Uuid::new_v4(),
            pkgname,
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_pkgname_unexpected(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            // Request a pkgname that doesn't exist.
            pkgname: "doesnt-exist".parse()?,
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_unprocessable_entity();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_already_exists(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Write existing file into the storage
    let data_dir = ctx.data_dir.path().to_path_buf();
    let tx = ctx.state.db.begin().await?;
    let build_with_ctx =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build.id))
            .one(&tx)
            .await?
            .ok_or_eyre("Build not found")?;
    tx.rollback().await?;
    let dest = buildbtw::builds::build_artifact_path(&build_with_ctx, &pkgname, &Some(data_dir))?;
    tokio::fs::create_dir_all(&dest.parent().unwrap()).await?;
    tokio::fs::write(&dest, package_bytes.clone()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname,
        })
        .bytes(package_bytes.into())
        .await;

    // Check uploaded artifact
    response.assert_status_conflict();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_invalid_package(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Package bytes
    let invalid_package = "not a valid package".as_bytes();

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname,
        })
        .bytes(invalid_package.into())
        .await;

    // Check uploaded artifact
    response.assert_status_bad_request();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_artifact_invalid_package_metadata(
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create package tarball
    let invalid_version = "1.33-7"; // factory::build produces a build with ""
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &invalid_version.parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: pkgname.clone(),
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_unprocessable_entity();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_download_build_artifact(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    let data_dir = ctx.data_dir.path().to_path_buf();
    let tx = ctx.state.db.begin().await?;
    let build_with_ctx =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build.id))
            .one(&tx)
            .await?
            .ok_or_eyre("Build not found")?;
    tx.rollback().await?;
    let dest = buildbtw::builds::build_artifact_path(&build_with_ctx, &pkgname, &Some(data_dir))?;
    tokio::fs::create_dir_all(&dest.parent().unwrap()).await?;
    tokio::fs::write(&dest, package_bytes.clone()).await?;

    // Get the artifact download response
    let response = ctx
        .server
        .typed_get(&api::builds::DownloadPackage {})
        .add_query_params(api::builds::DownloadPackageQuery {
            build_id: build.id.into(),
            pkgname,
        })
        .await;

    // Check downloaded bytes match artifact data
    response.assert_status_ok();
    let bytes = response.into_bytes();
    assert_eq!(package_bytes, bytes.to_vec(), "downloaded bytes must match");

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_download_build_artifact_pkgname_not_found(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Get the artifact download response
    let response = ctx
        .server
        .typed_get(&api::builds::DownloadPackage {})
        .add_query_params(api::builds::DownloadPackageQuery {
            build_id: build.id.into(),
            // Request a pkgname that doesn't exist.
            pkgname: "doesnt-exist".parse()?,
        })
        .await;

    // Check artifact not found
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_download_build_artifact_package_not_available_yet(
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Get the artifact download response
    let response = ctx
        .server
        .typed_get(&api::builds::DownloadPackage {})
        .add_query_params(api::builds::DownloadPackageQuery {
            build_id: build.id.into(),
            // Request a pkgname that wasn't uploaded yet
            pkgname,
        })
        .await;

    // Check artifact not available yet
    response.assert_status_conflict();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_download_build_artifact_build_not_found(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let _ = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Get the artifact download response
    let response = ctx
        .server
        .typed_get(&api::builds::DownloadPackage {})
        .add_query_params(api::builds::DownloadPackageQuery {
            // Generate a build_id that doesn't exist.
            build_id: Uuid::new_v4(),
            pkgname,
        })
        .await;

    // Check artifact not found
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_serve_build_file(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    // Only dispatched builds can be set to "completed" on upload
    let build = factories::build_with_status(
        &tx,
        iteration.id,
        &pkgname.to_string(),
        package::BuildStatus::Building,
        Some(entities::builds::DispatchedTo::Local),
    )
    .await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: pkgname.clone(),
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_ok();

    // Get serve file response
    let response = ctx
        .server
        .typed_get(&api::builds::ServeRepoFile {
            buildspace: buildspace.name.clone(),
            iteration: iteration.sequence,
            architecture: build.architecture,
            filename: Utf8Path::from_path(package.to_path_buf().as_path())
                .ok_or_eyre("Package path is not valid UTF-8")?
                .file_name()
                .map(Utf8PathBuf::from)
                .ok_or_eyre("Failed to get filename from package")?,
        })
        .await;

    // Check return status
    response.assert_status_ok();

    let response_bytes = response.as_bytes();
    assert_eq!(
        package_bytes,
        response_bytes.to_vec(),
        "served bytes must match"
    );

    // Get serve database response
    let response = ctx
        .server
        .typed_get(&api::builds::ServeRepoFile {
            buildspace: buildspace.name.clone(),
            iteration: iteration.sequence,
            architecture: build.architecture,
            filename: Utf8PathBuf::from(pacman_repository::pacman_repo_database_filename(
                &buildspace.name,
            )),
        })
        .await;

    // Check return status
    response.assert_status_ok();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_serve_build_artifact_not_found(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    // Only dispatched builds can be set to "completed" on upload
    let build = factories::build_with_status(
        &tx,
        iteration.id,
        &pkgname.to_string(),
        package::BuildStatus::Building,
        Some(entities::builds::DispatchedTo::Local),
    )
    .await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: pkgname.clone(),
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_ok();

    // Request an invalid file
    let invalid_package_name = "foobar.pkg.tar.zst";
    let response = ctx
        .server
        .typed_get(&api::builds::ServeRepoFile {
            buildspace: buildspace.name,
            iteration: iteration.sequence,
            architecture: build.architecture,
            filename: Utf8PathBuf::from(invalid_package_name),
        })
        .await;

    // Check return status
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_serve_build_artifact_unknown_buildspace(#[future(awt)] ctx: TestCtx) -> Result<()> {
    // Request a file from an invalid buildspace
    let invalid_buildspace_name = "unknown";
    let response = ctx
        .server
        .typed_get(&api::builds::ServeRepoFile {
            buildspace: buildspace::Slug::try_from(invalid_buildspace_name)?,
            iteration: 1,
            architecture: package::BuildArchitecture::X86_64,
            filename: Utf8PathBuf::from("foobar.pkg.tar.zst"),
        })
        .await;

    // Check return status
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_serve_build_artifact_unknown_iteration(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    // Only dispatched builds can be set to "completed" on upload
    let build = factories::build_with_status(
        &tx,
        iteration.id,
        &pkgname.to_string(),
        package::BuildStatus::Building,
        Some(entities::builds::DispatchedTo::Local),
    )
    .await?;
    tx.commit().await?;

    // Create package tarball
    let package = factories::package(
        &ctx.data_dir,
        &pkgname.to_string(),
        &pkgname.to_string(),
        &"2.1-1".parse()?,
        PackageType::Package,
    )
    .await?;
    let package_bytes = tokio::fs::read(package.to_path_buf()).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadPackage {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .add_query_params(api::builds::UploadPackageQuery {
            build_id: build.id.into(),
            pkgname: pkgname.clone(),
        })
        .bytes(package_bytes.clone().into())
        .await;

    // Check uploaded artifact
    response.assert_status_ok();

    // Get serve file response
    let invalid_iteration = iteration.sequence + 42;
    let response = ctx
        .server
        .typed_get(&api::builds::ServeRepoFile {
            buildspace: buildspace.name,
            iteration: invalid_iteration,
            architecture: build.architecture,
            filename: Utf8Path::from_path(package.to_path_buf().as_path())
                .ok_or_eyre("Package path is not valid UTF-8")?
                .file_name()
                .map(Utf8PathBuf::from)
                .ok_or_eyre("Failed to get filename from package")?,
        })
        .await;

    // Check return status
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[case(package::BuildStatus::Scheduled, package::BuildStatus::Building)]
#[case(package::BuildStatus::Building, package::BuildStatus::Failed)]
#[tokio::test]
async fn test_build_set_status(
    #[case] status_from: package::BuildStatus,
    #[case] status_to: package::BuildStatus,
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build_with_status(
        &tx,
        iteration.id,
        &pkgname.to_string(),
        status_from,
        Some(entities::builds::DispatchedTo::Local),
    )
    .await?;
    tx.commit().await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_put(&api::builds::SetStatus {
            id: build.id.into(),
        })
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .json(&input::builds::SetStatus { status: status_to })
        .await;

    // Check response status
    response.assert_status_ok();

    // Check build status update
    let tx = ctx.state.db.begin().await?;
    let build = queries::builds::by_id(build.id).one(&tx).await?.unwrap();
    assert_eq!(status_to, build.status, "build status must be updated");

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_build_set_status_unknown_build(#[future(awt)] ctx: TestCtx) -> Result<()> {
    // Get the artifact upload response
    let response = ctx
        .server
        .typed_put(&api::builds::SetStatus { id: Uuid::new_v4() })
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .json(&input::builds::SetStatus {
            status: package::BuildStatus::Pending,
        })
        .await;

    // Check build not found
    response.assert_status_not_found();

    Ok(())
}

/// Check that users without any role cannot set a build's status.
#[rstest]
#[tokio::test]
async fn test_build_set_status_forbidden_for_normal_users(
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let session = factories::session_with_roles(&ctx.state.db, "non-maintainer", vec![]).await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_put(&api::builds::SetStatus { id: Uuid::new_v4() })
        .authorization_bearer(session.secret_token.expose_secret())
        .json(&input::builds::SetStatus {
            status: package::BuildStatus::Pending,
        })
        .await;

    // Check build not found
    response.assert_status_forbidden();

    Ok(())
}

#[rstest]
#[case(package::BuildStatus::Built, package::BuildStatus::Blocked)]
#[tokio::test]
async fn test_build_set_status_invalid_transition(
    #[case] status_from: package::BuildStatus,
    #[case] status_to: package::BuildStatus,
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build_with_status(
        &tx,
        iteration.id,
        &pkgname.to_string(),
        status_from,
        Some(entities::builds::DispatchedTo::Local),
    )
    .await?;
    tx.commit().await?;

    // Get the artifact upload response
    let response = ctx
        .server
        .typed_put(&api::builds::SetStatus {
            id: build.id.into(),
        })
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .json(&input::builds::SetStatus { status: status_to })
        .await;

    // Check response status
    response.assert_status_unprocessable_entity();

    // Check build status update
    let tx = ctx.state.db.begin().await?;
    let build = queries::builds::by_id(build.id).one(&tx).await?.unwrap();
    assert_eq!(
        status_from, build.status,
        "build status must not be updated"
    );

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_log(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    // Only dispatched builds can be set to "completed" on upload
    queries::builds::schedule_and_dispatch(build.id, entities::builds::DispatchedTo::Local)
        .exec(&tx)
        .await?;
    tx.commit().await?;

    // Log content
    let log_bytes = "the cake is a lie".as_bytes();

    // Get the log upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadLog {
            id: build.id.into(),
        })
        .add_query_params(api::builds::UploadLogQuery {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .bytes(log_bytes.into())
        .await;

    // Check upload status
    response.assert_status_ok();

    // Check stored log file
    let data_dir = ctx.data_dir.path().to_path_buf();
    let tx = ctx.state.db.begin().await?;
    let build_with_ctx =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build.id))
            .one(&tx)
            .await?
            .ok_or_eyre("Build not found")?;
    let dest = buildbtw::builds::build_log_path(&build_with_ctx, &Some(data_dir))?;
    let dest_bytes = tokio::fs::read(&dest.to_path_buf()).await?;
    assert_eq!(log_bytes, dest_bytes, "uploaded bytes must match");

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_log_unauthorized(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Log content
    let log_bytes = "the cake is a lie".as_bytes();

    // Get the log upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadLog {
            id: build.id.into(),
        })
        .add_query_params(api::builds::UploadLogQuery {})
        .bytes(log_bytes.into())
        .await;

    // Check uploaded status
    response.assert_status_unauthorized();

    Ok(())
}

/// Check that users without any roles cannot upload a build log.
#[rstest]
#[tokio::test]
async fn test_upload_build_log_forbidden_for_normal_users(
    #[future(awt)] ctx: TestCtx,
) -> Result<()> {
    let session = factories::session_with_roles(&ctx.state.db, "normal-user", Vec::new()).await?;

    // Get the log upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadLog { id: Uuid::new_v4() })
        .add_query_params(api::builds::UploadLogQuery {})
        .authorization_bearer(session.secret_token.expose_secret())
        .bytes("".into())
        .await;

    // Check uploaded status
    response.assert_status_forbidden();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_log_build_not_found(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let _ = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Log content
    let log_bytes = "the cake is a lie".as_bytes();

    // Get the log upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadLog {
            // Generate a build_id that doesn't exist.
            id: Uuid::new_v4(),
        })
        .add_query_params(api::builds::UploadLogQuery {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .bytes(log_bytes.into())
        .await;

    // Check uploaded status
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_upload_build_log_already_exists(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Log content
    let log_bytes = "the cake is a lie".as_bytes();

    // Write existing file into the log storage
    let data_dir = ctx.data_dir.path().to_path_buf();
    let tx = ctx.state.db.begin().await?;
    let build_with_ctx =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build.id))
            .one(&tx)
            .await?
            .ok_or_eyre("Build not found")?;
    tx.rollback().await?;
    let dest = buildbtw::builds::build_log_path(&build_with_ctx, &Some(data_dir))?;
    tokio::fs::create_dir_all(&dest.parent().unwrap()).await?;
    tokio::fs::write(&dest, log_bytes).await?;

    // Get the log upload response
    let response = ctx
        .server
        .typed_post(&api::builds::UploadLog {
            id: build.id.into(),
        })
        .add_query_params(api::builds::UploadLogQuery {})
        .authorization_bearer(ctx.admin_session.secret_token.expose_secret())
        .bytes(log_bytes.into())
        .await;

    // Check uploaded log
    response.assert_status_conflict();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_download_build_log(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_buildspace, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Log content
    let log_bytes = "the cake is a lie".as_bytes();

    let data_dir = ctx.data_dir.path().to_path_buf();
    let tx = ctx.state.db.begin().await?;
    let build_with_ctx =
        queries::builds::with_iteration_and_buildspace(queries::builds::by_id(build.id))
            .one(&tx)
            .await?
            .ok_or_eyre("Build not found")?;
    tx.rollback().await?;
    let dest = buildbtw::builds::build_log_path(&build_with_ctx, &Some(data_dir))?;
    tokio::fs::create_dir_all(&dest.parent().unwrap()).await?;
    tokio::fs::write(&dest, log_bytes).await?;

    // Get the log download response
    let response = ctx
        .server
        .typed_get(&api::builds::DownloadLog {
            id: build.id.into(),
        })
        .add_query_params(api::builds::DownloadLogQuery {})
        .await;

    // Check downloaded bytes match artifact data
    response.assert_status_ok();
    let bytes = response.into_bytes();
    assert_eq!(log_bytes, bytes.to_vec(), "downloaded bytes must match");

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_download_build_log_build_not_found(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let _ = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Get the artifact download response
    let response = ctx
        .server
        .typed_get(&api::builds::DownloadLog {
            // Generate a build_id that doesn't exist.
            id: Uuid::new_v4(),
        })
        .add_query_params(api::builds::DownloadLogQuery {})
        .await;

    // Check status
    response.assert_status_not_found();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_download_build_log_not_uploaded_yet(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let pkgname: package::Name = "one".parse()?;

    // Create buildspace, iteration, and builds
    let tx = ctx.state.db.begin().await?;
    let (_, iteration) = factories::buildspace_with_iteration(&tx, "testspace").await?;
    let build = factories::build(&tx, iteration.id, &pkgname.to_string()).await?;
    tx.commit().await?;

    // Get the log download response
    let response = ctx
        .server
        .typed_get(&api::builds::DownloadLog {
            id: build.id.into(),
        })
        .add_query_params(api::builds::DownloadLogQuery {})
        .await;

    // Check status
    response.assert_status_conflict();

    Ok(())
}
