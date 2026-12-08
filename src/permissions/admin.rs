use color_eyre::eyre::Result;

use crate::{entities, from_request::AuthUser};

/// Check that this user can create bots and their tokens.
pub fn can_manage_bots(user: &AuthUser) -> Result<bool> {
    Ok(user.roles.contains(&entities::user_roles::Role::Admin))
}
