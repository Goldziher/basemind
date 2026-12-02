use std::collections::BTreeMap;
use std::path::Path;

use super::*;
use crate::path::RelPath;

fn git(root: &Path, args: &[&str]) {
    let output = crate::testing::git_command()
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// A provider over a hand-built linear history, newest commit last: no gix, no object store.
struct LinearHistory {
    commits: Vec<(CommitInfo, BTreeMap<RelPath, Vec<u8>>)>,
}

impl LinearHistory {
    fn index(&self, id: &str) -> Result<usize, GitError> {
        self.commits
            .iter()
            .position(|(commit, _)| commit.sha == id)
            .ok_or_else(|| GitError::RevParse {
                rev: id.to_string(),
                msg: "unknown commit".to_string(),
            })
    }
}

impl GitProvider for LinearHistory {
    fn resolve_rev(&self, rev: &str) -> Result<String, GitError> {
        match rev {
            "HEAD" => self.commits.last().map(|(commit, _)| commit.sha.clone()),
            other => self.index(other).ok().map(|at| self.commits[at].0.sha.clone()),
        }
        .ok_or_else(|| GitError::RevParse {
            rev: rev.to_string(),
            msg: "unknown revision".to_string(),
        })
    }

    fn commit(&self, id: &str) -> Result<CommitInfo, GitError> {
        Ok(self.commits[self.index(id)?].0.clone())
    }

    fn walk(&self, from: &str, path: Option<&RelPath>, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        let at = self.index(from)?;
        Ok(self.commits[..=at]
            .iter()
            .rev()
            .filter(|(commit, _)| path.is_none_or(|path| commit.files.iter().any(|(file, _)| file == path)))
            .map(|(commit, _)| commit.clone())
            .take(limit)
            .collect())
    }

    fn commit_files(&self, id: &str) -> Result<Vec<(RelPath, ChangeKind)>, GitError> {
        Ok(self.commits[self.index(id)?].0.files.clone())
    }

    fn read_blob(&self, id: &str, path: &RelPath) -> Result<Option<Vec<u8>>, GitError> {
        Ok(self.commits[self.index(id)?].1.get(path).cloned())
    }

    fn list_tree(&self, id: &str) -> Result<Vec<TreeEntry>, GitError> {
        Ok(self.commits[self.index(id)?]
            .1
            .keys()
            .map(|path| TreeEntry { path: path.clone() })
            .collect())
    }

    fn blame(&self, id: &str, path: &RelPath, _opts: &BlameOpts) -> Result<BlameResult, GitError> {
        Ok(BlameResult {
            path: path.clone(),
            suspect_sha: id.to_string(),
            hunks: Vec::new(),
            truncated: false,
            truncated_reason: None,
        })
    }

    fn is_shallow(&self) -> bool {
        false
    }

    fn status(&self) -> Option<WorkingTreeStatus> {
        None
    }
}

/// What a caller sees of a history through the trait alone.
fn observed(provider: &dyn GitProvider) -> (Vec<String>, Vec<String>, Option<Vec<u8>>) {
    let head = provider.resolve_rev("HEAD").expect("head");
    let all = provider.walk(&head, None, 10).expect("walk");
    let a = RelPath::from("a.rs");
    let touching_a = provider.walk(&head, Some(&a), 10).expect("walk path");
    let tree = provider.list_tree(&head).expect("tree");
    assert_eq!(tree, vec![TreeEntry { path: a.clone() }]);
    (
        all.into_iter().map(|commit| commit.summary).collect(),
        touching_a.into_iter().map(|commit| commit.summary).collect(),
        provider.read_blob(&head, &a).expect("blob"),
    )
}

fn linear_history() -> LinearHistory {
    let commit = |sha: &str, summary: &str| CommitInfo {
        sha: sha.to_string(),
        short_sha: sha.to_string(),
        summary: summary.to_string(),
        author: "Test".to_string(),
        author_email: "test@example.test".to_string(),
        author_time_unix: 0,
        body: String::new(),
        files: vec![(RelPath::from("a.rs"), ChangeKind::Added)],
    };
    let blobs = |text: &[u8]| BTreeMap::from([(RelPath::from("a.rs"), text.to_vec())]);
    LinearHistory {
        commits: vec![
            (commit("c1", "first"), blobs(b"fn a() {}\n")),
            (commit("c2", "second"), blobs(b"fn a() {}\nfn b() {}\n")),
        ],
    }
}

#[test]
fn a_second_provider_and_the_gix_provider_answer_the_same_questions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "first"]);
    std::fs::write(root.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    git(root, &["commit", "-qam", "second"]);

    let gix: Box<dyn GitProvider> = Box::new(Repo::discover(root).expect("repo"));
    let fake: Box<dyn GitProvider> = Box::new(linear_history());

    let expected = (
        vec!["second".to_string(), "first".to_string()],
        vec!["second".to_string(), "first".to_string()],
        Some(b"fn a() {}\nfn b() {}\n".to_vec()),
    );
    assert_eq!(observed(gix.as_ref()), expected);
    assert_eq!(observed(fake.as_ref()), expected);
}

#[test]
fn the_gix_provider_reports_status_only_with_a_work_tree() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    let checkout = Repo::discover(root).expect("repo");
    assert!(GitProvider::status(&checkout).is_some());

    let bare_dir = tempfile::tempdir().expect("tempdir");
    git(bare_dir.path(), &["init", "-q", "--bare", "-b", "main"]);
    let bare = Repo::open_bare(bare_dir.path()).expect("bare");
    assert!(GitProvider::status(&bare).is_none());
}

#[test]
fn the_gix_provider_names_an_unknown_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let repo = Repo::discover(dir.path()).expect("repo");
    assert!(GitProvider::commit(&repo, "0000000000000000000000000000000000000000").is_err());
}
