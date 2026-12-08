use color_eyre::eyre::Result;

use crate::{entities, from_request::AuthUser};

/// Check that this user can create new users.
pub fn can_create(user: &AuthUser) -> Result<bool> {
    Ok(user.roles.contains(&entities::user_roles::Role::Admin))
}
