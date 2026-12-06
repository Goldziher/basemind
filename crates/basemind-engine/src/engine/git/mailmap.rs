//! A git mailmap, read by `git churn` and `git hotspots` on request: it folds the several emails one
//! person committed under onto the one email that person is known by, so `ownership` and `authors`
//! count a person once. Nothing is read unless the caller names a `mailmap`; the repository's own
//! `.mailmap` is not picked up implicitly.

use ahash::AHashMap;

use crate::engine::error::EngineError;
use crate::engine::workspace::Workspace;
use crate::git::CommitInfo;
use crate::path::RelPath;

/// The email aliases a mailmap declares: each commit email maps to the email it is known by. Entries
/// are lowercased, as [`super::hotspots::author_key`] lowercases the key it looks up.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Mailmap {
    canonical: AHashMap<String, String>,
}

impl Mailmap {
    /// Parse a mailmap file's text. A line's last `<email>` is the commit email; the one before it,
    /// when there is one, is the email that person is known by. Lines with fewer than two emails
    /// (a name-only entry, a comment) alias nothing, and a malformed line is skipped: the format
    /// carries no error status.
    pub(super) fn parse(text: &[u8]) -> Self {
        let mut canonical = AHashMap::new();
        for line in String::from_utf8_lossy(text).lines() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            let emails: Vec<String> = line
                .split('<')
                .filter_map(|part| part.split_once('>').map(|(email, _)| email.trim().to_lowercase()))
                .filter(|email| !email.is_empty())
                .collect();
            if let [.., proper, commit] = emails.as_slice()
                && proper != commit
            {
                canonical.insert(commit.clone(), proper.clone());
            }
        }
        Self { canonical }
    }

    /// The mailmap `rel` names, read from the workspace root. A `..` component or a symlink that
    /// leaves the repository is refused, and so is a file that cannot be read.
    pub(super) fn load(ws: &Workspace, rel: &RelPath, tool: &str) -> Result<Self, EngineError> {
        let path = crate::path::contained_file(&ws.root, rel).map_err(|_| {
            EngineError::invalid_argument(format!(
                "`{tool}`: `mailmap` must be a file inside the repository, not `{rel}`"
            ))
        })?;
        let bytes = std::fs::read(&path).map_err(|error| {
            EngineError::invalid_argument(format!("`{tool}`: cannot read the mailmap `{rel}`: {error}"))
        })?;
        Ok(Self::parse(&bytes))
    }

    /// The email `key` is known by, or `key` itself when the mailmap does not mention it.
    pub(super) fn canonical(&self, key: String) -> String {
        match self.canonical.get(&key) {
            Some(canonical) => canonical.clone(),
            None => key,
        }
    }

    /// Fold `counts` (author → weight) onto the email each author is known by; two aliases of one
    /// person add up.
    pub(super) fn fold(&self, counts: &AHashMap<String, u32>) -> AHashMap<String, u32> {
        let mut folded: AHashMap<String, u32> = AHashMap::with_capacity(counts.len());
        for (author, count) in counts {
            *folded.entry(self.canonical(author.clone())).or_default() += count;
        }
        folded
    }
}

/// The author a commit is counted under: the lowercased email (the name when a commit has none),
/// mapped through `mailmap` when the caller named one.
pub(super) fn author_of(commit: &CommitInfo, mailmap: Option<&Mailmap>) -> String {
    let key = super::hotspots::author_key(commit);
    match mailmap {
        Some(mailmap) => mailmap.canonical(key),
        None => key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_email_forms_alias_a_commit_email() {
        let mailmap = Mailmap::parse(
            b"# a comment\n\
              Proper Name <Proper@Email.example>\n\
              <proper@email.example> <commit@email.example>\n\
              Another Name <proper2@email.example> <commit2@email.example>\n\
              A Name <commit3@email.example>\n",
        );
        assert_eq!(
            mailmap.canonical("proper@email.example".to_string()),
            "proper@email.example",
            "a single-email entry is that person's name, not an alias"
        );
        assert_eq!(
            mailmap.canonical("commit@email.example".to_string()),
            "proper@email.example"
        );
        assert_eq!(
            mailmap.canonical("commit2@email.example".to_string()),
            "proper2@email.example"
        );
        assert_eq!(
            mailmap.canonical("commit3@email.example".to_string()),
            "commit3@email.example"
        );
        assert_eq!(
            mailmap.canonical("unknown@email.example".to_string()),
            "unknown@email.example"
        );
    }

    #[test]
    fn a_comment_line_with_two_emails_aliases_nothing() {
        let mailmap = Mailmap::parse(b"# <canonical@x> <commented@x>\n  # <other@x> <also@x>\n<new@x> <old@x>\n");
        assert_eq!(
            mailmap.canonical("commented@x".to_string()),
            "commented@x",
            "an alias on a comment line is not an alias"
        );
        assert_eq!(mailmap.canonical("also@x".to_string()), "also@x");
        assert_eq!(
            mailmap.canonical("old@x".to_string()),
            "new@x",
            "a real entry after the comments still applies"
        );
    }

    #[test]
    fn folding_two_aliases_adds_their_counts() {
        let mailmap = Mailmap::parse(b"<new@x> <old@x>\n");
        let counts = AHashMap::from([("old@x".to_string(), 7), ("new@x".to_string(), 3)]);
        assert_eq!(mailmap.fold(&counts), AHashMap::from([("new@x".to_string(), 10)]));
    }
}
