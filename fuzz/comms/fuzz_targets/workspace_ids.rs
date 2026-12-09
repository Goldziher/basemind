//! Caller-supplied workspace and group ids, which name directories under the data home: any id
//! that is accepted is a safe single path component, and a rescan target built from them keeps
//! the root as given.
#![no_main]

use arbitrary::Arbitrary;
use basemind::engine::workspace_target::WorkspaceTarget;
use basemind::workspace_id::{GroupId, WorkspaceId};
use libfuzzer_sys::fuzz_target;

const MAX_ID_CHARS: usize = 128;

#[derive(Arbitrary, Debug)]
struct Input {
    workspace: Option<String>,
    group: Option<String>,
    root: String,
}

fn assert_safe_component(id: &str) {
    assert!(!id.is_empty() && id.chars().count() <= MAX_ID_CHARS);
    assert!(id != "." && id != "..");
    assert!(
        id.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    );
    assert!(!id.contains(['/', '\\', '\0']));
}

fuzz_target!(|input: Input| {
    if let Some(workspace) = input.workspace.as_deref() {
        if let Ok(id) = WorkspaceId::new(workspace) {
            assert_eq!(id.as_str(), workspace);
            assert_safe_component(id.as_str());
        }
    }
    if let Some(group) = input.group.as_deref() {
        if let Ok(id) = GroupId::new(group) {
            assert_eq!(id.as_str(), group);
            assert_safe_component(id.as_str());
        }
    }
    match WorkspaceTarget::with_ids(input.root.as_str(), input.workspace.as_deref(), input.group.as_deref()) {
        Ok(target) => {
            assert_eq!(target.root.to_str(), Some(input.root.as_str()));
            if let Some(workspace) = input.workspace.as_deref() {
                assert_eq!(target.identity.workspace.as_str(), workspace);
            }
            if let Some(group) = input.group.as_deref() {
                assert_eq!(target.identity.group.as_str(), group);
            }
        }
        Err(_) => {
            let workspace_bad = input
                .workspace
                .as_deref()
                .is_some_and(|id| WorkspaceId::new(id).is_err());
            let group_bad = input.group.as_deref().is_some_and(|id| GroupId::new(id).is_err());
            assert!(workspace_bad || group_bad, "a target is refused only for a bad id");
        }
    }
});
