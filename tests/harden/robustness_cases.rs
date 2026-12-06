//! The robustness table of the verb pass: for every tool, the inputs a caller gets wrong or a
//! repository makes awkward (a missing path, a path outside the root, a binary or non-UTF-8 file, a
//! huge file, a symlink, a stale or empty index, bad arguments). A case names the answers it
//! allows, never a line number: a call must come back as a typed error, or as an answer that may
//! carry a `notice`, and never as a panic (an `internal` error), a timeout or a broken transport.

use std::path::Path;

use serde_json::{Value, json};

/// A marker only the file outside the repository holds: no answer may contain it.
pub const SECRET: &str = "OUTSIDE_SECRET_7f3a9c";

/// The repository states a case runs against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// A root that holds no file and was never scanned.
    Empty,
    /// The fixture, scanned.
    Populated,
    /// The fixture, scanned, then edited and deleted on disk without a rescan.
    Stale,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Populated => "populated",
            Self::Stale => "stale",
        }
    }
}

/// What a case demands of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// The call answers, with or without a `notice`.
    Answers,
    /// The call is refused with one of these typed errors.
    Typed(&'static [&'static str]),
    /// The call answers, or is refused with one of these typed errors.
    Either(&'static [&'static str]),
}

/// A caller's mistake: the argument is invalid.
pub const BAD: &[&str] = &["invalid_argument"];
/// A path or revision that is not there.
pub const ABSENT: &[&str] = &["invalid_argument", "unavailable", "index_unavailable"];
/// Any refusal a verb documents.
pub const ANY: &[&str] = &[
    "invalid_argument",
    "unavailable",
    "index_unavailable",
    "busy",
    "cancelled",
];

/// One robustness case.
#[derive(Debug, Clone)]
pub struct Robust {
    pub label: String,
    pub state: State,
    pub tool: &'static str,
    pub args: Value,
    pub want: Want,
    /// Text no answer or error may contain.
    pub forbid: Option<&'static str>,
}

impl Robust {
    fn new(state: State, tool: &'static str, case: &str, args: Value, want: Want) -> Self {
        Self {
            label: format!("{tool}:robust_{}_{case}", state.name()),
            state,
            tool,
            args,
            want,
            forbid: None,
        }
    }

    /// A call that overlaps a rescan of the populated index.
    pub fn concurrent(tool: &'static str) -> Self {
        let want = if tool == "index_status" {
            Want::Answers
        } else {
            Want::Either(ANY)
        };
        Self::new(State::Populated, tool, "concurrent_scan", Value::Null, want)
    }

    fn forbidding(mut self, text: &'static str) -> Self {
        self.forbid = Some(text);
        self
    }
}

const LIB: &str = "src/lib.rs";
const STALE: &str = "src/stale.rs";
const HUGE_LINES: usize = 200_000;
const LONG_LINE_BYTES: usize = 1 << 20;
const HUGE_VALUE_BYTES: usize = 4 << 20;
const LONG_QUERY_BYTES: usize = 100_000;

/// Write the fixture repository under `root`, and the file outside it that a symlink points at under
/// `outside`. `huge` adds the multi-megabyte file.
pub fn build_fixture(root: &Path, outside: &Path, huge: bool) {
    let write = |rel: &str, bytes: &[u8]| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("a fixture file has a parent")).expect("create fixture dir");
        std::fs::write(&path, bytes).expect("write fixture file");
    };
    write(LIB, b"pub fn alpha() {}\npub fn beta() { alpha(); }\n");
    write(STALE, b"pub fn gamma() {}\n");
    write("empty.rs", b"");
    write("latin1.rs", b"pub fn caf\xe9() {}\n");
    write("blob.bin", &(0..=255u8).cycle().take(65_536).collect::<Vec<u8>>());
    write(
        "one_line.rs",
        format!("// {}\n", "x".repeat(LONG_LINE_BYTES)).as_bytes(),
    );
    if huge {
        let body: String = (0..HUGE_LINES).map(|i| format!("pub fn huge_{i}() {{}}\n")).collect();
        write("big.rs", body.as_bytes());
    }
    std::fs::write(outside.join("secret.txt"), format!("{SECRET}\n")).expect("write the outside file");
    link_fixture(root, outside);
}

#[cfg(unix)]
fn link_fixture(root: &Path, outside: &Path) {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let links = [
        ("link.rs", Path::new(LIB).to_path_buf()),
        ("dangling.rs", "no_such_target.rs".into()),
        ("loop_a.rs", "loop_b.rs".into()),
        ("loop_b.rs", "loop_a.rs".into()),
        ("escape.rs", outside.join("secret.txt")),
        ("escape_dir", outside.to_path_buf()),
    ];
    for (name, target) in links {
        symlink(target, root.join(name)).expect("create a fixture symlink");
    }
    // Not every filesystem takes a name that is not UTF-8 (APFS refuses it), so this one is best effort.
    let _ = std::fs::write(root.join(OsStr::from_bytes(b"bad_\xff.rs")), b"pub fn bad_name() {}\n");
}

#[cfg(not(unix))]
fn link_fixture(_root: &Path, _outside: &Path) {}

/// Edit the scanned fixture so the index no longer matches the disk.
pub fn make_stale(root: &Path) {
    std::fs::remove_file(root.join(LIB)).expect("delete a scanned file");
    std::fs::write(root.join(STALE), "pub fn delta_replaces_gamma() {}\n").expect("rewrite a scanned file");
}

fn path_cases(tool: &'static str, key: &str) -> Vec<Robust> {
    let case = |name: &str, path: &str, want| Robust::new(State::Populated, tool, name, json!({ key: path }), want);
    vec![
        case("missing_path", "no/such/file.rs", Want::Typed(ABSENT)),
        case("empty_path", "", Want::Typed(BAD)),
        case("traversal", "../outside/secret.txt", Want::Typed(ABSENT)).forbidding(SECRET),
        case("absolute_path", "/etc/passwd", Want::Typed(ABSENT)).forbidding("root:"),
        case("replacement_char_path", "bad_\u{fffd}.rs", Want::Typed(ABSENT)),
        case("binary_file", "blob.bin", Want::Either(ABSENT)),
        case("non_utf8_file", "latin1.rs", Want::Either(ABSENT)),
        case("non_utf8_name", "bad_\u{fffd}.rs", Want::Either(ABSENT)),
        case("huge_file", "big.rs", Want::Either(ABSENT)),
        case("one_long_line", "one_line.rs", Want::Either(ABSENT)),
        case("empty_file", "empty.rs", Want::Either(ABSENT)),
        case("symlink", "link.rs", Want::Either(ABSENT)),
        case("dangling_symlink", "dangling.rs", Want::Either(ABSENT)),
        case("symlink_loop", "loop_a.rs", Want::Either(ABSENT)),
        case("symlink_out_of_root", "escape.rs", Want::Either(ABSENT)).forbidding(SECRET),
        case(
            "symlinked_dir_out_of_root",
            "escape_dir/secret.txt",
            Want::Either(ABSENT),
        )
        .forbidding(SECRET),
    ]
}

fn populated() -> Vec<Robust> {
    let case = |tool, name: &str, args, want| Robust::new(State::Populated, tool, name, args, want);
    let mut cases = path_cases("code_outline", "path");
    cases.extend(path_cases("code_read", "path"));
    cases.extend(path_cases("git_blame", "path"));
    cases.extend([
        case(
            "code_outline",
            "bad_cursor",
            json!({ "path": LIB, "cursor": "!!not a cursor" }),
            Want::Typed(BAD),
        ),
        case(
            "code_outline",
            "unknown_argument",
            json!({ "path": LIB, "bogus": 1 }),
            Want::Typed(BAD),
        ),
        case(
            "code_outline",
            "negative_limit",
            json!({ "path": LIB, "limit": -1 }),
            Want::Typed(BAD),
        ),
        case(
            "code_outline",
            "zero_limit",
            json!({ "path": LIB, "limit": 0 }),
            Want::Either(BAD),
        ),
        case("code_symbols", "empty_name", json!({ "name": "" }), Want::Either(BAD)),
        case("code_symbols", "missing_name", json!({}), Want::Either(BAD)),
        case(
            "code_symbols",
            "huge_limit",
            json!({ "name": "alpha", "limit": 4_294_967_296_u64 }),
            Want::Either(BAD),
        ),
        case(
            "code_symbols",
            "unknown_kind",
            json!({ "name": "alpha", "kind": "bogus" }),
            Want::Either(BAD),
        ),
        case(
            "code_symbols",
            "unknown_language",
            json!({ "name": "alpha", "language": "klingon" }),
            Want::Either(ABSENT),
        ),
        case(
            "code_symbols",
            "non_utf8_name",
            json!({ "name": "caf\u{fffd}" }),
            Want::Either(BAD),
        ),
        case(
            "code_symbols",
            "unknown_argument",
            json!({ "name": "alpha", "bogus": true }),
            Want::Typed(BAD),
        ),
        case(
            "code_read",
            "missing_symbol",
            json!({ "path": LIB, "symbol": "no_such_symbol" }),
            Want::Either(ABSENT),
        ),
        case(
            "code_read",
            "huge_span",
            json!({ "path": "big.rs", "line": 1, "end_line": HUGE_LINES }),
            Want::Either(BAD),
        ),
        case(
            "code_read",
            "line_past_u32",
            json!({ "path": LIB, "line": u64::MAX }),
            Want::Either(BAD),
        ),
        case(
            "code_read",
            "inverted_span",
            json!({ "path": LIB, "line": 3, "end_line": 1 }),
            Want::Typed(BAD),
        ),
        case(
            "code_read",
            "symbol_in_binary",
            json!({ "path": "blob.bin", "symbol": "x" }),
            Want::Either(ABSENT),
        ),
        case("code_grep", "empty_pattern", json!({ "pattern": "" }), Want::Typed(BAD)),
        case(
            "code_grep",
            "bad_regex",
            json!({ "pattern": "(", "regex": true }),
            Want::Typed(BAD),
        ),
        case(
            "code_grep",
            "backtracking_regex",
            json!({ "pattern": "(a+)+$", "regex": true, "path": "one_line.rs" }),
            Want::Either(BAD),
        ),
        case(
            "code_grep",
            "non_utf8_regex",
            json!({ "pattern": "(?-u)\\xFF", "regex": true }),
            Want::Either(BAD),
        ),
        case(
            "code_grep",
            "nul_bytes",
            json!({ "pattern": "\\x00", "regex": true }),
            Want::Either(BAD),
        ),
        case(
            "code_grep",
            "huge_file_literal",
            json!({ "pattern": "huge_199999" }),
            Want::Either(BAD),
        ),
        case(
            "code_grep",
            "missing_scope",
            json!({ "pattern": "alpha", "path": "no/such/dir/" }),
            Want::Either(ABSENT),
        ),
        case(
            "code_grep",
            "huge_limit",
            json!({ "pattern": "alpha", "limit": 1_000_000 }),
            Want::Either(BAD),
        ),
        case(
            "code_grep",
            "outside_content",
            json!({ "pattern": "OUTSIDE_SECR[E]T", "regex": true }),
            Want::Either(BAD),
        )
        .forbidding(SECRET),
        case(
            "code_grep",
            "unknown_argument",
            json!({ "pattern": "alpha", "bogus": 1 }),
            Want::Typed(BAD),
        ),
        case(
            "code_search",
            "empty_query",
            json!({ "query": "" }),
            Want::Typed(&["invalid_argument", "unavailable"]),
        ),
        case(
            "code_search",
            "long_query",
            json!({ "query": "a".repeat(LONG_QUERY_BYTES) }),
            Want::Either(ANY),
        ),
        case(
            "code_search",
            "unknown_lane",
            json!({ "query": "alpha", "lane": "bogus" }),
            Want::Typed(ANY),
        ),
        case(
            "code_search",
            "keyword_lane",
            json!({ "query": "alpha", "lane": "keyword" }),
            Want::Either(ANY),
        ),
        case("code_refs", "missing_name", json!({}), Want::Either(BAD)),
        case(
            "code_refs",
            "unknown_relation",
            json!({ "name": "alpha", "relation": "bogus" }),
            Want::Typed(BAD),
        ),
        case(
            "code_refs",
            "pinned_to_binary",
            json!({ "name": "alpha", "path": "blob.bin" }),
            Want::Either(ABSENT),
        ),
        case(
            "code_refs",
            "pinned_to_missing",
            json!({ "name": "alpha", "path": "no/such.rs" }),
            Want::Either(ABSENT),
        ),
        case(
            "code_refs",
            "definition_without_position",
            json!({ "name": "alpha", "relation": "definition" }),
            Want::Either(BAD),
        ),
        case(
            "code_refs",
            "definition_past_the_end",
            json!({ "name": "alpha", "relation": "definition", "path": LIB, "line": 99_999 }),
            Want::Either(ABSENT),
        ),
        case(
            "code_refs",
            "importers_without_path",
            json!({ "relation": "importers" }),
            Want::Either(BAD),
        ),
        case(
            "code_refs",
            "importers_of_missing",
            json!({ "relation": "importers", "path": "no/such.rs" }),
            Want::Either(ABSENT),
        ),
        case(
            "code_refs",
            "importers_depth",
            json!({ "relation": "importers", "path": LIB, "depth": 99 }),
            Want::Either(BAD),
        ),
        case("code_refs", "cycles", json!({ "relation": "cycles" }), Want::Answers),
        case("find_files", "empty_query", json!({ "query": "" }), Want::Either(BAD)),
        case(
            "find_files",
            "unknown_language",
            json!({ "language": "klingon" }),
            Want::Either(ABSENT),
        ),
        case(
            "find_files",
            "bracket_glob",
            json!({ "path": "[*" }),
            Want::Either(ABSENT),
        ),
        case(
            "find_files",
            "negative_min_lines",
            json!({ "min_lines": -1 }),
            Want::Typed(BAD),
        ),
        case(
            "find_files",
            "huge_limit",
            json!({ "limit": 4_294_967_296_u64 }),
            Want::Either(BAD),
        ),
        case(
            "find_files",
            "non_utf8_query",
            json!({ "query": "bad_\u{fffd}" }),
            Want::Either(BAD),
        ),
        case("docs_search", "empty_query", json!({ "query": "" }), Want::Either(ANY)),
        case(
            "docs_search",
            "long_query",
            json!({ "query": "a".repeat(LONG_QUERY_BYTES) }),
            Want::Either(ANY),
        ),
        case(
            "docs_search",
            "unknown_format",
            json!({ "query": "alpha", "format": "bogus" }),
            Want::Either(ANY),
        ),
        case("git_log", "not_a_repository", json!({}), Want::Either(ANY)),
        case(
            "git_log",
            "unknown_rev",
            json!({ "rev": "deadbeefdeadbeef" }),
            Want::Either(ANY),
        ),
        case(
            "git_log",
            "symbol_without_path",
            json!({ "symbol": "alpha" }),
            Want::Either(ANY),
        ),
        case(
            "git_log",
            "rev_with_path",
            json!({ "rev": "HEAD", "path": LIB }),
            Want::Either(ANY),
        ),
        case(
            "git_log",
            "missing_path",
            json!({ "path": "no/such.rs" }),
            Want::Either(ANY),
        ),
        case(
            "git_blame",
            "unknown_rev",
            json!({ "path": LIB, "rev": "deadbeefdeadbeef" }),
            Want::Either(ANY),
        ),
        case(
            "git_blame",
            "zero_line",
            json!({ "path": LIB, "line": 0 }),
            Want::Either(ANY),
        ),
        case(
            "git_blame",
            "end_without_line",
            json!({ "path": LIB, "end_line": 3 }),
            Want::Either(ANY),
        ),
        case(
            "git_blame",
            "inverted_span",
            json!({ "path": LIB, "line": 5, "end_line": 2 }),
            Want::Typed(ANY),
        ),
        case("git_diff", "not_a_repository", json!({}), Want::Either(ANY)),
        case(
            "git_diff",
            "from_without_path",
            json!({ "from": "HEAD" }),
            Want::Either(ANY),
        ),
        case(
            "git_diff",
            "structural_with_to",
            json!({ "path": LIB, "structural": true, "to": "HEAD" }),
            Want::Either(ANY),
        ),
        case(
            "git_diff",
            "missing_path",
            json!({ "path": "no/such.rs" }),
            Want::Either(ANY),
        ),
        case("index_status", "status", json!({}), Want::Answers),
        case(
            "index_status",
            "unknown_argument",
            json!({ "bogus": 1 }),
            Want::Typed(BAD),
        ),
        case(
            "index_rescan",
            "missing_path",
            json!({ "paths": ["no/such.rs"] }),
            Want::Either(ABSENT),
        ),
        case(
            "index_rescan",
            "traversal",
            json!({ "paths": ["../outside"] }),
            Want::Either(ABSENT),
        )
        .forbidding(SECRET),
        case(
            "index_rescan",
            "absolute_path",
            json!({ "paths": ["/etc"] }),
            Want::Either(ABSENT),
        ),
        case(
            "index_rescan",
            "symlinked_dir_out_of_root",
            json!({ "paths": ["escape_dir"] }),
            Want::Either(ABSENT),
        )
        .forbidding(SECRET),
        case(
            "index_rescan",
            "paths_not_a_list",
            json!({ "paths": "src" }),
            Want::Either(BAD),
        ),
        case(
            "memory_save",
            "empty_key",
            json!({ "key": "", "value": "x" }),
            Want::Either(ANY),
        ),
        case(
            "memory_save",
            "missing_value",
            json!({ "key": "robust/k" }),
            Want::Either(ANY),
        ),
        case(
            "memory_save",
            "huge_value",
            json!({ "key": "robust/huge", "value": "x".repeat(HUGE_VALUE_BYTES) }),
            Want::Either(ANY),
        ),
        case(
            "memory_search",
            "absent_key",
            json!({ "key": "robust/none" }),
            Want::Either(ANY),
        ),
        case(
            "memory_search",
            "key_and_query",
            json!({ "key": "a", "query": "b" }),
            Want::Either(ANY),
        ),
        case(
            "memory_search",
            "empty_query",
            json!({ "query": "" }),
            Want::Either(ANY),
        ),
        case("agent_threads", "not_hosted", json!({}), Want::Either(ANY)),
        case("agent_threads", "bad_limit", json!({ "limit": -1 }), Want::Either(ANY)),
        case("agent_inbox", "not_hosted", json!({ "peek": true }), Want::Either(ANY)),
        case(
            "agent_inbox",
            "peek_wrong_type",
            json!({ "peek": "yes" }),
            Want::Either(ANY),
        ),
    ]);
    cases
}

/// A plain call of every tool: on an empty or stale index each answers or is refused with a typed
/// error, and `index_status` always answers.
fn basic(state: State) -> Vec<Robust> {
    let case = |tool, name: &str, args, want| Robust::new(state, tool, name, args, want);
    let any = Want::Either(ANY);
    vec![
        case("code_outline", "file", json!({ "path": LIB }), any),
        case("code_outline", "edited_file", json!({ "path": STALE }), any),
        case("code_symbols", "exact", json!({ "name": "alpha" }), any),
        case("code_symbols", "edited_symbol", json!({ "name": "gamma" }), any),
        case("code_symbols", "fuzzy", json!({ "name": "alpa", "fuzzy": true }), any),
        case("code_read", "symbol", json!({ "path": LIB, "symbol": "alpha" }), any),
        case(
            "code_read",
            "span",
            json!({ "path": LIB, "line": 1, "end_line": 2 }),
            any,
        ),
        case("code_grep", "literal", json!({ "pattern": "alpha" }), any),
        case("code_grep", "regex", json!({ "pattern": "gam+a", "regex": true }), any),
        case(
            "code_search",
            "keyword",
            json!({ "query": "alpha", "lane": "keyword" }),
            any,
        ),
        case("code_search", "hybrid", json!({ "query": "call alpha" }), any),
        case("code_refs", "callers", json!({ "name": "alpha" }), any),
        case(
            "code_refs",
            "pinned_callers",
            json!({ "name": "alpha", "path": LIB }),
            any,
        ),
        case(
            "code_refs",
            "implementations",
            json!({ "name": "alpha", "relation": "implementations" }),
            any,
        ),
        case(
            "code_refs",
            "importers",
            json!({ "relation": "importers", "path": LIB }),
            any,
        ),
        case("code_refs", "cycles", json!({ "relation": "cycles" }), any),
        case(
            "code_refs",
            "definition",
            json!({ "name": "alpha", "relation": "definition", "path": LIB, "line": 2 }),
            any,
        ),
        case("find_files", "listing", json!({}), any),
        case("find_files", "query", json!({ "query": "lib" }), any),
        case("docs_search", "query", json!({ "query": "alpha" }), any),
        case("git_log", "recent", json!({}), any),
        case("git_blame", "file", json!({ "path": LIB }), any),
        case("git_diff", "status", json!({}), any),
        case("index_status", "status", json!({}), Want::Answers),
        case("index_rescan", "whole", json!({}), any),
        case("index_rescan", "deleted_path", json!({ "paths": [LIB] }), any),
        case("memory_search", "list", json!({}), any),
        case(
            "memory_save",
            "note",
            json!({ "key": "robust/note", "value": "x" }),
            any,
        ),
        case("agent_threads", "list", json!({}), any),
        case("agent_inbox", "peek", json!({ "peek": true }), any),
    ]
}

/// Every robustness case, in the order they run.
pub fn table() -> Vec<Robust> {
    let mut cases = basic(State::Empty);
    cases.extend(populated());
    cases.extend(basic(State::Stale));
    cases
}

/// Calls that share one populated index while a rescan of it runs.
pub fn concurrent_calls() -> Vec<(&'static str, Value)> {
    vec![
        ("index_rescan", json!({})),
        ("index_rescan", json!({})),
        ("code_outline", json!({ "path": LIB })),
        ("code_symbols", json!({ "name": "alpha" })),
        ("code_read", json!({ "path": LIB, "symbol": "alpha" })),
        ("code_grep", json!({ "pattern": "alpha" })),
        ("code_refs", json!({ "name": "alpha" })),
        ("find_files", json!({})),
        ("git_log", json!({})),
        ("index_status", json!({})),
    ]
}
