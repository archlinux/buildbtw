use uuid::Uuid;

use crate::{entities, from_request::AuthUser, response_error::ResponseResult};

use sea_orm::{DatabaseTransaction, EntityTrait};

/// Check that this user can revoke the given session.
pub async fn check_revoke_session(
    db: &DatabaseTransaction,
    user: &AuthUser,
    session_id: Uuid,
) -> ResponseResult<()> {
    let Some(session_user_id) = entities::sessions::Entity::find_by_id(session_id)
        .one(db)
        .await?
    else {
        return super::check(false);
    };

    let is_session_owner = session_user_id.user_id == user.user.id;
    let is_admin = user.roles.contains(&entities::user_roles::Role::Admin);

    super::check(is_session_owner || is_admin)
}
