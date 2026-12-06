//! The churn ranking: lines changed beside commits, a file followed across a rename, and ownership
//! weighted by lines.

use super::*;

fn commit(email: &str, files: &[(&str, ChangeKind)]) -> CommitInfo {
    CommitInfo {
        sha: String::new(),
        short_sha: String::new(),
        summary: String::new(),
        author: "name".to_string(),
        author_email: email.to_string(),
        author_time_unix: 0,
        body: String::new(),
        files: files.iter().map(|(path, kind)| (RelPath::from(*path), *kind)).collect(),
        old_path: None,
    }
}

fn stat(path: &str, added: u32, removed: u32, renamed_from: Option<&str>) -> FileStat {
    FileStat {
        path: RelPath::from(path),
        added,
        removed,
        renamed_from: renamed_from.map(RelPath::from),
    }
}

fn row<'a>(rows: &'a [HotFileEntry], path: &str) -> &'a HotFileEntry {
    rows.iter()
        .find(|row| row.path == RelPath::from(path))
        .unwrap_or_else(|| panic!("no row for {path}"))
}

#[test]
fn a_one_line_and_a_hundred_line_commit_differ_in_lines_changed_not_in_commits() {
    let commits = vec![
        (
            commit("a@x", &[("one.rs", ChangeKind::Modified)]),
            vec![stat("one.rs", 1, 0, None)],
        ),
        (
            commit("a@x", &[("hundred.rs", ChangeKind::Modified)]),
            vec![stat("hundred.rs", 60, 40, None)],
        ),
    ];
    let rows = aggregate(&commits, None);
    assert_eq!(row(&rows, "one.rs").commits_touching, 1);
    assert_eq!(row(&rows, "hundred.rs").commits_touching, 1);
    assert_eq!(row(&rows, "one.rs").lines_changed, 1);
    assert_eq!(row(&rows, "hundred.rs").lines_changed, 100);
}

#[test]
fn a_file_renamed_once_is_one_row_counting_both_paths() {
    // Newest first: an edit of the new path, the move, an edit of the old path.
    let commits = vec![
        (
            commit("a@x", &[("new.rs", ChangeKind::Modified)]),
            vec![stat("new.rs", 2, 0, None)],
        ),
        (
            commit(
                "a@x",
                &[("new.rs", ChangeKind::Renamed), ("old.rs", ChangeKind::Deleted)],
            ),
            vec![stat("new.rs", 0, 0, Some("old.rs"))],
        ),
        (
            commit("a@x", &[("old.rs", ChangeKind::Modified)]),
            vec![stat("old.rs", 5, 1, None)],
        ),
    ];
    let rows = aggregate(&commits, None);
    assert_eq!(
        rows.len(),
        1,
        "no row for the old path: {:?}",
        rows.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
    let file = row(&rows, "new.rs");
    assert_eq!(file.commits_touching, 3);
    assert_eq!(file.modified, 3, "the move counts as a modification, as before");
    assert_eq!(file.deleted, 0, "the move's source is not a deletion");
    assert_eq!(file.lines_changed, 8);
    assert_eq!(file.old_path, Some(RelPath::from("old.rs")));
}

#[test]
fn a_file_moved_twice_reports_the_oldest_path() {
    let commits = vec![
        (
            commit("a@x", &[("c.rs", ChangeKind::Renamed), ("b.rs", ChangeKind::Deleted)]),
            vec![stat("c.rs", 0, 0, Some("b.rs"))],
        ),
        (
            commit("a@x", &[("b.rs", ChangeKind::Renamed), ("a.rs", ChangeKind::Deleted)]),
            vec![stat("b.rs", 0, 0, Some("a.rs"))],
        ),
        (commit("a@x", &[("a.rs", ChangeKind::Added)]), vec![]),
    ];
    let rows = aggregate(&commits, None);
    assert_eq!(rows.len(), 1);
    let file = row(&rows, "c.rs");
    assert_eq!(file.commits_touching, 3);
    assert_eq!(file.old_path, Some(RelPath::from("a.rs")));
}

#[test]
fn a_path_recreated_after_a_move_is_not_the_moved_file() {
    // Newest first: a new file at the old path, then the move away from it.
    let commits = vec![
        (
            commit("a@x", &[("old.rs", ChangeKind::Added)]),
            vec![stat("old.rs", 3, 0, None)],
        ),
        (
            commit(
                "a@x",
                &[("new.rs", ChangeKind::Renamed), ("old.rs", ChangeKind::Deleted)],
            ),
            vec![stat("new.rs", 0, 0, Some("old.rs"))],
        ),
    ];
    let rows = aggregate(&commits, None);
    assert_eq!(rows.len(), 2);
    assert_eq!(row(&rows, "old.rs").commits_touching, 1);
    assert_eq!(row(&rows, "new.rs").commits_touching, 1);
}

#[test]
fn ownership_is_weighted_by_lines_changed() {
    let commits = vec![
        (
            commit("Big@x", &[("a.rs", ChangeKind::Modified)]),
            vec![stat("a.rs", 90, 0, None)],
        ),
        (
            commit("small@x", &[("a.rs", ChangeKind::Modified)]),
            vec![stat("a.rs", 5, 5, None)],
        ),
    ];
    let rows = aggregate(&commits, None);
    let ownership = &row(&rows, "a.rs").ownership;
    assert_eq!(ownership.top_author, "big@x");
    assert_eq!(ownership.top_share, 90);
    assert_eq!(ownership.bus_factor, 1);
}

#[test]
fn a_commit_with_no_line_counts_still_counts_once_toward_ownership() {
    let commits = vec![(commit("a@x", &[("a.rs", ChangeKind::Added)]), vec![])];
    let rows = aggregate(&commits, None);
    let file = row(&rows, "a.rs");
    assert_eq!(file.lines_changed, 0);
    assert_eq!(file.ownership.top_author, "a@x");
    assert_eq!(file.ownership.top_share, 100);
}

#[test]
fn a_mailmap_folds_two_emails_of_one_person_into_one_owner() {
    let commits = vec![
        (
            commit("old@x", &[("a.rs", ChangeKind::Modified)]),
            vec![stat("a.rs", 5, 0, None)],
        ),
        (
            commit("new@x", &[("a.rs", ChangeKind::Modified)]),
            vec![stat("a.rs", 5, 0, None)],
        ),
    ];
    let without = aggregate(&commits, None);
    assert_eq!(row(&without, "a.rs").ownership.bus_factor, 2);

    let mailmap = Mailmap::parse(b"New Name <new@x> <old@x>\n");
    let rows = aggregate(&commits, Some(&mailmap));
    let ownership = &row(&rows, "a.rs").ownership;
    assert_eq!(ownership.top_author, "new@x");
    assert_eq!(ownership.top_share, 100);
    assert_eq!(ownership.bus_factor, 1);
}

#[test]
fn rows_rank_by_commits_by_default_and_by_lines_on_request() {
    let commits = vec![
        (
            commit(
                "a@x",
                &[("busy.rs", ChangeKind::Modified), ("big.rs", ChangeKind::Modified)],
            ),
            vec![stat("busy.rs", 1, 0, None), stat("big.rs", 500, 0, None)],
        ),
        (
            commit("a@x", &[("busy.rs", ChangeKind::Modified)]),
            vec![stat("busy.rs", 1, 0, None)],
        ),
    ];
    let ranked = |sort| {
        let mut rows = aggregate(&commits, None);
        rows.sort_by(|a, b| order(sort, a, b));
        rows.into_iter().map(|row| row.path.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(ranked(Sort::Commits), ["busy.rs", "big.rs"]);
    assert_eq!(ranked(Sort::Lines), ["big.rs", "busy.rs"]);
}

#[test]
fn sort_takes_commits_or_lines_only() {
    assert_eq!(parse_sort("git_churn", None).unwrap(), Sort::Commits);
    assert_eq!(parse_sort("git_churn", Some("commits")).unwrap(), Sort::Commits);
    assert_eq!(parse_sort("git_churn", Some("lines")).unwrap(), Sort::Lines);
    let error = parse_sort("git_churn", Some("size"))
        .expect_err("unknown sort")
        .to_string();
    assert!(
        error.contains("`commits` or `lines`") && error.contains("`size`"),
        "{error}"
    );
}
