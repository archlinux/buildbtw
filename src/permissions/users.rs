use crate::{from_request::AuthUser, response_error::ResponseResult};

/// Check that this user can create new users.
pub fn check_create(user: &AuthUser) -> ResponseResult<()> {
    super::check(user.is_admin())
}
