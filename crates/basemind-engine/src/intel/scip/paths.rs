//! Mapping a SCIP document path to a repo-relative one, and confining the index to the repository.
//!
//! `Metadata.project_root` is a `file://` URI; document paths are relative to it. The index is
//! untrusted, so the root must lie inside the repository and a document path may not climb out of it.

use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// Why an index's project root cannot be used.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RootError {
    #[error("the index's project root `{0}` is not a file:// URI")]
    NotFileUri(String),
    #[error("the index's project root {project} is outside the repository {repo}")]
    Outside { project: PathBuf, repo: PathBuf },
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let decoded = (bytes[at] == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The directory of `project_root` relative to the repository at `repo`, as a prefix to put before a
/// document path: empty for the repository root itself, otherwise ending in `/`. An empty
/// `project_root` means the repository root.
pub fn project_prefix(repo: &Path, project_root: &str) -> Result<String, RootError> {
    if project_root.is_empty() {
        return Ok(String::new());
    }
    let Some(location) = project_root.strip_prefix("file://") else {
        return Err(RootError::NotFileUri(project_root.to_string()));
    };
    let repo = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let project = PathBuf::from(percent_decode(location));
    let project = project.canonicalize().unwrap_or(project);
    let relative = project.strip_prefix(&repo).map_err(|_| RootError::Outside {
        project: project.clone(),
        repo: repo.clone(),
    })?;
    let mut prefix = String::new();
    for component in relative.components() {
        if let Component::Normal(part) = component {
            prefix.push_str(&part.to_string_lossy());
            prefix.push('/');
        }
    }
    Ok(prefix)
}

/// `prefix` plus the document path `relative`, normalised; `None` for an absolute path, a `..`, a
/// backslash or a NUL, which a path confined to the repository cannot contain.
pub fn repo_relative(prefix: &str, relative: &str) -> Option<String> {
    if relative.is_empty() || relative.starts_with('/') || relative.contains(['\\', '\0']) {
        return None;
    }
    let mut joined = String::from(prefix);
    for part in relative.split('/').filter(|part| !part.is_empty() && *part != ".") {
        if part == ".." {
            return None;
        }
        joined.push_str(part);
        joined.push('/');
    }
    joined.pop();
    (!joined.is_empty() && joined.len() > prefix.len()).then_some(joined)
}

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
