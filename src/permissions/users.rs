use crate::{entities, from_request::AuthUser, response_error::ResponseResult};

/// Check that this user can create new users.
pub fn check_create(user: &AuthUser) -> ResponseResult<()> {
    super::check(user.roles.contains(&entities::user_roles::Role::Admin))
}
