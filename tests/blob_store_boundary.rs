//! The deprecated `Store::blobs_dir` field and path arithmetic under the blob namespace stay inside
//! the blob store's own modules. Every other source reads and writes blobs through
//! [`BlobStore`](basemind_engine::store_blob_backend::BlobStore), so a host can supply another
//! implementation and the filesystem layout cannot creep back into the engine.
//!
//! The check parses each file and rejects:
//! - a read of the `blobs_dir` field (`store.blobs_dir`, the deprecated public path),
//! - a local or parameter named `blobs_dir` (a helper that would rebuild the path arithmetic),
//! - a path operation (`join`, `parent`, `with_extension`, ...) applied to `blobs_dir()`.
//!
//! The field's declaration and its initialization in `Store`'s constructors are not uses this test
//! needs to reject: they keep the deprecated field working while the binary migrates to the
//! accessor. The accessor itself lives in `store_blob_backend.rs`, one of the layout owners.

use std::path::{Path, PathBuf};

use syn::visit::Visit;
use syn::{Expr, Member};

/// The modules that own the blob file layout and the `Store` accessor over it.
const LAYOUT_OWNERS: [&str; 2] = ["store_blob_backend.rs", "store_blob_layout.rs"];

/// Path operations that turn the namespace directory into a path under it.
const PATH_OPS: [&str; 8] = [
    "join",
    "parent",
    "with_extension",
    "with_file_name",
    "strip_prefix",
    "ancestors",
    "exists",
    "canonicalize",
];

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

/// Whether an expression is the `blobs_dir()` accessor call.
fn calls_accessor(expr: &Expr) -> bool {
    matches!(expr, Expr::MethodCall(call) if call.method == "blobs_dir")
}

#[derive(Default)]
struct BlobsDirUse {
    found: Vec<String>,
}

impl<'ast> Visit<'ast> for BlobsDirUse {
    fn visit_expr_field(&mut self, field: &'ast syn::ExprField) {
        if matches!(&field.member, Member::Named(name) if name == "blobs_dir") {
            self.found.push("reads the deprecated `blobs_dir` field".to_string());
        }
        syn::visit::visit_expr_field(self, field);
    }

    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        if pat.ident == "blobs_dir" {
            self.found.push("binds a `blobs_dir` parameter or local".to_string());
        }
        syn::visit::visit_pat_ident(self, pat);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if PATH_OPS.iter().any(|op| call.method == op) && calls_accessor(&call.receiver) {
            self.found.push(format!("applies `{}` to `blobs_dir()`", call.method));
        }
        syn::visit::visit_expr_method_call(self, call);
    }
}

fn uses(path: &Path) -> Vec<String> {
    let source = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
    let mut scan = BlobsDirUse::default();
    scan.visit_file(&file);
    scan.found
}

#[test]
fn only_the_blob_layout_modules_name_the_blob_directory() {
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

    let mut checked = 0;
    let offenders: Vec<String> = files
        .iter()
        .filter(|file| !is_test_file(file) && !is_layout_owner(file))
        .flat_map(|file| {
            checked += 1;
            let relative = file.strip_prefix(manifest_dir).unwrap_or(file).display().to_string();
            uses(file).into_iter().map(move |reach| format!("{relative}: {reach}"))
        })
        .collect();
    assert!(checked > 100, "checked only {checked} source files");
    assert!(
        offenders.is_empty(),
        "these files reach into the blob namespace; go through `BlobStore` or the layout module instead:\n{}",
        offenders.join("\n")
    );
}
