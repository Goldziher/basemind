//! Implementations are scoped to the definition's language family: a Java interface does not
//! collect TypeScript classes that spell its name, while an unpinned name defined in several
//! families is answered across them with a note.

use super::run_find_implementations;
use crate::config::ConfigV1;
use crate::engine::MapCache;
use crate::engine::types::refs::FindImplementationsParams;
use crate::scanner::{ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

fn write(root: &std::path::Path, name: &str, text: &str) {
    if let Some(parent) = std::path::Path::new(name).parent() {
        std::fs::create_dir_all(root.join(parent)).expect("parent dir");
    }
    std::fs::write(root.join(name), text).expect("write fixture file");
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    cache: MapCache,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, text) in files {
            write(dir.path(), name, text);
        }
        let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
        scan(
            dir.path(),
            &mut store,
            &ConfigV1::with_defaults(),
            ScanSource::WorkingTree,
            crate::scanner::EmbedMode::Inline,
            crate::retrieval_wiring::backend(),
        )
        .expect("scan");
        let cache = MapCache::build(&store, 0);
        Self {
            _dir: dir,
            store,
            cache,
        }
    }

    fn implementations(&self, base: &str, pinned_family: Option<&str>) -> super::FindImplementationsResponse {
        let index = crate::index::view::StandaloneView(
            self.store
                .index_db
                .clone()
                .expect("a writer store opens the fjall index"),
        );
        run_find_implementations(
            &index,
            FindImplementationsParams {
                trait_name: base.to_string(),
                substring: false,
                language: None,
                limit: None,
                max_tokens: None,
                cursor: None,
            },
            pinned_family,
            &self.cache,
            &crate::engine::tokens::BytesPerFour,
            || None,
        )
        .expect("implementations")
    }
}

const JAVA: &str = "Message.java";
const JAVA_TEXT: &str = "interface Message {}\nclass Child implements Message {}\n";
const TYPESCRIPT: &str = "other.ts";
const TYPESCRIPT_TEXT: &str = "interface Message {}\nclass Other implements Message {}\n";

/// A base pinned to its Java definition ignores a TypeScript class that spells the same name: a TS
/// class cannot implement a Java interface.
#[test]
fn a_pinned_java_interface_ignores_typescript_classes() {
    let fixture = Fixture::new(&[(JAVA, JAVA_TEXT), (TYPESCRIPT, TYPESCRIPT_TEXT)]);
    let answer = fixture.implementations("Message", Some("java"));
    assert_eq!(answer.total, 1, "{:?}", answer.hits);
    let paths: Vec<String> = answer.hits.iter().map(|hit| hit.path.to_string()).collect();
    assert_eq!(paths, [JAVA]);
    assert_eq!(answer.hits[0].impl_type, "Child");
}

/// Unpinned, the same name is defined in two families, so every family's rows are kept and the
/// answer says why.
#[test]
fn an_unpinned_name_defined_in_two_families_keeps_both_with_a_note() {
    let fixture = Fixture::new(&[(JAVA, JAVA_TEXT), (TYPESCRIPT, TYPESCRIPT_TEXT)]);
    let answer = fixture.implementations("Message", None);
    assert_eq!(answer.total, 2, "{:?}", answer.hits);
    assert!(
        answer
            .notes
            .iter()
            .any(|note| note.contains("more than one language family") && note.contains("java")),
        "{:?}",
        answer.notes
    );
}

/// A name defined in one family only is scoped to it even when another family's file names it: the
/// TypeScript class is no implementor of the Java interface it merely spells.
#[test]
fn a_name_defined_in_one_family_ignores_other_families_unpinned() {
    let fixture = Fixture::new(&[
        (
            JAVA,
            "interface Message {}\nclass Child implements Message {}\nclass Second implements Message {}\n",
        ),
        (TYPESCRIPT, "class Other implements Message {}\n"),
    ]);
    let answer = fixture.implementations("Message", None);
    assert_eq!(answer.total, 2, "{:?}", answer.hits);
    assert!(answer.hits.iter().all(|hit| hit.path.to_string() == JAVA));
    assert!(answer.notes.is_empty(), "{:?}", answer.notes);
}

/// JavaScript and TypeScript are one family: a TS class still implements a JS base.
#[test]
fn a_javascript_definition_still_sees_typescript_implementors() {
    let fixture = Fixture::new(&[
        ("base.js", "export class Base {}\n"),
        ("child.ts", "class Child implements Base {}\n"),
    ]);
    let answer = fixture.implementations("Base", Some("javascript"));
    assert_eq!(answer.total, 1, "{:?}", answer.hits);
    assert_eq!(answer.hits[0].path.to_string(), "child.ts");
}

/// Only a unique definition is inferred from: several definitions in one family leave the answer
/// unscoped rather than narrowing on a guess the caller cannot see.
#[test]
fn several_definitions_in_one_family_stay_unscoped() {
    let fixture = Fixture::new(&[
        ("a.java", "interface Message {}\nclass A implements Message {}\n"),
        ("b.java", "interface Message {}\nclass B implements Message {}\n"),
        ("other.ts", "class Other implements Message {}\n"),
    ]);
    let answer = fixture.implementations("Message", None);
    assert_eq!(answer.total, 3, "{:?}", answer.hits);
    assert!(answer.notes.is_empty(), "{:?}", answer.notes);
}
