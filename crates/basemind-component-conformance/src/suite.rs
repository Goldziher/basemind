//! Running the suite: one fresh process per case, one outcome per case.

use std::path::Path;
use std::time::Instant;

use crate::cases::cases;
use crate::identity::Identity;
use crate::session::{Launcher, Session};

/// What one case did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The case's name.
    pub name: &'static str,
    /// Whether it passed.
    pub ok: bool,
    /// Why it failed, empty when it passed.
    pub detail: String,
    /// How long the case took, including the spawn.
    pub millis: u64,
}

/// Run every case against `binary`, which is installed as `identity`.
///
/// A case that panics is reported as a failed case rather than ending the sweep, because a runner
/// that stops at the first fault hides the rest of the contract from the component's author.
pub fn run(binary: &Path, identity: &Identity) -> Vec<Outcome> {
    run_with(&Launcher::new(binary, identity.clone()))
}

/// Run every case through `launcher`, which carries the deadline and any environment the component
/// needs to be told apart from its default behaviour.
pub fn run_with(launcher: &Launcher) -> Vec<Outcome> {
    cases()
        .iter()
        .map(|case| {
            let started = Instant::now();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut session: Session = launcher.start()?;
                (case.run)(&mut session, launcher.identity())
            }));
            let (ok, detail) = match result {
                Ok(Ok(())) => (true, String::new()),
                Ok(Err(error)) => (false, error.to_string()),
                Err(panic) => (false, format!("the case panicked: {}", panic_message(&*panic))),
            };
            Outcome {
                name: case.name,
                ok,
                detail,
                millis: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            }
        })
        .collect()
}

/// The text a panic payload carries, for the outcome's detail.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "a payload that is not text".to_string()
}
