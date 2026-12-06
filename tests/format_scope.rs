//! `RELEASE_MINOR` is an input to no persisted format ([`basemind::version`]): a release that bumps
//! it leaves an index this build opens without rebuilding, and only a bumped format constant rebuilds
//! its store. `basemind upgrade --plan` is the dry run of that open, and its verdicts come from the
//! code that acts on them, so this test drives the real binary:
//!
//! 1. a scanned data home plans no rebuild for any store (a release with no format bump);
//! 2. doctoring the group marker's index format back one plans exactly the group index to rebuild,
//!    and leaves every other store and the views alone;
//! 3. doctoring the view file map's schema back one plans exactly `blobs and file maps` to rebuild,
//!    and leaves the group index alone.
//!
//! The previous-release half lives in `upgrade_from_release.rs` (an old binary's index upgraded by
//! this build); this test is the half that needs no release: it edits the persisted version of one
//! store, which is what a format bump is from the opener's side.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_basemind");
const INDEX_FILE: &str = "index.msgpack";
const GROUP_MARKER: &str = "group.json";

/// A repository scanned into `data` by [`BIN`], and the data home it lives in.
struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    data: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        std::fs::create_dir_all(repo.join("src")).expect("repo");
        std::fs::write(repo.join("src/lib.rs"), "pub fn alpha(x: u32) -> u32 {\n    x + 1\n}\n").expect("source");
        std::fs::write(
            repo.join("basemind.toml"),
            "\"$schema\" = \"v1\"\n\n[documents]\nembed = false\n",
        )
        .expect("config");
        Self { _tmp: tmp, repo, data }
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(BIN)
            .arg("--root")
            .arg(&self.repo)
            .arg("--no-color")
            .args(args)
            .env("BASEMIND_DATA_HOME", &self.data)
            .env("BASEMIND_COMMS_DIR", self.data.join("comms"))
            .env("NO_COLOR", "1")
            .output()
            .expect("spawn basemind")
    }

    fn scan(&self) {
        let out = self.run(&["scan"]);
        assert!(
            out.status.success(),
            "scan failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn plan(&self) -> Value {
        let out = self.run(&["--json", "upgrade", "--plan"]);
        assert!(
            out.status.success(),
            "upgrade --plan failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let start = stdout.find('{').expect("a JSON document on stdout");
        serde_json::from_str(&stdout[start..]).expect("valid plan JSON")
    }

    fn group_marker(&self, plan: &Value) -> PathBuf {
        let group = plan["groups"][0]["group"].as_str().expect("a group key");
        self.data.join("cache/groups").join(group).join(GROUP_MARKER)
    }

    fn view_map(&self, plan: &Value) -> PathBuf {
        let key = plan["groups"][0]["workspaces"][0]["key"]
            .as_str()
            .expect("a workspace key");
        self.data
            .join("cache/workspaces")
            .join(key)
            .join("views/working")
            .join(INDEX_FILE)
    }
}

fn store<'a>(plan: &'a Value, name: &str) -> &'a Value {
    plan["stores"]
        .as_array()
        .expect("stores")
        .iter()
        .find(|store| store["store"] == name)
        .unwrap_or_else(|| panic!("no {name} store in {plan}"))
}

fn rebuild(plan: &Value, name: &str) -> Option<bool> {
    store(plan, name)["rebuild"].as_bool()
}

/// Every view of the first group.
fn view_actions(plan: &Value) -> Vec<String> {
    plan["groups"][0]["workspaces"]
        .as_array()
        .expect("workspaces")
        .iter()
        .flat_map(|workspace| workspace["views"].as_array().expect("views"))
        .map(|view| view["action"].as_str().expect("action").to_string())
        .collect()
}

#[test]
fn a_format_bump_rebuilds_only_its_store_and_no_bump_keeps_everything() {
    let fixture = Fixture::new();
    fixture.scan();

    // --- no format bump: the index this build wrote opens without rebuilding ---------------------
    let plan = fixture.plan();
    assert_eq!(
        plan["schema"].as_u64(),
        Some(u64::from(basemind::extract::SCHEMA_VER)),
        "the plan names the blob format this build writes"
    );
    for name in ["blobs and file maps", "group index", "git cache"] {
        assert_eq!(
            rebuild(&plan, name),
            Some(false),
            "no format changed, so {name} is kept: {plan}"
        );
    }
    assert_eq!(
        view_actions(&plan),
        vec!["keep".to_string()],
        "the view's map is current, so its first open keeps it: {plan}"
    );
    assert_eq!(
        plan["groups"][0]["index_replaced"],
        Value::Bool(false),
        "the group marker records this build's index format: {plan}"
    );

    // A release minor alone is no format: the plan carries no release field, and the four formats
    // are constants of their own. Assert the latter, so a future coupling fails here.
    assert_eq!(basemind::extract::SCHEMA_VER, basemind::version::BLOB_FORMAT);
    assert_eq!(basemind::index::INDEX_SCHEMA_VER, basemind::version::INDEX_FORMAT);

    // --- bump one format constant: only its store rebuilds ---------------------------------------
    let marker_path = fixture.group_marker(&plan);
    let marker = std::fs::read_to_string(&marker_path).expect("read the group marker");
    let mut marker: Value = serde_json::from_str(&marker).expect("parse the group marker");
    marker["index_format"] = Value::from(u64::from(basemind::version::INDEX_FORMAT - 1));
    std::fs::write(&marker_path, marker.to_string()).expect("write the group marker");

    let plan = fixture.plan();
    assert_eq!(
        rebuild(&plan, "group index"),
        Some(true),
        "an older index format rebuilds the group index: {plan}"
    );
    for name in ["blobs and file maps", "git cache"] {
        assert_eq!(
            rebuild(&plan, name),
            Some(false),
            "the group index bump must not rebuild {name}: {plan}"
        );
    }
    assert_eq!(
        view_actions(&plan),
        vec!["keep".to_string()],
        "the view's own format did not change: {plan}"
    );
    assert!(
        store(&plan, "group index")["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("older format")),
        "the reason names the older format: {plan}"
    );

    // Restore it, then bump the blob format instead through the view's file map.
    marker["index_format"] = Value::from(u64::from(basemind::version::INDEX_FORMAT));
    std::fs::write(&marker_path, marker.to_string()).expect("restore the group marker");
    let map_path = fixture.view_map(&plan);
    let stale = basemind::version::BLOB_FORMAT - 1;
    let map = rmp_serde::to_vec_named(&serde_json::json!({ "schema_ver": stale, "files": {} }))
        .expect("encode the stale file map");
    std::fs::write(&map_path, map).expect("write the stale file map");

    let plan = fixture.plan();
    assert_eq!(
        rebuild(&plan, "blobs and file maps"),
        Some(true),
        "an older blob format rebuilds the blobs and file maps: {plan}"
    );
    for name in ["group index", "git cache"] {
        assert_eq!(
            rebuild(&plan, name),
            Some(false),
            "the blob bump must not rebuild {name}: {plan}"
        );
    }
    assert_eq!(
        view_actions(&plan),
        vec!["rebuild".to_string()],
        "the view holding the older map is rebuilt: {plan}"
    );
    assert_eq!(
        plan["groups"][0]["workspaces"][0]["views"][0]["older_schema"].as_u64(),
        Some(u64::from(stale)),
        "the plan names the schema the map was written under: {plan}"
    );
}

/// The repository root the fixture scans is a plain directory; the binary must key it as a group all
/// the same, or `upgrade --plan` has nothing to describe.
#[test]
fn the_fixture_is_a_planned_group() {
    let fixture = Fixture::new();
    fixture.scan();
    let plan = fixture.plan();
    assert!(
        !plan["groups"].as_array().expect("groups").is_empty(),
        "the scan left a group: {plan}"
    );
    assert!(
        Path::new(&plan["data_home"].as_str().expect("data home")).starts_with(&fixture.data),
        "the plan reads the fixture's data home: {plan}"
    );
}
