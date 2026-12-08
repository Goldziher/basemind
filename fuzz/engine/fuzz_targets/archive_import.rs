//! A tar index archive through `import_archive` into an empty data home: the manifest and its
//! limits, the entry-path and entry-type checks, the size and digest checks, the blob envelope check
//! and the staging area. The archive is built from an `ArchiveInput` whose manifest carries this
//! build's stamps, so mutation reaches the entry checks instead of stopping at the first stamp.
//! Invariants: no panic; a refused import leaves the data home empty (nothing is placed on error);
//! nothing is written outside the data home.

#![no_main]

use basemind_engine::data_root::DataRoot;
use basemind_engine::index_archive::{ImportLimits, ImportOptions, import_archive};
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use basemind_fuzz_engine::archive::{ArchiveInput, GROUP, MODEL_KEY, VIEW, WORKSPACE};
use libfuzzer_sys::fuzz_target;

const IMPORT_MAX_BYTES: u64 = 1 << 24;

fn entry_count(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map_or(0, Iterator::count)
}

fuzz_target!(|input: ArchiveInput| {
    let tar = input.build();
    if tar.len() > MAX_INPUT_BYTES * 4 {
        return;
    }
    let sandbox = tempfile::tempdir().expect("create the sandbox");
    let archive = sandbox.path().join("index.tar");
    std::fs::write(&archive, &tar).expect("write the archive");
    let home = sandbox.path().join("home");
    let data = DataRoot::new(&home);
    let options = ImportOptions {
        workspace: WORKSPACE,
        group: GROUP,
        view: VIEW,
        model_key: MODEL_KEY,
        exclude_vectors: input.exclude_vectors,
        limits: ImportLimits {
            max_bytes: IMPORT_MAX_BYTES,
        },
    };
    let outcome = import_archive(&data, &archive, options);
    if outcome.is_err() {
        assert_eq!(entry_count(&home), 0, "a refused import left files in the data home");
    }
    assert_eq!(
        entry_count(sandbox.path()),
        if home.exists() { 2 } else { 1 },
        "an import wrote outside its data home"
    );
});
