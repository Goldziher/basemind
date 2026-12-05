//! A scan of a fresh checkout of an indexed revision. Every file of a clone has a new stamp, so the
//! staging index of the checkout is what vouches that a file is the one already indexed: with no file
//! changed the scan reads nothing and runs no resolve pass; with a few files changed it reads those
//! and runs the scoped pass, and the resolution rows equal those of a scan from scratch.
//!
//! A case skips (rather than fails) when the TypeScript grammar cannot be fetched.
#![cfg(feature = "code-intel-js")]

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use basemind::config::ConfigV1;
use basemind::intel::resolve_state::ResolveMode;
use basemind::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use basemind::store::{FileEntry, Store, VIEW_WORKING};

const HELPER: &str = "export function helper() {\n  return 1;\n}\n";
const HELPER_MOVED: &str = "const pad = 0;\nexport function helper() {\n  return pad + 1;\n}\n";
const BARREL: &str = "import { helper } from './impl';\nexport { helper };\n";
const APP: &str = "import { helper } from './index';\nexport const run = () => helper();\n";
const FILLER_EDITED: &str = "export const f0 = 10;\n";

const FILES: [(&str, &str); 8] = [
    ("impl.ts", HELPER),
    ("index.ts", BARREL),
    ("app.ts", APP),
    ("f0.ts", "export const f0 = 0;\n"),
    ("f1.ts", "export const f1 = 1;\n"),
    ("f2.ts", "export const f2 = 2;\n"),
    ("f3.ts", "export const f3 = 3;\n"),
    ("f4.ts", "export const f4 = 4;\n"),
];

/// The files a scan visits: the source files and the committed `basemind.toml`.
const SCANNED: usize = FILES.len() + 1;

fn config() -> ConfigV1 {
    let mut cfg = ConfigV1::with_defaults();
    cfg.documents.embed = false;
    cfg.code_search.embed = false;
    cfg.scan.incremental_resolve_max = 5;
    cfg
}

fn git(root: &Path, args: &[&str]) {
    let output = basemind::testing::git_command()
        .current_dir(root)
        .args(args)
        .output()
        .expect("git in PATH");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// `body` under a first line naming this file's test, so the content-addressed blob namespace of the
/// process never serves a blob another test wrote.
fn stamped(body: &str) -> String {
    format!("// checkout-resolve\n{body}")
}

/// A committed checkout whose files are an hour old, so its staging index holds no racily clean
/// entry.
fn checkout() -> tempfile::TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("basemind.toml"), "[scan]\n").unwrap();
    for (rel, body) in FILES {
        let path = root.join(rel);
        fs::write(&path, stamped(body)).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e.x",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );
    dir
}

fn scan_working(root: &Path, store: &mut Store) -> ScanReport {
    scan(
        root,
        store,
        &config(),
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap()
}

/// Give every indexed file a stamp the files on disk do not have, as a clone of the indexed
/// revision does.
fn restamp_as_if_cloned(store: &mut Store) {
    for (rel, _) in FILES {
        let entry: FileEntry = store.lookup(rel).expect("indexed").clone();
        store.upsert(
            rel,
            FileEntry {
                mtime: entry.mtime + 7_000_000_000,
                ..entry
            },
        );
    }
}

fn rows(store: &Store) -> Vec<(&'static str, Vec<u8>, Vec<u8>)> {
    store.index_db.as_ref().unwrap().resolution_rows().unwrap()
}

/// The indexed checkout, restamped as a clone would be, or `None` when the grammar is missing.
fn indexed_clone(root: &Path) -> Option<Store> {
    let mut store = Store::open(root, VIEW_WORKING).unwrap();
    scan_working(root, &mut store);
    if store.lookup("impl.ts").is_none() {
        basemind::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            "the grammar for impl.ts is unavailable",
        );
        return None;
    }
    restamp_as_if_cloned(&mut store);
    Some(store)
}

#[test]
fn a_fresh_checkout_of_the_indexed_revision_reads_no_file_and_runs_no_resolve_pass() {
    let dir = checkout();
    let root = dir.path().canonicalize().unwrap();
    let Some(mut store) = indexed_clone(&root) else {
        return;
    };
    let before = rows(&store);

    let report = scan_working(&root, &mut store);

    assert_eq!(report.stats.updated, 0, "no file is read again");
    assert_eq!(report.stats.skipped_unchanged, SCANNED);
    assert_eq!(report.resolve_mode, Some(ResolveMode::Skipped));
    assert_eq!(rows(&store), before);
}

#[test]
fn a_checkout_changing_two_files_reads_those_and_matches_a_scan_from_scratch() {
    let dir = checkout();
    let root = dir.path().canonicalize().unwrap();
    let Some(mut store) = indexed_clone(&root) else {
        return;
    };
    let before = rows(&store);
    fs::write(root.join("impl.ts"), stamped(HELPER_MOVED)).unwrap();
    fs::write(root.join("f0.ts"), stamped(FILLER_EDITED)).unwrap();

    let report = scan_working(&root, &mut store);

    assert_eq!(report.stats.updated, 2, "exactly the changed files are read");
    assert_eq!(report.stats.skipped_unchanged, SCANNED - 2);
    assert_eq!(report.resolve_mode, Some(ResolveMode::Incremental));
    let after = rows(&store);
    assert_ne!(before, after, "the edit moves the resolution rows");

    let fresh_dir = tempfile::tempdir().unwrap();
    for (rel, body) in FILES {
        let body = match rel {
            "impl.ts" => HELPER_MOVED,
            "f0.ts" => FILLER_EDITED,
            _ => body,
        };
        fs::write(fresh_dir.path().join(rel), stamped(body)).unwrap();
    }
    let mut fresh = Store::open(fresh_dir.path(), VIEW_WORKING).unwrap();
    scan_working(fresh_dir.path(), &mut fresh);
    assert!(
        after == rows(&fresh),
        "the scoped pass's rows diverged from a scan from scratch of the same tree"
    );
}
