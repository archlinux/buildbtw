use crate::{entities, from_request::AuthUser, response_error::ResponseResult};

/// Check that this user can create bots and their tokens.
pub fn check_manage_bots(user: &AuthUser) -> ResponseResult<()> {
    super::check(user.roles.contains(&entities::user_roles::Role::Admin))
}
