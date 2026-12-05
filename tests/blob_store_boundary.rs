//! Blob paths are computed in one place. Outside the filesystem blob store and its layout module, no
//! non-test source of the engine builds a path under the blob namespace directory, so every blob
//! read goes through [`BlobStore`](basemind_engine::store_blob_backend::BlobStore).

use std::path::{Path, PathBuf};

/// The modules that own the blob file layout.
const LAYOUT_OWNERS: [&str; 2] = ["store_blob_backend.rs", "store_blob_layout.rs"];

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|error| panic!("read_dir {}: {error}", dir.display()));
    for entry in entries {
        let path = entry.expect("read directory entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("_tests.rs") || name == "tests.rs")
}

fn is_layout_owner(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| LAYOUT_OWNERS.contains(&name))
}

#[test]
fn only_the_blob_layout_modules_join_paths_under_the_blob_directory() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for src in [
        manifest_dir.join("src"),
        manifest_dir.join("crates/basemind-engine/src"),
    ] {
        let before = files.len();
        collect_rs_files(&src, &mut files);
        assert!(files.len() > before, "found no .rs files under {}", src.display());
    }

    let offenders: Vec<String> = files
        .iter()
        .filter(|file| !is_test_file(file) && !is_layout_owner(file))
        .filter(|file| {
            std::fs::read_to_string(file)
                .unwrap_or_else(|error| panic!("read {}: {error}", file.display()))
                .contains("blobs_dir.join(")
        })
        .map(|file| file.strip_prefix(manifest_dir).unwrap_or(file).display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "these files join a path under `blobs_dir`; go through `BlobStore` or the layout module instead:\n{}",
        offenders.join("\n")
    );
}
