//! The coupling counts: support, confidence and lift, the commit-size cap, the role filter and the
//! argument checks.

use super::*;

fn paths(names: &[&str]) -> Vec<RelPath> {
    names.iter().map(|name| RelPath::from(*name)).collect()
}

/// Ten commits: `a.rs` and `b.sql` together in eight, `a.rs` alone in two, `c.rs` once with `a.rs`.
fn ten_commits() -> Vec<(i64, Vec<RelPath>)> {
    let mut commits: Vec<(i64, Vec<RelPath>)> = (0..8).map(|i| (100 + i, paths(&["a.rs", "b.sql"]))).collect();
    commits.push((200, paths(&["a.rs"])));
    commits.push((201, paths(&["a.rs", "c.rs"])));
    commits
}

#[test]
fn a_file_changing_in_eight_of_ten_commits_with_the_target_has_support_eight_and_confidence_point_eight() {
    let tally = tally(&ten_commits(), &RelPath::from("a.rs"), 50);
    assert_eq!((tally.considered, tally.skipped, tally.target_commits), (10, 0, 10));
    let rows = tally.rows(2, |_| true);
    assert_eq!(
        rows,
        vec![CochangeRow {
            path: RelPath::from("b.sql"),
            support: 8,
            confidence: 0.8,
            lift: 1.0,
            last_seen: 107,
        }]
    );
}

#[test]
fn min_support_one_lists_a_file_seen_once() {
    let tally = tally(&ten_commits(), &RelPath::from("a.rs"), 50);
    let rows = tally.rows(1, |_| true);
    let listed: Vec<_> = rows.iter().map(|row| (row.path.to_string(), row.support)).collect();
    assert_eq!(listed, [("b.sql".to_string(), 8), ("c.rs".to_string(), 1)]);
}

#[test]
fn lift_compares_support_with_the_other_files_own_change_rate() {
    // Ten commits, `a.rs` in five. `b.sql` is in all ten, so sharing five with `a.rs` is what
    // chance gives: lift 1. `c.rs` is in two, both with `a.rs`: lift 2.
    let mut commits: Vec<(i64, Vec<RelPath>)> = vec![(1, paths(&["a.rs", "c.rs", "b.sql"])); 2];
    commits.extend(vec![(2, paths(&["a.rs", "b.sql"])); 3]);
    commits.extend(vec![(3, paths(&["b.sql"])); 5]);
    let rows = tally(&commits, &RelPath::from("a.rs"), 50).rows(1, |_| true);
    let lift = |name: &str| rows.iter().find(|row| row.path.to_string() == name).unwrap().lift;
    assert_eq!(lift("c.rs"), 2.0);
    assert_eq!(lift("b.sql"), 1.0);
}

#[test]
fn a_commit_over_the_file_cap_contributes_nothing() {
    let mut commits = ten_commits();
    let sweep: Vec<RelPath> = (0..51)
        .map(|i| RelPath::from(format!("f{i}.rs")))
        .chain(paths(&["a.rs", "b.sql"]))
        .collect();
    commits.push((300, sweep));
    let tally = tally(&commits, &RelPath::from("a.rs"), 50);
    assert_eq!((tally.considered, tally.skipped, tally.target_commits), (10, 1, 10));
    let rows = tally.rows(1, |_| true);
    assert!(rows.iter().all(|row| !row.path.to_string().starts_with('f')));
    assert_eq!(rows[0].support, 8);
}

#[test]
fn a_commit_at_the_file_cap_still_counts() {
    let commits = vec![(1, paths(&["a.rs", "b.rs"]))];
    assert_eq!(tally(&commits, &RelPath::from("a.rs"), 2).considered, 1);
    assert_eq!(tally(&commits, &RelPath::from("a.rs"), 1).skipped, 1);
}

#[test]
fn rows_keep_only_what_the_filter_admits() {
    let rows = tally(&ten_commits(), &RelPath::from("a.rs"), 50).rows(1, |path| path.to_string() != "b.sql");
    let listed: Vec<_> = rows.iter().map(|row| row.path.to_string()).collect();
    assert_eq!(listed, ["c.rs"]);
}

#[test]
fn a_target_no_commit_touched_has_no_rows() {
    let tally = tally(&ten_commits(), &RelPath::from("missing.rs"), 50);
    assert_eq!(tally.target_commits, 0);
    assert!(tally.rows(1, |_| true).is_empty());
}

#[test]
fn generated_and_vendored_are_excluded_unless_included() {
    let default = excluded_roles(&[]).unwrap();
    assert_eq!(default, [Role::Generated, Role::Vendored]);
    let generated_back = excluded_roles(&["generated".to_string()]).unwrap();
    assert_eq!(generated_back, [Role::Vendored]);
}

#[test]
fn an_unknown_role_is_refused() {
    let error = excluded_roles(&["binary".to_string()])
        .expect_err("unknown role")
        .to_string();
    assert!(error.contains("unknown role `binary`"), "{error}");
}

#[test]
fn zero_is_refused_for_the_counts() {
    for name in ["min_support", "max_files", "limit"] {
        let error = at_least_one(name, Some(0), 5).expect_err(name).to_string();
        assert!(error.contains(&format!("`{name}` must be at least 1")), "{error}");
    }
    assert_eq!(at_least_one("limit", None, 5).unwrap(), 5);
    assert_eq!(at_least_one("limit", Some(7), 5).unwrap(), 7);
}

fn moved(path: &str, from: &str) -> FileStat {
    FileStat {
        path: RelPath::from(path),
        added: 0,
        removed: 0,
        renamed_from: Some(RelPath::from(from)),
    }
}

/// Three commits, newest first: `new.rs` with `b.rs`, the move `old.rs` -> `new.rs`, and `old.rs`
/// with `b.rs`.
fn a_window_with_one_move() -> Window {
    let mut window = Window::default();
    window.commit_files = vec![
        (3, paths(&["new.rs", "b.rs"])),
        (2, paths(&["new.rs", "old.rs"])),
        (1, paths(&["old.rs", "b.rs"])),
    ];
    window.commit_shas = vec!["c3".to_string(), "c2".to_string(), "c1".to_string()];
    window
}

fn stats_of(sha: &str) -> Vec<FileStat> {
    match sha {
        "c2" => vec![moved("new.rs", "old.rs")],
        _ => Vec::new(),
    }
}

#[test]
fn a_file_renamed_once_couples_across_both_paths() {
    let mut window = a_window_with_one_move();
    window.follow_renames(stats_of);
    assert!(window.renames_followed);
    assert_eq!(window.commit_files[0].1, paths(&["b.rs", "new.rs"]));
    assert_eq!(
        window.commit_files[1].1,
        paths(&["new.rs"]),
        "the move's source is not listed"
    );
    assert_eq!(
        window.commit_files[2].1,
        paths(&["b.rs", "new.rs"]),
        "the old path is the new one"
    );
    let target = window
        .renamed_to
        .get(&RelPath::from("old.rs"))
        .expect("old.rs was moved");
    assert_eq!(target, &RelPath::from("new.rs"));
    let rows = tally(&window.commit_files, target, 50).rows(1, |_| true);
    let listed: Vec<_> = rows.iter().map(|row| (row.path.to_string(), row.support)).collect();
    assert_eq!(
        listed,
        [("b.rs".to_string(), 2)],
        "b.rs changed with the file under both names"
    );
}

#[test]
fn without_renames_a_move_splits_the_file_in_two() {
    let window = a_window_with_one_move();
    let rows = tally(&window.commit_files, &RelPath::from("new.rs"), 50).rows(1, |_| true);
    let listed: Vec<_> = rows.iter().map(|row| (row.path.to_string(), row.support)).collect();
    assert_eq!(listed, [("b.rs".to_string(), 1), ("old.rs".to_string(), 1)]);
}
