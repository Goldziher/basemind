use super::*;

fn exports(names: &[&str]) -> Vec<ExportEdge> {
    names
        .iter()
        .enumerate()
        .map(|(at, name)| ExportEdge {
            name: (*name).to_string(),
            name_start: u32::try_from(at).expect("small") * 10,
        })
        .collect()
}

#[test]
fn a_scan_finds_an_export_and_misses_an_absent_one() {
    let list = exports(&["a", "b", "c"]);
    assert_eq!(last_export_start(&list, "b"), Some(10));
    assert_eq!(last_export_start(&list, "z"), None);
    assert_eq!(last_export_start(&[], "a"), None);
}

#[test]
fn a_name_exported_twice_resolves_to_its_last_export() {
    let list = exports(&["a", "dup", "b", "dup"]);
    assert_eq!(last_export_start(&list, "dup"), Some(30));
}

/// The scan must answer what the name map the catalogue still builds for a barrel answers, for
/// every name, including a duplicated one: a file's answer cannot depend on its export count.
#[test]
fn the_scan_answers_what_the_name_map_answers() {
    let names: Vec<String> = (0..EXPORT_MAP_MIN_EXPORTS * 2)
        .map(|at| format!("n{}", at % 90))
        .collect();
    let list = exports(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let map: AHashMap<String, u32> = list.iter().map(|e| (e.name.clone(), e.name_start)).collect();
    for name in names.iter().map(String::as_str).chain(["missing"]) {
        assert_eq!(last_export_start(&list, name), map.get(name).copied(), "{name}");
    }
}

fn slack_string(text: &str) -> String {
    let mut owned = String::with_capacity(text.len() + 64);
    owned.push_str(text);
    owned
}

#[test]
fn shrinking_facts_releases_slack_and_changes_no_value() {
    use crate::intel::model::NamedReexport;

    let import = ImportEdge {
        local: slack_string("useThing"),
        specifier: slack_string("./thing"),
        imported: Some(slack_string("useThing")),
        is_type: false,
        local_start: 7,
        module_only: false,
    };
    let mut imports = Vec::with_capacity(32);
    imports.push(import.clone());
    let mut exported = Vec::with_capacity(32);
    exported.push(ExportEdge {
        name: slack_string("thing"),
        name_start: 3,
    });
    let reexport = ReexportEdge {
        specifier: slack_string("./impl"),
        specifier_start: 1,
        named: Some(NamedReexport {
            exported: slack_string("b"),
            imported: slack_string("a"),
        }),
        is_type: false,
    };
    let mut facts = FileFacts {
        imports,
        exports: exported,
        reexports: vec![reexport.clone()],
        import_uses: Vec::with_capacity(32),
    };

    facts.shrink_to_fit();

    assert_eq!(facts.imports, vec![import]);
    assert_eq!(facts.reexports, vec![reexport]);
    assert_eq!(facts.exports[0].name, "thing");
    assert_eq!(facts.imports.capacity(), 1);
    assert_eq!(facts.exports.capacity(), 1);
    assert_eq!(facts.import_uses.capacity(), 0);
    assert_eq!(facts.imports[0].local.capacity(), "useThing".len());
    assert_eq!(facts.imports[0].specifier.capacity(), "./thing".len());
    assert_eq!(facts.exports[0].name.capacity(), "thing".len());
}

fn sized_facts() -> FileFacts {
    let mut facts = FileFacts {
        imports: vec![ImportEdge {
            local: "ab".to_string(),
            specifier: "./cde".to_string(),
            imported: Some("f".to_string()),
            is_type: false,
            local_start: 0,
            module_only: false,
        }],
        exports: exports(&["xyz"]),
        reexports: Vec::new(),
        import_uses: vec![ResolvedEdge {
            use_start: 0,
            use_end: 1,
            def_start: 2,
            def_end: 3,
        }],
    };
    facts.shrink_to_fit();
    facts
}

#[test]
fn heap_bytes_counts_every_string_and_vector_of_the_facts() {
    let facts = sized_facts();
    let strings = facts.imports[0].local.capacity()
        + facts.imports[0].specifier.capacity()
        + facts.imports[0].imported.as_ref().map_or(0, String::capacity)
        + facts.exports[0].name.capacity();
    let vectors = std::mem::size_of::<ImportEdge>()
        + std::mem::size_of::<ExportEdge>()
        + std::mem::size_of::<ResolvedEdge>();

    assert_eq!(facts.heap_bytes(), strings + vectors);
}

#[test]
fn resident_heap_bytes_adds_the_keys_to_the_facts_of_every_importer() {
    let mut importers: AHashMap<String, FileFacts> = AHashMap::new();
    assert_eq!(resident_heap_bytes(&importers), 0);

    let key = "src/a.ts".to_string();
    let expected = key.capacity() + sized_facts().heap_bytes();
    importers.insert(key, sized_facts());

    assert_eq!(resident_heap_bytes(&importers), u64::try_from(expected).expect("small"));
}
