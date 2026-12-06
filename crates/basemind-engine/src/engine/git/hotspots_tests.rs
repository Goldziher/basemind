//! The hotspot ranking: the window walk, the top-slice thresholds, the coincidence rule and the
//! function length, and the window of a clone unshallowed while it is served.

use super::*;
use crate::git::ChangeKind;

fn commit(time: i64, email: &str, files: &[&str]) -> CommitInfo {
    CommitInfo {
        sha: String::new(),
        short_sha: String::new(),
        summary: String::new(),
        author: "name".to_string(),
        author_email: email.to_string(),
        author_time_unix: time,
        body: String::new(),
        files: files
            .iter()
            .map(|path| (RelPath::from(*path), ChangeKind::Modified))
            .collect(),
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

fn signals(commits: u32, lines: u32) -> Signals {
    Signals {
        commits,
        authors: 1,
        lines,
        ..Signals::default()
    }
}

#[test]
fn since_takes_days_weeks_and_years_only() {
    assert_eq!(parse_since("90d").unwrap(), 90 * SECS_PER_DAY);
    assert_eq!(parse_since("2w").unwrap(), 14 * SECS_PER_DAY);
    assert_eq!(parse_since("1y").unwrap(), 365 * SECS_PER_DAY);
    for bad in ["", "d", "0d", "-3d", "6m", "90", "1.5w", "9999999999999999y"] {
        let error = parse_since(bad).expect_err(bad).to_string();
        assert!(error.contains("`90d`, `12w` or `1y`"), "{bad}: {error}");
    }
}

/// A commit's commit time when it is its author time.
fn committed_when_authored(commit: &CommitInfo) -> Option<i64> {
    Some(commit.author_time_unix)
}

#[test]
fn the_window_ends_at_the_given_end_and_counts_commits_and_authors_per_path() {
    let day = SECS_PER_DAY;
    let history = [
        commit(100 * day, "A@x", &["a.rs", "b.rs"]),
        commit(99 * day, "a@x", &["a.rs"]),
        commit(95 * day, "b@x", &["a.rs"]),
        // Older than the 7-day window: not counted.
        commit(50 * day, "c@x", &["a.rs", "c.rs"]),
    ];
    let window = collect_window(
        |skip, take| history.iter().skip(skip).take(take).cloned().collect(),
        committed_when_authored,
        101 * day,
        7 * day,
        INDEXED_COMMIT_CAP,
        false,
        false,
    );
    assert_eq!((window.start, window.end), (94 * day, 101 * day));
    assert_eq!(window.commits, 3);
    let (commits, authors) = &window.per_path[&RelPath::from("a.rs")];
    // `A@x` and `a@x` are one author.
    assert_eq!((*commits, authors.len()), (3, 2));
    assert_eq!(window.per_path[&RelPath::from("b.rs")].0, 1);
    assert!(!window.per_path.contains_key(&RelPath::from("c.rs")));
    assert_eq!(window.truncated_reason, None);
}

#[test]
fn one_backdated_commit_does_not_end_the_window_but_a_run_of_them_does() {
    let day = SECS_PER_DAY;
    let mut history = vec![commit(100 * day, "a@x", &["a.rs"]), commit(1, "a@x", &["old.rs"])];
    history.push(commit(99 * day, "a@x", &["late.rs"]));
    history.extend((0..OUT_OF_WINDOW_RUN).map(|_| commit(1, "a@x", &["old.rs"])));
    history.push(commit(98 * day, "a@x", &["beyond.rs"]));
    let window = collect_window(
        |skip, take| history.iter().skip(skip).take(take).cloned().collect(),
        committed_when_authored,
        100 * day,
        7 * day,
        INDEXED_COMMIT_CAP,
        false,
        false,
    );
    assert!(window.per_path.contains_key(&RelPath::from("late.rs")));
    assert!(!window.per_path.contains_key(&RelPath::from("beyond.rs")));
    assert!(!window.per_path.contains_key(&RelPath::from("old.rs")));
}

#[test]
fn a_run_of_commits_authored_before_the_window_but_made_in_it_does_not_end_the_walk() {
    let day = SECS_PER_DAY;
    let mut rebased = commit(1, "a@x", &["rebased.rs"]);
    rebased.sha = "rebased".to_string();
    let mut history = vec![commit(100 * day, "a@x", &["head.rs"])];
    history.extend(std::iter::repeat_n(rebased, OUT_OF_WINDOW_RUN + 10));
    history.push(commit(98 * day, "b@x", &["beyond.rs"]));
    let window = collect_window(
        |skip, take| history.iter().skip(skip).take(take).cloned().collect(),
        |commit: &CommitInfo| {
            Some(if commit.sha == "rebased" {
                99 * day
            } else {
                commit.author_time_unix
            })
        },
        100 * day,
        7 * day,
        INDEXED_COMMIT_CAP,
        false,
        false,
    );
    assert_eq!(window.commits, 2);
    let mut paths: Vec<&str> = window.per_path.keys().map(|path| path.as_str().unwrap()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["beyond.rs", "head.rs"]);
    assert_eq!(window.truncated_reason, None);
}

#[test]
fn a_commit_authored_after_the_end_is_skipped_and_both_ends_are_inclusive() {
    let day = SECS_PER_DAY;
    let history = [
        // HEAD, authored a day after it was made: after the window's end.
        commit(101 * day, "a@x", &["future.rs"]),
        commit(100 * day, "a@x", &["at_end.rs"]),
        commit(93 * day, "b@x", &["at_start.rs"]),
        commit(92 * day, "c@x", &["before.rs"]),
    ];
    let window = collect_window(
        |skip, take| history.iter().skip(skip).take(take).cloned().collect(),
        committed_when_authored,
        100 * day,
        7 * day,
        INDEXED_COMMIT_CAP,
        false,
        false,
    );
    assert_eq!((window.start, window.end), (93 * day, 100 * day));
    assert_eq!(window.commits, 2);
    let mut paths: Vec<&str> = window.per_path.keys().map(|path| path.as_str().unwrap()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["at_end.rs", "at_start.rs"]);
}

#[test]
fn the_walk_stops_at_its_cap_and_says_so() {
    let history: Vec<CommitInfo> = (0..30).map(|i| commit(1000 - i, "a@x", &["a.rs"])).collect();
    let window = collect_window(
        |skip, take| history.iter().skip(skip).take(take).cloned().collect(),
        committed_when_authored,
        1000,
        SECS_PER_DAY,
        10,
        false,
        false,
    );
    assert_eq!(window.commits, 10);
    assert_eq!(window.truncated_reason, Some("commit_cap"));
}

#[test]
fn a_file_renamed_in_the_window_counts_both_paths_under_its_newest_one() {
    let day = SECS_PER_DAY;
    let named = |sha: &str, time: i64, email: &str, files: &[&str]| CommitInfo {
        sha: sha.to_string(),
        ..commit(time, email, files)
    };
    // Newest first: `a.rs` is renamed to `b.rs` in the middle commit, after an older commit that
    // still wrote `a.rs` and before the newest one that wrote `b.rs`.
    let history = [
        named("c3", 100 * day, "a@x", &["b.rs"]),
        named("c2", 99 * day, "b@x", &["a.rs", "b.rs"]),
        named("c1", 98 * day, "c@x", &["a.rs"]),
    ];
    let mut window = collect_window(
        |skip, take| history.iter().skip(skip).take(take).cloned().collect(),
        committed_when_authored,
        100 * day,
        7 * day,
        INDEXED_COMMIT_CAP,
        false,
        true,
    );
    let stats = [
        vec![stat("b.rs", 10, 0, None)],
        vec![stat("b.rs", 0, 0, Some("a.rs"))],
        vec![stat("a.rs", 5, 2, None)],
    ];
    let mut stats = stats.into_iter();
    window.tally_lines(|_| stats.next().unwrap_or_default());

    assert!(
        !window.per_path.contains_key(&RelPath::from("a.rs")),
        "the old path is folded away: {:?}",
        window.per_path.keys().collect::<Vec<_>>()
    );
    let (commits, authors) = &window.per_path[&RelPath::from("b.rs")];
    assert_eq!(*commits, 3, "the rename's old-path commit is counted");
    assert_eq!(authors.len(), 3, "with its author");
    assert_eq!(
        window.lines_changed[&RelPath::from("b.rs")],
        17,
        "10 + 0 + (5 added + 2 removed), from the same commits"
    );
}

#[test]
fn symbol_rows_refuse_the_file_only_arguments_that_would_do_nothing() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("a.rs"), "fn a() {}\n").expect("write");
    git(root, &["add", "a.rs"]);
    git(root, &["commit", "-qm", "c1"]);
    let repo = std::sync::Arc::new(crate::git::Repo::discover(root).expect("repo"));
    let cache_dir = tempfile::tempdir().expect("cache dir");
    let ws = workspace_over(root, cache_dir.path(), repo, None);
    let symbol_params = |sort: Option<&str>, mailmap: Option<&str>| HotspotsParams {
        since: None,
        until: None,
        rev: None,
        path: None,
        limit: None,
        granularity: Some("symbol".to_string()),
        sort: sort.map(str::to_string),
        mailmap: mailmap.map(RelPath::from),
    };

    let error = ws
        .git_hotspots(symbol_params(Some("lines"), None))
        .expect_err("`sort` ranks file rows")
        .to_string();
    assert!(
        error.contains("`sort`") && error.contains("granularity: symbol"),
        "{error}"
    );

    let error = ws
        .git_hotspots(symbol_params(None, Some("mailmap.txt")))
        .expect_err("`mailmap` folds file ownership")
        .to_string();
    assert!(
        error.contains("`mailmap`") && error.contains("granularity: symbol"),
        "{error}"
    );
}

#[test]
fn a_threshold_is_the_smallest_value_held_by_at_most_the_slice() {
    // Twenty files at ten percent: the top two.
    assert_eq!(threshold((1..=20).rev(), 10), Some(19));
    // 3 files: the slice is at least one file.
    assert_eq!(threshold([5, 9, 1].into_iter(), 10), Some(9));
    // A tie that overflows the slice is out whole: the value above it is the cut.
    assert_eq!(threshold([9, 7, 7, 7, 1, 1, 1, 1, 1, 1, 1].into_iter(), 20), Some(9));
    assert_eq!(threshold([7, 7, 7, 1, 1, 1, 1, 1, 1, 1, 1].into_iter(), 10), None);
    assert_eq!(threshold([2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1].into_iter(), 10), Some(2));
    assert_eq!(threshold([1, 1, 1, 1].into_iter(), 10), None);
    assert_eq!(threshold([3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0].into_iter(), 50), Some(3));
    // A zero is never in a top slice.
    assert_eq!(threshold([0, 0, 0].into_iter(), 10), None);
    assert_eq!(threshold([4].into_iter(), 10), Some(4));
    assert_eq!(threshold(std::iter::empty(), 10), None);
}

#[test]
fn a_file_is_reported_when_two_signals_coincide_sorted_by_how_many() {
    let mut files: Vec<(RelPath, Signals)> = (0..17)
        .map(|i| (RelPath::from(format!("small{i:02}.rs")), signals(1, 10)))
        .collect();
    // Churned and large: commits, lines.
    files.push((RelPath::from("hot.rs"), signals(9, 900)));
    // Churned, many authors and the longest function: three signals.
    let mut hottest = signals(8, 800);
    hottest.authors = 5;
    hottest.longest_function = Some(200);
    hottest.longest_function_at = Some("big:3".to_string());
    files.push((RelPath::from("hottest.rs"), hottest));
    // Large only: one signal is not a hotspot.
    files.push((RelPath::from("large.rs"), signals(1, 5000)));

    // 20 files: each slice is the top 2.
    let (thresholds, rows) = rank(files, 10, Sort::Commits);
    assert_eq!(thresholds.commits, Some(8));
    assert_eq!(thresholds.authors, Some(5));
    assert_eq!(thresholds.lines, Some(900));
    assert_eq!(thresholds.longest_function, Some(200));
    assert_eq!((thresholds.symbols, thresholds.importers), (None, None));
    let got: Vec<(&str, Vec<&str>)> = rows
        .iter()
        .map(|row| {
            (
                row.path.as_str().unwrap(),
                row.signals.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("hottest.rs", vec!["commits", "authors", "longest_function"]),
            ("hot.rs", vec!["commits", "lines"]),
        ]
    );
    assert_eq!(rows[0].longest_function_at.as_deref(), Some("big:3"));
}

#[test]
fn a_rewrite_outranks_a_busy_one_line_fix_on_sort_lines() {
    let mut files: Vec<(RelPath, Signals)> = (0..10)
        .map(|i| (RelPath::from(format!("sub{i:02}.rs")), signals(1, 1)))
        .collect();
    // A one-line fix made five times, and a single 400-line rewrite.
    let mut fix = signals(5, 100);
    fix.lines_changed = 5;
    let mut rewrite = signals(1, 400);
    rewrite.lines_changed = 400;
    rewrite.symbols = 5;
    files.push((RelPath::from("fix.rs"), fix));
    files.push((RelPath::from("rewrite.rs"), rewrite));

    let ranked = |sort| {
        rank(files.clone(), 10, sort)
            .1
            .into_iter()
            .map(|row| row.path.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(ranked(Sort::Commits), ["fix.rs", "rewrite.rs"]);
    assert_eq!(ranked(Sort::Lines), ["rewrite.rs", "fix.rs"]);
    let (_, rows) = rank(files, 10, Sort::Lines);
    assert_eq!(rows[0].lines_changed, 400);
    assert_eq!(rows[1].lines_changed, 5);
}

#[test]
fn sort_takes_commits_or_lines_or_nothing_else() {
    assert_eq!(parse_sort("git_hotspots", None).unwrap(), Sort::Commits);
    assert_eq!(parse_sort("git_hotspots", Some("lines")).unwrap(), Sort::Lines);
    let error = parse_sort("git_hotspots", Some("size"))
        .expect_err("unknown sort")
        .to_string();
    assert!(error.contains("`commits` or `lines`"), "{error}");
}

#[test]
fn scope_is_the_path_or_a_directory_above_it() {
    let path = RelPath::from("src/engine/git/log.rs");
    assert!(in_scope(&path, None));
    assert!(in_scope(&path, Some(b"src/engine")));
    assert!(in_scope(&path, Some(b"src/engine/git/log.rs")));
    assert!(!in_scope(&path, Some(b"src/eng")));
    assert!(!in_scope(&path, Some(b"tests")));
}

#[test]
fn the_longest_function_is_measured_in_lines_from_its_byte_span() {
    let source = b"fn a() {}\nfn b() {\n  x();\n  y();\n}\nstruct S {\n\n\n\n}\n";
    let symbol = |name: &str, kind, start: usize, end: usize| crate::extract::Symbol {
        name: name.to_string(),
        kind,
        start_byte: start as u32,
        end_byte: end as u32,
        start_row: 0,
        start_col: 0,
        signature: None,
        decorators: Vec::new(),
        scope: Default::default(),
    };
    let b_start = 10;
    let b_end = b_start + 24;
    let symbols = [
        symbol("a", SymbolKind::Function, 0, 9),
        symbol("b", SymbolKind::Method, b_start, b_end),
        // A longer struct is not a function.
        symbol("S", SymbolKind::Struct, b_end + 1, source.len() - 1),
    ];
    assert_eq!(&source[b_start..b_end], b"fn b() {\n  x();\n  y();\n}");
    assert_eq!(longest_function(&symbols, source), Some((4, "b:2".to_string())));
    assert_eq!(longest_function(&symbols[2..], source), None);
}

fn git(root: &std::path::Path, args: &[&str]) {
    let status = crate::testing::git_command()
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A `--depth 1` clone, under `dir`, of an upstream whose three commits each change `a.rs`.
fn shallow_clone_of_three_commits(dir: &std::path::Path) -> std::path::PathBuf {
    let upstream = dir.join("upstream");
    std::fs::create_dir_all(&upstream).expect("mkdir");
    git(&upstream, &["init", "-q"]);
    git(&upstream, &["config", "commit.gpgsign", "false"]);
    for i in 0..3 {
        std::fs::write(upstream.join("a.rs"), format!("line {i}\n")).expect("write");
        git(&upstream, &["add", "a.rs"]);
        git(&upstream, &["commit", "-qm", &format!("rev {i}")]);
    }
    let url = format!("file://{}", upstream.display());
    git(dir, &["clone", "-q", "--depth", "1", &url, "clone"]);
    dir.join("clone")
}

fn workspace_over(
    root: &std::path::Path,
    cache: &std::path::Path,
    repo: std::sync::Arc<crate::git::Repo>,
    history: Option<std::sync::Arc<crate::git_history::GitHistoryIndex>>,
) -> Workspace {
    let store = crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store");
    Workspace::new(
        store,
        root.to_path_buf(),
        std::sync::Arc::new(crate::config::Config::with_defaults()),
        Some(repo),
        std::sync::Arc::new(crate::git_cache::GitCache::open(cache, 4, true).expect("git cache")),
        history,
        crate::engine::workspace::OpenOptions {
            background: true,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
}

/// Run with and without a git-history index built while the clone was shallow: the index indexes
/// HEAD before and after the unshallow, and the git cache saw the shallow walk first.
#[test]
fn hotspots_count_the_history_an_unshallowed_clone_gained() {
    crate::store::init_isolated_cache();
    for indexed in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let clone = shallow_clone_of_three_commits(dir.path());
        let cache_dir = tempfile::tempdir().expect("cache dir");
        let history_dir = tempfile::tempdir().expect("history dir");
        let repo = std::sync::Arc::new(crate::git::Repo::discover(&clone).expect("repo"));
        assert!(repo.is_shallow());
        let history = indexed.then(|| {
            let index = crate::git_history::GitHistoryIndex::open(history_dir.path()).expect("history index");
            crate::git_history::builder::sync(&index, &repo, history_dir.path()).expect("sync");
            assert_eq!(index.commit_count(), 1);
            std::sync::Arc::new(index)
        });
        let ws = workspace_over(&clone, cache_dir.path(), std::sync::Arc::clone(&repo), history);
        let window_commits = || {
            ws.git_hotspots(HotspotsParams {
                since: None,
                until: None,
                rev: None,
                path: None,
                limit: None,
                granularity: None,
                sort: None,
                mailmap: None,
            })
            .expect("hotspots")
            .commits
        };
        assert_eq!(window_commits(), 1, "indexed: {indexed}");

        git(&clone, &["fetch", "-q", "--unshallow"]);
        assert!(!repo.is_shallow());
        assert_eq!(window_commits(), 3, "indexed: {indexed}");
    }
}

/// Without a git-history index for HEAD, both `git churn` and `git hotspots` answer from the live
/// walk and say so with `partial`; with one they do not. The counts are real either way.
#[test]
fn the_live_walk_answers_partial_and_the_index_does_not() {
    crate::store::init_isolated_cache();
    for indexed in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        for i in 0..3 {
            std::fs::write(root.join("a.rs"), format!("pub const A: u32 = {i};\n")).expect("write");
            git(root, &["add", "a.rs"]);
            git(root, &["commit", "-qm", &format!("rev {i}")]);
        }
        let repo = std::sync::Arc::new(crate::git::Repo::discover(root).expect("repo"));
        let history_dir = tempfile::tempdir().expect("history dir");
        let history = indexed.then(|| {
            let index = crate::git_history::GitHistoryIndex::open(history_dir.path()).expect("history index");
            crate::git_history::builder::sync(&index, &repo, history_dir.path()).expect("sync");
            std::sync::Arc::new(index)
        });
        let cache_dir = tempfile::tempdir().expect("cache dir");
        let ws = workspace_over(root, cache_dir.path(), std::sync::Arc::clone(&repo), history);

        let churn = ws
            .git_churn(crate::engine::types::git::HotFilesParams {
                window: None,
                top_k: None,
                sort: None,
                mailmap: None,
            })
            .expect("churn");
        assert_eq!(churn.total_files_changed, 1, "indexed: {indexed}");
        assert_eq!(churn.partial, !indexed, "indexed: {indexed}");

        let hotspots = ws
            .git_hotspots(HotspotsParams {
                since: None,
                until: None,
                rev: None,
                path: None,
                limit: None,
                granularity: None,
                sort: None,
                mailmap: None,
            })
            .expect("hotspots");
        assert_eq!(hotspots.partial, !indexed, "indexed: {indexed}");
        assert_eq!(hotspots.commits, 3, "indexed: {indexed}");
    }
}

fn shares(counts: &[(&str, u32)]) -> Ownership {
    ownership(&counts.iter().map(|(author, n)| (author.to_string(), *n)).collect())
}

#[test]
fn a_file_with_one_author_has_a_bus_factor_of_one() {
    assert_eq!(
        shares(&[("a@x", 7)]),
        Ownership {
            top_author: "a@x".to_string(),
            top_share: 100,
            bus_factor: 1
        }
    );
}

#[test]
fn an_even_three_way_split_has_a_bus_factor_of_three() {
    let owners = shares(&[("c@x", 4), ("a@x", 4), ("b@x", 4)]);
    assert_eq!(
        owners,
        Ownership {
            top_author: "a@x".to_string(),
            top_share: 33,
            bus_factor: 3
        },
        "a tie names the alphabetically first author"
    );
}

#[test]
fn authors_are_counted_until_their_commits_reach_eighty_percent() {
    // 6 of 10 is short of 80%; adding the second author reaches 90%.
    let owners = shares(&[("a@x", 6), ("b@x", 3), ("c@x", 1)]);
    assert_eq!((owners.top_share, owners.bus_factor), (60, 2));
    // A dominant author alone covers it.
    assert_eq!(shares(&[("a@x", 9), ("b@x", 1)]).bus_factor, 1);
}

#[test]
fn the_window_counts_each_authors_commits_per_path() {
    let day = SECS_PER_DAY;
    let history = [
        commit(100 * day, "A@x", &["a.rs"]),
        commit(99 * day, "a@x", &["a.rs"]),
        commit(98 * day, "b@x", &["a.rs", "b.rs"]),
    ];
    let window = collect_window(
        |skip, take| history.iter().skip(skip).take(take).cloned().collect(),
        committed_when_authored,
        100 * day,
        7 * day,
        100,
        true,
        false,
    );
    let (_, authors) = &window.per_path[&RelPath::from("a.rs")];
    assert_eq!(shares_of(authors), [("a@x".to_string(), 2), ("b@x".to_string(), 1)]);
    assert_eq!(ownership(authors).top_share, 67);
}

fn shares_of(authors: &AHashMap<String, u32>) -> Vec<(String, u32)> {
    let mut all: Vec<(String, u32)> = authors.iter().map(|(author, n)| (author.clone(), *n)).collect();
    all.sort();
    all
}
