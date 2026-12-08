//! Functions for determining which users are allowed to do what.
//!
//! Usually categorized by the endpoint each function is used in, but not always.

pub mod account;
pub mod admin;
pub mod users;

use crate::response_error::{ResponseError, ResponseResult};

/// Check that the given permission is `true`. if not, return an error.
fn check(permission: bool) -> ResponseResult<()> {
    if permission {
        Ok(())
    } else {
        Err(ResponseError::NotPermitted("Insufficient user role".into()))
    }
}
