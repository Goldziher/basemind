//! The guard of the persisted formats: a change to the extractor queries or the pinned language pack
//! must come with a bump of [`EXTRACT_EPOCH`] or of a format constant, recorded in
//! `format_guard.manifest`.

use std::path::Path;

use super::{BLOB_FORMAT, GIT_CACHE_FORMAT, GIT_HISTORY_FORMAT, INDEX_FORMAT};
use crate::extract::EXTRACT_EPOCH;

const MANIFEST: &str = include_str!("format_guard.manifest");

/// One row of the manifest: the inputs and the constants that were current together.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    queries_digest: String,
    pack_version: String,
    constants: [u32; 5],
}

impl Row {
    fn inputs(&self) -> (&str, &str) {
        (&self.queries_digest, &self.pack_version)
    }

    fn render(&self) -> String {
        let [epoch, blob, index, git_cache, git_history] = self.constants;
        format!(
            "{} {} {epoch} {blob} {index} {git_cache} {git_history}",
            self.queries_digest, self.pack_version
        )
    }
}

fn parse_row(line: &str) -> Row {
    let fields: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(fields.len(), 7, "a manifest row has 7 fields: {line:?}");
    let number = |field: &str| {
        field
            .parse::<u32>()
            .unwrap_or_else(|_| panic!("{field:?} is not a number"))
    };
    Row {
        queries_digest: fields[0].to_string(),
        pack_version: fields[1].to_string(),
        constants: [fields[2], fields[3], fields[4], fields[5], fields[6]].map(number),
    }
}

fn manifest_rows(manifest: &str) -> Vec<Row> {
    manifest
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(parse_row)
        .collect()
}

/// FNV-1a over each `.scm` file's name and bytes, in name order.
fn queries_digest(dir: &Path) -> String {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .expect("the queries directory")
        .map(|entry| entry.expect("a directory entry").file_name())
        .filter(|name| name.to_string_lossy().ends_with(".scm"))
        .collect();
    names.sort();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for name in names {
        feed(name.as_encoded_bytes());
        feed(&[0]);
        feed(&std::fs::read(dir.join(&name)).expect("a query file"));
        feed(&[0]);
    }
    format!("{hash:016x}")
}

fn pack_version() -> String {
    let pins: serde_json::Value = serde_json::from_str(include_str!("grammar_pins.json")).expect("the pins parse");
    pins["pack_version"].as_str().expect("a pack version").to_string()
}

fn current() -> Row {
    Row {
        queries_digest: queries_digest(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/queries")),
        pack_version: pack_version(),
        constants: [
            u32::from(EXTRACT_EPOCH),
            u32::from(BLOB_FORMAT),
            INDEX_FORMAT,
            u32::from(GIT_CACHE_FORMAT),
            GIT_HISTORY_FORMAT,
        ],
    }
}

/// The first reason the rows do not satisfy the rule, if any: every row whose inputs differ from the
/// row before must differ in a constant, and no constant goes down.
fn violation(rows: &[Row]) -> Option<String> {
    rows.windows(2).find_map(|pair| {
        let (before, after) = (&pair[0], &pair[1]);
        if after.constants.iter().zip(&before.constants).any(|(a, b)| a < b) {
            return Some(format!("a constant went down between `{}` and `{}`", before.render(), after.render()));
        }
        (before.inputs() != after.inputs() && before.constants == after.constants).then(|| {
            format!(
                "the queries or the language pack changed between `{}` and `{}` with no bump of EXTRACT_EPOCH or a format constant",
                before.render(),
                after.render()
            )
        })
    })
}

#[test]
fn the_manifest_is_consistent_with_the_tree() {
    let rows = manifest_rows(MANIFEST);
    assert!(!rows.is_empty(), "the manifest has no rows");
    if let Some(reason) = violation(&rows) {
        panic!("format_guard.manifest: {reason}");
    }
    let now = current();
    let last = rows.last().expect("a row");
    assert_eq!(
        last.render(),
        now.render(),
        "the extractor queries, the pinned language pack or a format constant differ from the last row of \
         format_guard.manifest. If the queries or the pack changed, bump EXTRACT_EPOCH (or a format constant, \
         if what is written changed), then append this row:\n{}",
        now.render()
    );
}

fn row(digest: &str, pack: &str, constants: [u32; 5]) -> Row {
    Row {
        queries_digest: digest.to_string(),
        pack_version: pack.to_string(),
        constants,
    }
}

#[test]
fn changed_queries_without_a_bump_are_a_violation() {
    let rows = [row("a", "1.0.0", [1, 2, 3, 4, 5]), row("b", "1.0.0", [1, 2, 3, 4, 5])];
    assert!(violation(&rows).is_some_and(|reason| reason.contains("no bump")));
}

#[test]
fn a_changed_pack_without_a_bump_is_a_violation() {
    let rows = [row("a", "1.0.0", [1, 2, 3, 4, 5]), row("a", "1.1.0", [1, 2, 3, 4, 5])];
    assert!(violation(&rows).is_some());
}

#[test]
fn changed_queries_with_a_bump_are_accepted() {
    for bumped in [
        [2, 2, 3, 4, 5],
        [1, 3, 3, 4, 5],
        [1, 2, 4, 4, 5],
        [1, 2, 3, 5, 5],
        [1, 2, 3, 4, 6],
    ] {
        let rows = [row("a", "1.0.0", [1, 2, 3, 4, 5]), row("b", "1.0.0", bumped)];
        assert_eq!(violation(&rows), None, "{bumped:?}");
    }
}

#[test]
fn a_bump_without_changed_inputs_is_accepted() {
    let rows = [row("a", "1.0.0", [1, 2, 3, 4, 5]), row("a", "1.0.0", [1, 3, 3, 4, 5])];
    assert_eq!(violation(&rows), None);
}

#[test]
fn a_constant_that_goes_down_is_a_violation() {
    let rows = [row("a", "1.0.0", [2, 2, 3, 4, 5]), row("b", "1.0.0", [1, 9, 9, 9, 9])];
    assert!(violation(&rows).is_some_and(|reason| reason.contains("went down")));
}

#[test]
fn the_digest_follows_every_query_byte() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.scm"), "(x)").expect("write");
    std::fs::write(dir.path().join("note.txt"), "ignored").expect("write");
    let before = queries_digest(dir.path());
    std::fs::write(dir.path().join("note.txt"), "still ignored").expect("write");
    assert_eq!(queries_digest(dir.path()), before);
    std::fs::write(dir.path().join("a.scm"), "(y)").expect("write");
    assert_ne!(queries_digest(dir.path()), before);
}
