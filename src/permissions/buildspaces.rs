use crate::{from_request::AuthUser, response_error::ResponseResult};

pub fn check_create(auth_user: &AuthUser) -> ResponseResult<()> {
    super::check(auth_user.is_package_maintainer() || auth_user.is_admin())
}

pub fn check_set_status(auth_user: &AuthUser) -> ResponseResult<()> {
    super::check(auth_user.is_package_maintainer() || auth_user.is_admin())
}
