//! Browser UI: used by humans through the browser

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header, uri::PathAndQuery};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::routing::RouterExt;
use camino::Utf8Path;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::server_state::ServerState;

mod account;
mod admin;
pub mod index;
mod oidc;

pub fn router(root: &Utf8Path) -> Router<ServerState> {
    // Set no-cache for the assets to browser will check cache validity themselves with a cheap conditional request.
    // See https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Cache-Control#no-cache_2
    let no_cache = SetResponseHeaderLayer::overriding(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    let static_files = ServeDir::new(format!("{root}/assets"));

    Router::new()
        .nest_service("/assets", static_files)
        .layer(no_cache)
        .typed_get(index::index)
        .typed_get(oidc::start_login)
        .typed_get(oidc::authorized)
        .typed_get(account::overview)
        .typed_post(account::logout)
        .typed_get(account::session_list)
        .typed_post(account::session_revoke)
        .typed_get(account::cli_session_landing)
        .typed_post(account::cli_session_create)
        .typed_get(admin::bot_list)
        .typed_post(admin::bot_create)
        .typed_post(admin::bot_token_regenerate)
        .layer(middleware::from_fn(redirect_unauthenticated_to_login))
}

/// Redirect unauthenticated GET requests from a browser to web endpoints
/// to the login page, with a query parameter that tells the login page
/// where to go after the login.
async fn redirect_unauthenticated_to_login(request: Request, next: Next) -> Response {
    let is_browser_request = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|accept| accept.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"));
    // Methods other than GET and HEAD can't be repeated after login,
    // so we don't redirect them to explicitly make the user aware
    // of the fact that their form submission was not successful.
    let is_repeatable_method = matches!(*request.method(), Method::GET | Method::HEAD);
    let requested_path = request.uri().path_and_query().cloned();

    let response = next.run(request).await;

    if !is_browser_request || !is_repeatable_method || response.status() != StatusCode::UNAUTHORIZED
    {
        return response;
    }

    let requested_path = requested_path.as_ref().map_or("/", PathAndQuery::as_str);
    let encoded_path: String =
        url::form_urlencoded::byte_serialize(requested_path.as_bytes()).collect();
    let login_url = format!("{}?next={}", crate::web::oidc::StartLogin {}, encoded_path);

    Redirect::to(&login_url).into_response()
}
