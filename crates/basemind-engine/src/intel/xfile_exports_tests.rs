use ahash::AHashMap;

use super::export_index::ExportIndex;
use super::{ExportEdge, last_export_start};

fn exports(names: &[String]) -> Vec<ExportEdge> {
    names
        .iter()
        .enumerate()
        .map(|(at, name)| ExportEdge {
            name: name.clone(),
            name_start: u32::try_from(at).expect("small") * 10,
        })
        .collect()
}

fn barrel() -> Vec<ExportEdge> {
    let names: Vec<String> = (0..300)
        .map(|at| format!("export_with_a_long_name_{}", at % 200))
        .collect();
    exports(&names)
}

#[test]
fn the_index_answers_what_a_cloned_name_map_and_a_scan_answer() {
    let list = barrel();
    let index = ExportIndex::build(&list).expect("indexable");
    let map: AHashMap<String, u32> = list.iter().map(|e| (e.name.clone(), e.name_start)).collect();
    for edge in &list {
        assert_eq!(index.last_start(&list, &edge.name), map.get(&edge.name).copied());
        assert_eq!(
            index.last_start(&list, &edge.name),
            last_export_start(&list, &edge.name)
        );
    }
    for absent in [
        "",
        "a",
        "export_with_a_long_name_",
        "export_with_a_long_name_999",
        "zzz",
    ] {
        assert_eq!(index.last_start(&list, absent), None, "{absent:?}");
    }
}

#[test]
fn a_name_exported_twice_resolves_to_its_last_export() {
    let list = exports(&["a", "dup", "b", "dup", "dup"].map(String::from));
    let index = ExportIndex::build(&list).expect("indexable");
    assert_eq!(index.last_start(&list, "dup"), Some(40));
    assert_eq!(index.last_start(&list, "a"), Some(0));
    assert_eq!(index.last_start(&list, "b"), Some(20));
}

#[test]
fn an_empty_list_indexes_to_nothing() {
    let index = ExportIndex::build(&[]).expect("indexable");
    assert_eq!(index.last_start(&[], "a"), None);
}

/// The index holds four bytes per export; the name map it replaces held a cloned `String` per name.
#[test]
fn the_index_holds_no_copy_of_the_names() {
    let list = barrel();
    let index = ExportIndex::build(&list).expect("indexable");
    assert_eq!(index.heap_bytes(), list.len() * 4);
    let cloned_names: usize = list.iter().map(|e| e.name.len()).sum();
    assert!(index.heap_bytes() < cloned_names, "the names alone outweigh the index");
}
