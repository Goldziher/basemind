//! The validated constructors of [`WorkspaceId`] and [`GroupId`]: a caller-supplied id is checked
//! here, where [`EngineError`] lives, so the identities themselves stay in the core layer.

use super::EngineError;
use crate::workspace_id::{GroupId, MAX_ID_LEN, WorkspaceId};

/// Check `id` against `[a-z0-9._-]{1,128}`, refusing `.` and `..` too, which that pattern allows
/// but which name the directory itself or its parent. Uppercase is refused so two ids that differ
/// only in case cannot name one directory on a case-insensitive file system. `what` names the id in
/// the error, which never repeats the rejected text.
fn validate(what: &str, id: &str) -> Result<(), EngineError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-');
    if id.is_empty() || id.chars().count() > MAX_ID_LEN || !id.chars().all(allowed) || matches!(id, "." | "..") {
        return Err(EngineError::invalid_argument(format!(
            "{what} must be 1 to {MAX_ID_LEN} characters of lowercase letters, digits, `.`, `_` and `-`, and not `.` or `..`"
        )));
    }
    Ok(())
}

macro_rules! validated_constructor {
    ($name:ident, $what:literal) => {
        impl $name {
            #[doc = concat!("A caller-supplied ", $what, ".")]
            ///
            /// # Errors
            ///
            /// `InvalidArgument` when `id` is not 1 to 128 characters of `[a-z0-9._-]`, or is `.`
            /// or `..`. Nothing is created.
            pub fn new(id: &str) -> Result<Self, EngineError> {
                validate($what, id)?;
                Ok(Self::from_validated(id))
            }
        }
    };
}

validated_constructor!(WorkspaceId, "workspace id");
validated_constructor!(GroupId, "group id");

#[cfg(test)]
#[path = "identity_tests.rs"]
mod tests;
