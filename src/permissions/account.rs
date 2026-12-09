use crate::{entities, from_request::AuthUser, response_error::ResponseResult};

/// Check that this user can revoke the given session.
pub fn check_revoke_session(
    user: &AuthUser,
    session: &entities::sessions::Model,
) -> ResponseResult<()> {
    let is_session_owner = session.user_id == user.user.id;

    super::check_private_resource(is_session_owner || user.is_admin())
}
