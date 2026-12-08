use axum::http::Method;
use axum_extra::routing::TypedPath;
use buildbtw::db_fields::RedactedString;
use buildbtw::{api, from_request, web};
use color_eyre::Result;
use rstest::rstest;
use uuid::Uuid;

use crate::test_ctx::{CookieJarExt, TestCtx, ctx};

/// Verify that some endpoints need authorization
#[rstest]
#[case(Method::GET, api::users::AuthenticatedUser {})]
#[case(Method::POST, web::account::Logout {})]
#[case(Method::GET, web::account::SessionList {})]
#[case(Method::POST, web::account::SessionRevoke { session_id: Uuid::new_v4().to_string() })]
#[tokio::test]
async fn test_unauthorized_routes(
    #[case] method: Method,
    #[case] path: impl TypedPath,
    #[future(awt)] ctx: TestCtx,
) {
    let response = ctx.server.typed_method(method, &path).await;

    response.assert_status_unauthorized();
    response.assert_header("content-type", "text/plain; charset=utf-8");
    response.assert_text_contains("Unauthorized");
}

/// Check that an unauthenticated browser request is redirected to the login endpoint.
#[rstest]
#[tokio::test]
async fn test_unauthenticated_browser_is_redirected_to_login(#[future(awt)] ctx: TestCtx) {
    let path_with_query = format!("{}?query=foo", web::account::SessionList {});
    let response = ctx
        .server
        .get(&path_with_query)
        .add_header("Accept", "text/html")
        .await;

    response.assert_status_see_other();
    response.assert_header(
        "location",
        "/oidc/start_login?next=%2Faccount%2Fsession%3Fquery%3Dfoo",
    );
}

/// Check that only GET requests to web endpoints are redirected to the login page.
///
#[rstest]
// Requests to API endpoints are not redirected since API clients don't log in using the login route.
#[case(Method::GET, api::users::AuthenticatedUser {})]
// Verbs other than GET cannot be meaningfully repeated after login so they are not redirected.
#[case(Method::POST, web::account::Logout {})]
#[tokio::test]
async fn test_only_web_get_requests_redirected_to_login(
    #[case] method: Method,
    #[case] path: impl TypedPath,
    #[future(awt)] ctx: TestCtx,
) {
    let response = ctx
        .server
        .typed_method(method, &path)
        .add_header("Accept", "text/html")
        .await;

    response.assert_status_unauthorized();
    response.assert_text_contains("Unauthorized");
}

/// Web endpoints accept a session cookie for authentication.
#[rstest]
#[tokio::test]
async fn test_authenticate_with_cookie(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let secret_token = ctx.admin_session.secret_token.clone();

    // Save the secret token in a cookie.
    let private_jar = ctx.private_cookie_jar();
    let private_jar = from_request::auth_user::save_in_cookie_jar(&secret_token, private_jar, None);
    let cookies = private_jar.to_encrypted_cookie_jar()?;

    // Request with the cookie attached.
    let response = ctx
        .server
        .typed_get(&web::account::Overview {})
        .add_cookies(cookies)
        .await;

    response.assert_status_ok();
    response.assert_text_contains("admin");

    Ok(())
}

/// Web endpoints accept a bearer token header for authentication.
#[rstest]
#[tokio::test]
async fn test_authenticate_with_bearer_token(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let secret_token = ctx.admin_session.secret_token.expose_secret();

    // Request with the authorization header set.
    let response = ctx
        .server
        .typed_get(&web::account::Overview {})
        .authorization_bearer(secret_token)
        .await;

    response.assert_status_ok();
    response.assert_text_contains("admin");

    Ok(())
}

/// If both, cookie and bearer token, are provided, the cookie is used.
#[rstest]
#[tokio::test]
async fn test_cookie_is_preferred(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let secret_token = ctx.admin_session.secret_token.clone();

    let private_jar = ctx.private_cookie_jar();
    let private_jar = from_request::auth_user::save_in_cookie_jar(&secret_token, private_jar, None);
    let cookies = private_jar.to_encrypted_cookie_jar()?;

    // This request has both, the cookie and the authorization header set while the authorization
    // token is invalid.
    let response = ctx
        .server
        .typed_get(&web::account::Overview {})
        .add_cookies(cookies)
        .authorization_bearer("this won't be used")
        .await;

    // This works because the cookie had a valid secret token and it's preferred over the
    // authorization header.
    response.assert_status_ok();
    response.assert_text_contains("admin");

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_authentication_required(#[future(awt)] ctx: TestCtx) -> Result<()> {
    // Request with neither cookie nor authorization header set.
    let response = ctx
        .server
        .typed_get(&api::users::AuthenticatedUser {})
        .await;

    response.assert_status_unauthorized();

    Ok(())
}

#[rstest]
#[tokio::test]
async fn test_cookie_and_bearer_token_invalid(#[future(awt)] ctx: TestCtx) -> Result<()> {
    let invalid_secret_token = RedactedString::from("lol");

    let private_jar = ctx.private_cookie_jar();
    let private_jar =
        from_request::auth_user::save_in_cookie_jar(&invalid_secret_token, private_jar, None);
    let cookies = private_jar.to_encrypted_cookie_jar()?;

    // This request has both, the cookie and the authorization header set and both are invalid.
    let response = ctx
        .server
        .typed_get(&web::account::Overview {})
        .add_cookies(cookies)
        .authorization_bearer(invalid_secret_token.expose_secret())
        .await;

    response.assert_status_unauthorized();

    Ok(())
}
