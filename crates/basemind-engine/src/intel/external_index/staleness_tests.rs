use super::*;

#[test]
fn the_verdict_follows_the_threshold() {
    assert_eq!(
        IndexStaleness::classify(Some(3), 50),
        IndexStaleness::Current { commits_behind: 3 }
    );
    assert_eq!(
        IndexStaleness::classify(Some(50), 50),
        IndexStaleness::Current { commits_behind: 50 }
    );
    assert_eq!(
        IndexStaleness::classify(Some(51), 50),
        IndexStaleness::Stale { commits_behind: 51 }
    );
    assert_eq!(IndexStaleness::classify(None, 50), IndexStaleness::Unknown);
}

#[test]
fn only_a_stale_index_carries_a_note() {
    assert!(
        IndexStaleness::Stale { commits_behind: 60 }
            .note("i.scip")
            .expect("note")
            .contains("60 commits behind")
    );
    assert_eq!(IndexStaleness::Current { commits_behind: 1 }.note("i.scip"), None);
    assert_eq!(IndexStaleness::Unknown.note("i.scip"), None);
}

#[test]
fn the_sidecar_round_trips_beside_the_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = dir.path().join("index.scip");
    assert_eq!(read_sidecar(&index), None);
    let sidecar = Sidecar {
        head: "abc123".into(),
        tool: "scip-go".into(),
    };
    write_sidecar(&index, &sidecar).expect("write");
    assert_eq!(sidecar_path(&index), dir.path().join("index.scip.basemind.json"));
    assert_eq!(read_sidecar(&index), Some(sidecar));
}
