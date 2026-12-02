//! The coupling counts: support, confidence and lift, the file cap, the role filter and the
//! argument bounds.

use super::*;
use crate::git::ChangeKind;

fn commit(time: i64, files: &[&str]) -> CommitInfo {
    CommitInfo {
        sha: String::new(),
        short_sha: String::new(),
        summary: String::new(),
        author: "name".to_string(),
        author_email: "a@x".to_string(),
        author_time_unix: time,
        body: String::new(),
        files: files
            .iter()
            .map(|path| (RelPath::from(*path), ChangeKind::Modified))
            .collect(),
    }
}

fn tally(commits: impl IntoIterator<Item = CommitInfo>, max_commit_files: u32) -> Tally {
    let mut tally = Tally::new(RelPath::from("a.rs"), max_commit_files);
    for commit in commits {
        tally.add(commit);
    }
    tally
}

fn keep_all(_: &RelPath) -> bool {
    true
}

/// `a.rs` and `b.sql` change together in 8 of 10 commits; `a.rs` alone in the other two.
fn eight_of_ten() -> Vec<CommitInfo> {
    (0..10)
        .map(|i| {
            if i < 8 {
                commit(i, &["a.rs", "b.sql"])
            } else {
                commit(i, &["a.rs"])
            }
        })
        .collect()
}

#[test]
fn a_file_changing_with_the_target_in_eight_of_ten_commits_has_support_eight_and_confidence_point_eight() {
    let tally = tally(eight_of_ten(), 50);
    assert_eq!((tally.considered, tally.target_commits), (10, 10));
    let rows = tally.rows(2, keep_all);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, RelPath::from("b.sql"));
    assert_eq!(rows[0].support, 8);
    assert_eq!(rows[0].confidence, 0.8);
    // b.sql changes only with a.rs: 8 * 10 / (10 * 8).
    assert_eq!(rows[0].lift, 1.0);
    assert_eq!(rows[0].last_seen, 7);
}

#[test]
fn lift_compares_with_how_often_the_other_file_changes_at_all() {
    // c.rs changes in 6 of 10 commits, 3 of them with a.rs (3 of a.rs's 4 commits).
    let mut commits = vec![
        commit(1, &["a.rs", "c.rs"]),
        commit(2, &["a.rs", "c.rs"]),
        commit(3, &["a.rs", "c.rs"]),
        commit(4, &["a.rs"]),
    ];
    commits.extend((5..11).map(|i| commit(i, if i < 8 { &["c.rs"] } else { &["z.rs"] })));
    let tally = tally(commits, 50);
    let rows = tally.rows(1, keep_all);
    let c = rows.iter().find(|row| row.path == RelPath::from("c.rs")).expect("c.rs");
    assert_eq!((c.support, c.confidence), (3, 0.75));
    // 3 * 10 / (4 * 5)
    assert_eq!(c.lift, 1.5);
}

#[test]
fn a_commit_over_the_file_cap_does_not_contribute() {
    let wide: Vec<String> = (0..60).map(|i| format!("f{i}.rs")).collect();
    let mut files: Vec<&str> = wide.iter().map(String::as_str).collect();
    files.push("a.rs");
    let tally = tally([commit(1, &files), commit(2, &["a.rs", "b.sql"]), commit(3, &["a.rs", "b.sql"])], 50);
    assert_eq!((tally.considered, tally.skipped, tally.target_commits), (2, 1, 2));
    let rows = tally.rows(1, keep_all);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, RelPath::from("b.sql"));
}

#[test]
fn a_file_below_the_minimum_support_is_left_out() {
    let tally = tally([commit(1, &["a.rs", "b.sql"]), commit(2, &["a.rs", "c.sql"]), commit(3, &["a.rs", "c.sql"])], 50);
    let paths: Vec<RelPath> = tally.rows(2, keep_all).into_iter().map(|row| row.path).collect();
    assert_eq!(paths, [RelPath::from("c.sql")]);
}

#[test]
fn rows_sort_by_support_then_lift_then_path() {
    let tally = tally(
        [
            commit(1, &["a.rs", "b.rs", "c.rs"]),
            commit(2, &["a.rs", "b.rs", "c.rs"]),
            commit(3, &["a.rs", "d.rs"]),
            commit(4, &["a.rs", "d.rs"]),
            commit(5, &["a.rs", "d.rs"]),
        ],
        50,
    );
    let paths: Vec<String> = tally
        .rows(2, keep_all)
        .into_iter()
        .map(|row| row.path.to_string())
        .collect();
    assert_eq!(paths, ["d.rs", "b.rs", "c.rs"]);
}

#[test]
fn a_target_no_commit_touched_has_no_rows() {
    let tally = tally([commit(1, &["x.rs", "y.rs"])], 50);
    assert_eq!(tally.target_commits, 0);
    assert!(tally.rows(1, keep_all).is_empty());
}

#[test]
fn generated_and_vendored_paths_are_told_apart_from_product_code() {
    let roles = PathRoles::from_scan(&crate::config::Config::with_defaults().scan);
    assert!(is_generated_or_vendored(&roles, &RelPath::from("node_modules/pkg/index.js")));
    assert!(is_generated_or_vendored(&roles, &RelPath::from("api/service.pb.go")));
    assert!(!is_generated_or_vendored(&roles, &RelPath::from("src/lib.rs")));
}

fn params(path: &str) -> CochangeParams {
    CochangeParams {
        path: RelPath::from(path),
        since: None,
        min_support: None,
        max_commit_files: None,
        include_generated: false,
        limit: None,
    }
}

#[test]
fn defaults_apply_and_the_limit_is_capped() {
    let options = Options::parse(&params("a.rs")).expect("defaults");
    assert_eq!(
        (options.since.as_str(), options.min_support, options.max_commit_files, options.limit),
        ("90d", 2, 50, 20)
    );
    let wide = CochangeParams {
        limit: Some(10_000),
        ..params("a.rs")
    };
    assert_eq!(Options::parse(&wide).expect("capped").limit, 200);
}

#[test]
fn zero_bounds_and_an_empty_path_are_refused() {
    for bad in [
        params(""),
        CochangeParams {
            min_support: Some(0),
            ..params("a.rs")
        },
        CochangeParams {
            max_commit_files: Some(0),
            ..params("a.rs")
        },
        CochangeParams {
            limit: Some(0),
            ..params("a.rs")
        },
    ] {
        let error = Options::parse(&bad).err().expect("refused").to_string();
        assert!(error.contains("git_cochange"), "{error}");
    }
}
