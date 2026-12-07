//! Which workspace a request names: re-exported from the engine, which owns the pool that keys on
//! it. Kept at its old path so the comms layer and the tests that name it are unchanged.

pub(crate) use basemind_engine::engine::workspace_target::WorkspaceTarget;
