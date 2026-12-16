//! `code_refs` and the other tools that pin one definition: what they match, what they refuse and
//! what they say about resolution.

use std::fmt::Write as _;

use serde_json::json;

use super::{call, call_err, started, started_with};

const TWINS_RS: &str = "\
pub struct Left;
pub struct Right;

impl Left {
    pub fn new() -> Self {
        Left
    }
}

impl Right {
    pub fn new() -> Self {
        Right
    }
}

pub fn build() {
    let _ = Left::new();
}
";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_refs_with_a_path_refuses_a_missing_file_or_symbol() {
    let (_dir, client) = started().await;

    let no_file = call_err(
        &client,
        "code_refs",
        json!({ "name": "file_outline", "path": "src/missing.rs" }),
    )
    .await;
    assert!(no_file.contains("no file `src/missing.rs`"), "{no_file}");

    let no_symbol = call_err(
        &client,
        "code_refs",
        json!({ "name": "nope", "path": "src/outline.rs" }),
    )
    .await;
    assert!(
        no_symbol.contains("no symbol `nope` in `src/outline.rs`"),
        "{no_symbol}"
    );
}

/// Two `new` in one file. Without `line` the pinned forms list the candidates instead of silently
/// taking the first; with `line` they take the one whose definition holds that line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_picks_one_of_several_same_named_definitions() {
    let (_dir, client) = started_with(&[("src/twins.rs", TWINS_RS)]).await;

    for (tool, arguments) in [
        ("code_refs", json!({ "name": "new", "path": "src/twins.rs" })),
        ("code_read", json!({ "path": "src/twins.rs", "symbol": "new" })),
        ("git_blame", json!({ "path": "src/twins.rs", "symbol": "new" })),
        ("git_log", json!({ "path": "src/twins.rs", "symbol": "new" })),
    ] {
        let ambiguous = call_err(&client, tool, arguments).await;
        assert!(
            ambiguous.contains("lines 5-7") && ambiguous.contains("lines 11-13"),
            "{tool} lists each candidate with its line range: {ambiguous}"
        );
        assert!(ambiguous.contains("`line`"), "{tool}: {ambiguous}");
    }

    let refs = call(
        &client,
        "code_refs",
        json!({ "name": "new", "path": "src/twins.rs", "line": 12 }),
    )
    .await;
    assert_eq!(refs["definition"]["line"], 11, "{refs}");

    let read = call(
        &client,
        "code_read",
        json!({ "path": "src/twins.rs", "symbol": "new", "line": 11 }),
    )
    .await;
    assert_eq!((read["line"].as_u64(), read["end_line"].as_u64()), (Some(11), Some(13)));
    assert!(read["body"].as_str().unwrap_or_default().contains("Right"), "{read}");

    let blame = call(
        &client,
        "git_blame",
        json!({ "path": "src/twins.rs", "symbol": "new", "line": 6 }),
    )
    .await;
    assert_eq!(
        (blame["line"].as_u64(), blame["end_line"].as_u64()),
        (Some(5), Some(7)),
        "{blame}"
    );

    let log = call(
        &client,
        "git_log",
        json!({ "path": "src/twins.rs", "symbol": "new", "line": 13 }),
    )
    .await;
    assert_eq!(super::history_change(&log["history"][0]).0, "introduced", "{log}");

    let outside = call_err(
        &client,
        "code_refs",
        json!({ "name": "new", "path": "src/twins.rs", "line": 17 }),
    )
    .await;
    assert!(outside.contains("lines 5-7"), "{outside}");
}

const IMPORTS_A_PY: &str = "import os\n\nprint(os.getcwd())\n";
const IMPORTS_B_PY: &str = "import posixpath\n\nprint(posixpath.sep)\n";
const IMPORTS_C_PY: &str = "import os.path\n\nprint(os.path.sep)\n";

/// `os` is not `posixpath`: an importer is a file whose import names the module on a segment
/// boundary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_refs_importers_match_whole_module_segments() {
    let (_dir, client) = started_with(&[
        ("imports_a.py", IMPORTS_A_PY),
        ("imports_b.py", IMPORTS_B_PY),
        ("imports_c.py", IMPORTS_C_PY),
    ])
    .await;

    let os = call(&client, "code_refs", json!({ "name": "os", "relation": "importers" })).await;
    assert_eq!(os["paths"], json!(["imports_a.py", "imports_c.py"]), "{os}");

    let nested = call(
        &client,
        "code_refs",
        json!({ "name": "os.path", "relation": "importers" }),
    )
    .await;
    assert_eq!(nested["paths"], json!(["imports_c.py"]), "{nested}");

    let posix = call(
        &client,
        "code_refs",
        json!({ "name": "posixpath", "relation": "importers" }),
    )
    .await;
    assert_eq!(posix["paths"], json!(["imports_b.py"]), "{posix}");
}

/// Two exact call sites and more substring-only ones than the old filter-after-scan loop could walk.
/// That loop resolved every one of them, stopped at its round limit and reported the exact total as
/// partial with a cursor leading into empty pages.
fn crowded_rs() -> String {
    let mut source = String::from("pub fn crowd() {\n");
    for _ in 0..17_000 {
        source.push_str("    zapx();\n");
    }
    source.push_str("}\n\npub fn exact() {\n    helper::zap();\n    helper::zap();\n}\n");
    let _ = writeln!(source, "pub fn zapx() {{}}");
    source
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exact_code_refs_are_not_starved_by_substring_only_callees() {
    let crowded = crowded_rs();
    let (_dir, client) = started_with(&[("src/crowded.rs", crowded.as_str())]).await;

    let exact = call(&client, "code_refs", json!({ "name": "zap", "max_tokens": 100000 })).await;
    assert_eq!(exact["total"], 2, "{exact}");
    let hits = super::rows(&exact["hits"]);
    assert_eq!(hits.len(), 2, "{exact}");
    assert!(
        hits[0].get("callee").is_none(),
        "the callee is the name asked for: {exact}"
    );
    assert!(hits[0]["line"].as_u64().is_some_and(|line| line > 17_000), "{exact}");
    assert!(
        exact.get("truncated").is_none() && exact.get("total_is_partial").is_none(),
        "{exact}"
    );
    assert!(exact.get("next_cursor").is_none(), "{exact}");

    // A scan that stops at its cap before the end of the matches is a hard cut: `total` is then a
    // lower bound, said in the same words every other cut uses.
    let capped = call(
        &client,
        "code_refs",
        json!({ "name": "zap", "match": "substring", "limit": 5 }),
    )
    .await;
    assert_eq!(capped["truncated"], true, "{capped}");
    assert_eq!(capped["truncated_reason"], "scan_cap", "{capped}");
    assert!(capped.get("total_is_partial").is_none(), "{capped}");
    assert!(capped["next_cursor"].is_string(), "{capped}");
}

const PLAIN_PY: &str = "print(1)\n";

/// Resolution support is a property of the language. A file of a supported language that produced
/// no resolution facts is not "unsupported".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_supported_language_without_facts_is_not_reported_unsupported() {
    let (_dir, client) = started_with(&[("plain.py", PLAIN_PY)]).await;

    let definition = call(
        &client,
        "code_refs",
        json!({ "name": "print", "relation": "definition", "path": "plain.py", "line": 1 }),
    )
    .await;
    assert!(definition.get("definition").is_none(), "{definition}");
    assert_eq!(
        definition["resolution_note"], "no resolution facts for this file",
        "{definition}"
    );
}

/// "No facts for this file" is only true of an index whose resolve pass finished. While the pass has
/// not run (or died part-way) every file lacks facts, and the answer has to say that instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_index_whose_resolve_pass_did_not_finish_says_so() {
    let (dir, client) = started_with(&[("plain.py", PLAIN_PY)]).await;
    let definition = json!({ "name": "print", "relation": "definition", "path": "plain.py", "line": 1 });
    let callers = json!({ "name": "helper", "path": "worker.rb" });

    // The Ruby fixture's call binds where the build links its resolver, so its file has facts; the
    // Python one has none in every build.
    let without_facts = if cfg!(feature = "code-intel-ruby") {
        vec![definition]
    } else {
        vec![definition, callers]
    };

    let finished = call(&client, "code_refs", without_facts[without_facts.len() - 1].clone()).await;
    assert_eq!(
        finished["resolution_note"], "no resolution facts for this file",
        "{finished}"
    );

    // The scan stamps the sidecar `resolving` before the pass and `complete` after it; this is the
    // state a scan killed in between leaves behind.
    let cache = basemind::store::workspace_cache_dir(dir.path());
    assert!(
        basemind::store::read_status_sidecar(&cache).is_some(),
        "the scan wrote a sidecar"
    );
    basemind::store::write_status_sidecar(&cache, 5, 5, &basemind::store::ScanHealth::resolving());

    for arguments in without_facts {
        let body = call(&client, "code_refs", arguments).await;
        assert_eq!(
            body["resolution_note"],
            "resolution has not finished for this index; a running scan will complete it, otherwise run \
             `index_rescan`",
            "{body}"
        );
    }

    // Rust has a resolution engine, so the same query reports its edges instead of a gap note.
    let rust = call(
        &client,
        "code_refs",
        json!({ "name": "file_outline", "path": "src/outline.rs" }),
    )
    .await;
    assert!(
        rust.get("resolution_note").is_none(),
        "a resolved language carries no gap note: {rust}"
    );
    assert!(
        rust.get("resolution_counts").is_some(),
        "the resolved edges are counted: {rust}"
    );
}

const APP_TSX: &str = "import React from 'react';\nexport const app = React;\n";
const DOM_TSX: &str = "import { render } from 'react-dom';\nexport const dom = render;\n";
const RUNTIME_TSX: &str = "import { jsx } from 'react/jsx-runtime';\nexport const runtime = jsx;\n";

/// A hyphen continues a package name: `react-dom` is another package, `react/jsx-runtime` is a
/// path inside `react`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_refs_importers_treat_a_hyphenated_package_as_another_package() {
    let (_dir, client) = started_with(&[
        ("web/app.tsx", APP_TSX),
        ("web/dom.tsx", DOM_TSX),
        ("web/runtime.tsx", RUNTIME_TSX),
    ])
    .await;

    let react = call(
        &client,
        "code_refs",
        json!({ "name": "react", "relation": "importers" }),
    )
    .await;
    assert_eq!(react["paths"], json!(["web/app.tsx", "web/runtime.tsx"]), "{react}");

    let dom = call(
        &client,
        "code_refs",
        json!({ "name": "react-dom", "relation": "importers" }),
    )
    .await;
    assert_eq!(dom["paths"], json!(["web/dom.tsx"]), "{dom}");
}

/// `elsewhere` says resolution looked at a call site and found it binds to another definition. When
/// resolution has no facts about the pinned definition it looked at nothing, and the hits stay
/// `name_only`.
#[cfg(feature = "code-intel-js")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_refs_grades_hits_name_only_when_resolution_knows_nothing_of_the_definition() {
    let (_dir, client) = started_with(&[
        (
            "util.ts",
            "export function target() { return 1; }\ntarget();\nfunction lonely() { return 2; }\n",
        ),
        ("other.ts", "function lonely() { return 3; }\nlonely();\n"),
    ])
    .await;

    let proven = call(&client, "code_refs", json!({ "name": "target", "path": "util.ts" })).await;
    assert_eq!(proven["resolved_total"], 1, "resolution covers util.ts: {proven}");
    assert_eq!(proven["resolution_default"], "same_file", "{proven}");
    assert!(
        super::rows(&proven["hits"])[0].get("resolution").is_none(),
        "a row that is the default leaves it out: {proven}"
    );

    let unknown = call(&client, "code_refs", json!({ "name": "lonely", "path": "util.ts" })).await;
    let hits = super::rows(&unknown["hits"]);
    assert_eq!(hits.len(), 1, "the name scan still reports other.ts: {unknown}");
    assert_eq!(hits[0]["path"], "other.ts", "{unknown}");
    assert!(
        unknown.get("resolution_default").is_none() && hits[0].get("resolution").is_none(),
        "nothing was proven or disproven about this site: it is `name_only`, which goes unwritten: {unknown}"
    );
    assert_eq!(
        unknown["resolution_note"], "no resolution facts for this definition",
        "{unknown}"
    );
    assert!(
        unknown.get("resolved_total").is_none(),
        "a count that was never computed must not be reported as 0: {unknown}"
    );
}

/// Two call sites of a name on one line keep their columns when a page boundary splits them, and a
/// call alone on its line writes none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_refs_pages_split_on_a_shared_line_keep_their_columns() {
    let (_dir, client) = started_with(&[(
        "src/twice.rs",
        "pub fn ping() {}\n\npub fn a() {\n    ping(); ping();\n    ping();\n}\n",
    )])
    .await;
    let mut seen = Vec::new();
    let mut args = json!({ "name": "ping", "limit": 1 });
    for _ in 0..4 {
        let page = call(&client, "code_refs", args.clone()).await;
        for row in super::rows(&page["hits"]) {
            seen.push((row["line"].clone(), row.get("column").cloned()));
        }
        match page["next_cursor"].as_str() {
            Some(cursor) => args["cursor"] = json!(cursor),
            None => break,
        }
    }
    assert_eq!(
        seen,
        [
            (json!(4), Some(json!(5))),
            (json!(4), Some(json!(13))),
            (json!(5), None)
        ],
        "{seen:?}"
    );
}

const ROUTES_RS: &str = "\
pub fn app() -> Router {
    Router::new()
        .route(\"/users/{id}\", get(show_user))
        .route(\"/users/me\", get(me))
}
";

const REQUESTS_RS: &str = "\
pub async fn call(client: &reqwest::Client) {
    reqwest::get(\"https://api.example.com/users/42\").await;
    reqwest::get(\"https://api.example.com/users/me\").await;
    client.get(\"https://api.example.com/v2/users/7\").send().await;
}
";

/// A route's callers are the HTTP calls whose method and path it matches best (ADR-0048): exact
/// before suffix, a literal segment before a parameter. They are graded `path_match` once, as the
/// page's default.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_is_called_by_the_http_requests_its_path_matches() {
    let (_dir, client) = started_with(&[("src/routes.rs", ROUTES_RS), ("src/requests.rs", REQUESTS_RS)]).await;

    let callers = call(&client, "code_refs", json!({ "name": "GET /users/:param" })).await;
    assert_eq!(
        callers,
        json!({
            "resolution_default": "path_match",
            "total": 2,
            "hits": { "src/requests.rs": [
                { "line": 2, "callee": "GET /users/42" },
                { "line": 4, "callee": "GET /v2/users/7" }
            ] }
        })
    );

    let pinned = call(
        &client,
        "code_refs",
        json!({ "name": "GET /users/me", "path": "src/routes.rs" }),
    )
    .await;
    assert_eq!(
        pinned["hits"],
        json!({ "src/requests.rs": [{ "line": 3 }] }),
        "the literal route takes `/users/me`: {pinned}"
    );

    let definition = call(
        &client,
        "code_refs",
        json!({ "name": "GET /v2/users/7", "relation": "definition", "path": "src/requests.rs", "line": 4 }),
    )
    .await;
    assert_eq!(
        definition,
        json!({
            "path": "src/requests.rs",
            "line": 4,
            "column": 12,
            "definition": {
                "path": "src/routes.rs",
                "line": 3,
                "column": 10,
                "name": "GET /users/:param",
                "symbol_id": "9d7f59b2ebb2b19e58530ce3c2f4a735",
                "qualified_name": "app::GET /users/:param"
            },
            "resolution": "path_match"
        })
    );
}

/// A handler's file and another file defining a function of the same name as the second handler.
const HANDLERS_RS: &str = "pub async fn me() {}\n";
const OTHER_RS: &str = "pub fn me() {}\n";

/// The callers of an HTTP handler are the routes naming it and the HTTP calls those routes answer
/// (ADR-0048 decision 5). A route in the handler's own file names it; one in another file names
/// only some definition of the name, so its rows are `ambiguous` when another file defines it too.
/// An HTTP request is no call of a function its path ends in: `GET /users/me` does not call `me`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handler_is_called_through_its_routes() {
    let routes = format!("{ROUTES_RS}\npub async fn show_user() {{}}\n");
    let (_dir, client) = started_with(&[
        ("src/routes.rs", &routes),
        ("src/requests.rs", REQUESTS_RS),
        ("src/handlers.rs", HANDLERS_RS),
        ("src/other.rs", OTHER_RS),
    ])
    .await;

    let show_user = call(
        &client,
        "code_refs",
        json!({ "name": "show_user", "path": "src/routes.rs" }),
    )
    .await;
    assert_eq!(
        (
            show_user["resolution_default"].clone(),
            show_user["total"].clone(),
            show_user["hits"].clone()
        ),
        (
            json!("path_match"),
            json!(3),
            json!({
                "src/requests.rs": [
                    { "line": 2, "callee": "GET /users/42" },
                    { "line": 4, "callee": "GET /v2/users/7" }
                ],
                "src/routes.rs": [{ "line": 3, "callee": "GET /users/:param" }]
            })
        ),
        "{show_user}"
    );

    let me = call(&client, "code_refs", json!({ "name": "me", "path": "src/handlers.rs" })).await;
    assert_eq!(
        (me["total"].clone(), me["hits"].clone()),
        (
            json!(2),
            json!({
                "src/requests.rs": [{ "line": 3, "callee": "GET /users/me", "ambiguous": true }],
                "src/routes.rs": [{ "line": 4, "callee": "GET /users/me", "ambiguous": true }]
            })
        ),
        "`me` is defined in two files, and the route is in neither: {me}"
    );
    let calls_of_me = call(&client, "code_refs", json!({ "name": "me" })).await;
    assert_eq!(calls_of_me["total"], 0, "{calls_of_me}");
}

/// A route is pinned by its name in any parameter syntax, as it is looked up without `path`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_route_is_pinned_in_any_parameter_syntax() {
    let (_dir, client) = started_with(&[("src/routes.rs", ROUTES_RS), ("src/requests.rs", REQUESTS_RS)]).await;
    for name in ["GET /users/{id}", "GET /users/:id", "get /users/<id>"] {
        let pinned = call(&client, "code_refs", json!({ "name": name, "path": "src/routes.rs" })).await;
        assert_eq!(
            (pinned["definition"]["name"].clone(), pinned["total"].clone()),
            (json!("GET /users/:param"), json!(2)),
            "{name}: {pinned}"
        );
    }
}

/// An HTTP call is located by a line of the indexed file: once the file is edited, `definition` is
/// refused as for any other reference, and its call sites are flagged `stale`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edited_client_file_is_refused_for_definition_and_its_call_sites_are_stale() {
    let (dir, client) = started_with(&[("src/routes.rs", ROUTES_RS), ("src/requests.rs", REQUESTS_RS)]).await;
    let path = dir.path().join("src/requests.rs");
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("// one\n// two\n// three\n{source}")).unwrap();

    let message = call_err(
        &client,
        "code_refs",
        json!({ "name": "GET /v2/users/7", "relation": "definition", "path": "src/requests.rs", "line": 4 }),
    )
    .await;
    assert!(
        message.contains("`src/requests.rs` changed since it was indexed"),
        "{message}"
    );

    let callers = call(&client, "code_refs", json!({ "name": "GET /users/:param" })).await;
    assert_eq!(
        callers["hits"],
        json!({ "src/requests.rs": [
            { "line": 2, "callee": "GET /users/42", "stale": true },
            { "line": 4, "callee": "GET /v2/users/7", "stale": true }
        ] }),
        "{callers}"
    );
}

/// A Python file whose definitions and call site sit after a multibyte character, so a byte column
/// and a UTF-16 column differ.
const MULTIBYTE_PY: &str = "\
class Café: pass

def helper(value):
    return value

def caller():
    text = \"é\"; return helper(text) + helper(text)
";

/// Two files defining a trait with the same name, each implemented in its own file. The index keys
/// implementations by trait name alone, so nothing tells the two traits apart.
const TRAIT_A_RS: &str = "\
pub trait Draw {
    fn draw(&self);
}

pub struct Circle;

impl Draw for Circle {
    fn draw(&self) {}
}
";

const TRAIT_B_RS: &str = "\
pub trait Draw {
    fn draw(&self);
}

pub struct Square;

impl Draw for Square {
    fn draw(&self) {}
}
";

const IDENTITY_PY: &str = "\
LIMIT = 3

def run(value):
    return LIMIT + value
";

fn outline_symbol<'a>(outline: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    outline["symbols"]
        .as_array()
        .expect("symbols")
        .iter()
        .find(|symbol| symbol["name"] == name)
        .unwrap_or_else(|| panic!("`{name}` missing from {outline}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_definition_row_carries_its_symbol_id_qualified_name_and_span() {
    let (_dir, client) = started_with(&[("src/identity.py", IDENTITY_PY)]).await;
    let answer = call(
        &client,
        "code_refs",
        json!({ "name": "LIMIT", "relation": "definition", "path": "src/identity.py", "line": 4 }),
    )
    .await;
    let definition = &answer["definition"];
    assert!(
        definition["symbol_id"].as_str().is_some_and(|id| id.len() == 32),
        "the definition carries its stable id: {answer}"
    );
    assert_eq!(definition["qualified_name"], "LIMIT", "{answer}");
    assert_eq!(definition["span"]["start_line"], 1, "{answer}");
    assert_eq!(definition["span"]["end_line"], 1, "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_symbol_id_pins_the_same_definition_as_path_and_line() {
    let (_dir, client) = started_with(&[("src/twins.rs", TWINS_RS)]).await;
    let pinned = call(
        &client,
        "code_refs",
        json!({ "name": "new", "path": "src/twins.rs", "line": 12 }),
    )
    .await;
    let id = pinned["definition"]["symbol_id"].as_str().expect("symbol_id");

    let by_id = call(&client, "code_refs", json!({ "name": id })).await;
    assert_eq!(by_id["definition"], pinned["definition"], "{by_id}");

    let beside_a_path = call_err(&client, "code_refs", json!({ "name": id, "path": "src/twins.rs" })).await;
    assert!(
        beside_a_path.contains("a `symbol_id` pins one definition"),
        "{beside_a_path}"
    );
    let unknown = "0".repeat(32);
    let refused = call_err(&client, "code_refs", json!({ "name": unknown })).await;
    assert!(refused.contains("no indexed definition has the symbol_id"), "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn implementations_takes_the_trait_name_and_refuses_a_symbol_id() {
    let (_dir, client) = started_with(&[("src/trait_a.rs", TRAIT_A_RS), ("src/trait_b.rs", TRAIT_B_RS)]).await;
    let by_name = call(
        &client,
        "code_refs",
        json!({ "name": "Draw", "relation": "implementations" }),
    )
    .await;
    let impls: Vec<&str> = by_name["hits"]
        .as_object()
        .expect("hits by path")
        .values()
        .filter_map(|rows| rows.as_array())
        .flatten()
        .filter_map(|row| row["impl_type"].as_str())
        .collect();
    assert_eq!(impls, ["Circle", "Square"], "the trait name matches both: {by_name}");

    let outline = call(&client, "code_outline", json!({ "path": "src/trait_a.rs" })).await;
    let id = outline_symbol(&outline, "Draw")["symbol_id"]
        .as_str()
        .expect("Draw's id");
    let refused = call_err(
        &client,
        "code_refs",
        json!({ "name": id, "relation": "implementations" }),
    )
    .await;
    assert!(refused.contains("takes the trait's name"), "{refused}");
    assert!(refused.contains("symbol_id"), "{refused}");
    assert!(
        refused.contains("{name, relation:\"implementations\""),
        "the refusal names the accepted shape: {refused}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_log_symbol_rows_carry_and_accept_a_symbol_id() {
    let (_dir, client) = started().await;
    let by_pin = call(&client, "git_log", json!({ "path": "tools.py", "symbol": "run" })).await;
    let id = by_pin["symbol_id"].as_str().expect("the pinned symbol's id");
    assert_eq!(by_pin["qualified_name"], "run", "{by_pin}");
    assert_eq!(by_pin["span"]["start_line"], 1, "{by_pin}");

    let by_id = call(&client, "git_log", json!({ "symbol": id })).await;
    assert_eq!(by_id["history"], by_pin["history"], "{by_id}");
    assert_eq!(by_id["symbol_id"], id, "{by_id}");

    let beside_a_path = call_err(&client, "git_log", json!({ "symbol": id, "path": "tools.py" })).await;
    assert!(
        beside_a_path.contains("a `symbol_id` pins one definition and its file"),
        "{beside_a_path}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn utf16_leaves_a_stale_row_s_byte_column_and_says_so() {
    let (dir, client) = started_with(&[("src/multi.py", MULTIBYTE_PY)]).await;
    let column = |answer: &serde_json::Value| answer["hits"]["src/multi.py"][0]["column"].as_u64();

    let fresh = call(&client, "code_refs", json!({ "name": "helper" })).await;
    let byte_column = column(&fresh).expect("a call site in the fresh file");

    let path = dir.path().join("src/multi.py");
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("# edited since the scan\n{source}")).unwrap();

    let stale = call(&client, "code_refs", json!({ "name": "helper", "encoding": "utf16" })).await;
    assert_eq!(
        column(&stale),
        Some(byte_column),
        "a stale row keeps its byte column rather than converting from bytes it does not have: {stale}"
    );
    let notes = stale["notes"]
        .as_array()
        .expect("notes")
        .iter()
        .filter_map(|note| note.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        notes.contains("encoding"),
        "the answer says encoding did not apply: {stale}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_log_utf16_span_counts_units_where_utf8_counts_bytes() {
    let (_dir, client) = started_with(&[("src/cafe.py", "def café(): pass\n")]).await;
    let by_bytes = call(&client, "git_log", json!({ "path": "src/cafe.py", "symbol": "café" })).await;
    let by_units = call(
        &client,
        "git_log",
        json!({ "path": "src/cafe.py", "symbol": "café", "encoding": "utf16" }),
    )
    .await;
    assert_eq!(by_units["symbol_id"], by_bytes["symbol_id"], "{by_units}");
    assert_eq!(by_units["span"]["start_col"], 1, "{by_units}");
    assert_eq!(
        by_units["span"]["end_col"].as_u64().unwrap() + 1,
        by_bytes["span"]["end_col"].as_u64().unwrap(),
        "`é` is two bytes and one code unit: {by_bytes} vs {by_units}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn utf16_columns_count_code_units_where_utf8_counts_bytes() {
    let (_dir, client) = started_with(&[("src/multi.py", MULTIBYTE_PY)]).await;
    let utf8 = call(&client, "code_outline", json!({ "path": "src/multi.py" })).await;
    let utf16 = call(
        &client,
        "code_outline",
        json!({ "path": "src/multi.py", "encoding": "utf16" }),
    )
    .await;
    let span = |outline: &serde_json::Value| outline_symbol(outline, "Café")["span"].clone();
    let (bytes, units) = (span(&utf8), span(&utf16));
    assert_eq!(bytes["start_col"], units["start_col"], "{units}");
    assert_eq!(
        units["end_col"].as_u64().unwrap() + 1,
        bytes["end_col"].as_u64().unwrap(),
        "`é` is two bytes and one code unit: {bytes} vs {units}"
    );

    let callers = |encoding: &str| {
        call(
            &client,
            "code_refs",
            json!({ "name": "helper", "path": "src/multi.py", "encoding": encoding }),
        )
    };
    let (by_bytes, by_units) = (callers("utf8").await, callers("utf16").await);
    let column = |answer: &serde_json::Value| answer["hits"]["src/multi.py"][0]["column"].clone();
    assert_eq!(
        column(&by_units).as_u64().unwrap() + 1,
        column(&by_bytes).as_u64().unwrap(),
        "the call site sits after a multibyte character: {by_bytes} vs {by_units}"
    );
}
