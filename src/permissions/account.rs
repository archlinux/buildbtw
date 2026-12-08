use color_eyre::eyre::Result;

use uuid::Uuid;

use crate::{entities, from_request::AuthUser};

use sea_orm::{DatabaseTransaction, EntityTrait};

/// Check that this user can revoke the given session.
pub async fn can_revoke_session(
    db: &DatabaseTransaction,
    user: &AuthUser,
    session_id: Uuid,
) -> Result<bool> {
    let Some(session_user_id) = entities::sessions::Entity::find_by_id(session_id)
        .one(db)
        .await?
    else {
        return Ok(false);
    };

    let is_session_owner = session_user_id.user_id == user.user.id;
    let is_admin = user.roles.contains(&entities::user_roles::Role::Admin);

    Ok(is_session_owner || is_admin)
}
