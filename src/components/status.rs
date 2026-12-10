//! What `index_status` reports about the engine components of ADR-0063.
//!
//! The answer is informational: the built-in engine answered every query, and a missing component
//! only means the precise engine did not run. `hint` carries the one command that repairs the
//! first gap, so a caller never has to reconstruct it from the component names.

use crate::components::{Registry, RegistryOptions};
use crate::engine::types::index::{ComponentStatus, ComponentsStatus};

/// The components this build's lock names for this machine, with their state.
///
/// # Errors
///
/// Never: a registry that cannot be read (a malformed embedded lock, an unusable cache) degrades to
/// an empty summary, because status must answer even when a component is the problem.
#[must_use]
pub fn summary() -> ComponentsStatus {
    let options = RegistryOptions::from_config();
    let Ok(Some(registry)) = Registry::embedded(&options) else {
        return ComponentsStatus::default();
    };
    let mut status = ComponentsStatus::default();
    for entry in registry.entries() {
        if entry.target != registry.target() {
            continue;
        }
        let Ok(state) = registry.status(&entry.name) else {
            continue;
        };
        let row = if state.installed {
            status.installed += 1;
            ComponentStatus {
                name: entry.name,
                state: "installed".to_owned(),
                reason: None,
            }
        } else if let Some(reason) = state.corrupt {
            status.degraded += 1;
            status
                .hint
                .get_or_insert_with(|| format!("basemind component install {}", entry.name));
            ComponentStatus {
                name: entry.name,
                state: "corrupt".to_owned(),
                reason: Some(reason),
            }
        } else {
            status.missing += 1;
            status
                .hint
                .get_or_insert_with(|| format!("basemind component install {}", entry.name));
            ComponentStatus {
                name: entry.name,
                state: "missing".to_owned(),
                reason: Some("not installed; the built-in engine answers".to_owned()),
            }
        };
        status.components.push(row);
    }
    status
}
