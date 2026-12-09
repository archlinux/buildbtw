//! Functions for determining which users are allowed to do what.
//!
//! Usually categorized by the endpoint each function is used in, but not always.
//!
//! Functions return `ResponseResult<()>`, returning `Ok` if the permission requirements are met, or an error otherwise.
//! Callers only need to propagate errors (e.g. with `?`).

pub mod account;
pub mod admin;
pub mod builds;
pub mod buildspaces;
pub mod users;

use crate::response_error::{ResponseError, ResponseResult};

/// Check that the given permission is `true`. if not, return an error.
/// Used as a helper in most permission checking functions.
fn check(permission: bool) -> ResponseResult<()> {
    if permission {
        Ok(())
    } else {
        Err(ResponseError::NotPermitted("Insufficient user role".into()))
    }
}

/// Like [check], but returns "404 not found" for insufficient permissions to avoid informing the user about the existence of the resource they were requesting.
fn check_private_resource(permission: bool) -> ResponseResult<()> {
    if permission {
        Ok(())
    } else {
        Err(ResponseError::NotFound(String::new()))
    }
}
