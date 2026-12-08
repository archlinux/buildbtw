//! Functions for determining which users are allowed to do what.
//!
//! Usually categorized by the endpoint each function is used in, but not always.

pub mod account;
pub mod admin;
pub mod users;

use color_eyre::eyre::Result;
use tracing::error;

use crate::response_error::{ResponseError, ResponseResult};

/// Check that the given permission is `true`. if not, return an error.
pub fn check(permission: Result<bool>) -> ResponseResult<()> {
    match permission {
        Ok(true) => Ok(()),
        Ok(false) => Err(ResponseError::NotPermitted("Insufficient user role".into())),
        Err(error) => {
            error!(?error, "Could not check permissions");
            Err(ResponseError::InternalServer(
                "Could not check permissions".into(),
            ))
        }
    }
}
