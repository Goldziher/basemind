//! A stand-in for the document embedder, settable by integration tests (the `test-support`
//! feature): `Some(f)` makes every document embedding call answer with `f(texts, dim)`, so a test
//! can make the embedder fail, then work, without a model.

use std::sync::RwLock;

/// Embeds `texts` at `dim`, or fails with a reason.
pub type Embed = fn(&[&str], u16) -> Result<Vec<Vec<f32>>, String>;

static OVERRIDE: RwLock<Option<Embed>> = RwLock::new(None);

/// Install (or with `None` remove) the stand-in.
pub fn set(embed: Option<Embed>) {
    *OVERRIDE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = embed;
}

pub(crate) fn get() -> Option<Embed> {
    *OVERRIDE.read().unwrap_or_else(std::sync::PoisonError::into_inner)
}
