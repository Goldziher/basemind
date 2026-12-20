use super::*;

fn import(local_start: u32) -> ImportEdge {
    ImportEdge {
        local: format!("n{local_start}"),
        specifier: "./m".to_string(),
        imported: Some("x".to_string()),
        is_type: false,
        local_start,
        module_only: false,
    }
}

fn edge(use_start: u32, def_start: u32) -> ResolvedEdge {
    ResolvedEdge {
        use_start,
        use_end: use_start + 1,
        def_start,
        def_end: def_start + 1,
    }
}

/// What the stitch computed before this type existed: scan every edge of the file for each binding.
fn reference_use_starts(local_start: u32, intra: &[ResolvedEdge]) -> Vec<u32> {
    let mut use_starts = vec![local_start];
    for edge in intra {
        if edge.def_start == local_start && !use_starts.contains(&edge.use_start) {
            use_starts.push(edge.use_start);
        }
    }
    use_starts
}

#[test]
fn a_binding_lists_its_own_site_then_each_use_once_in_discovery_order() {
    let intra = [
        edge(50, 7),
        edge(900, 3),
        edge(20, 7),
        edge(50, 7),
        edge(7, 7),
        edge(30, 3),
    ];
    let uses = ImportUses::from_edges(&[import(7), import(3)], &intra);

    assert_eq!(uses.use_starts(7), vec![7, 50, 20]);
    assert_eq!(uses.use_starts(3), vec![3, 900, 30]);
}

#[test]
fn a_binding_with_no_uses_lists_only_its_own_site() {
    let uses = ImportUses::from_edges(&[import(7), import(9)], &[edge(50, 7)]);

    assert_eq!(uses.use_starts(9), vec![9]);
    assert_eq!(uses.use_starts(1), vec![1]);
}

#[test]
fn edges_that_bind_to_no_import_are_not_kept() {
    let intra: Vec<ResolvedEdge> = (0..64).map(|i| edge(1000 + i, 500)).collect();
    let uses = ImportUses::from_edges(&[import(7)], &intra);

    assert_eq!(uses.len(), 0);
    assert_eq!(uses.heap_bytes(), 0);
}

#[test]
fn imports_that_cannot_bind_a_name_keep_no_uses() {
    let mut type_only = import(7);
    type_only.is_type = true;
    let mut module_only = import(9);
    module_only.module_only = true;
    let intra = [edge(50, 7), edge(60, 9)];

    assert_eq!(ImportUses::from_edges(&[type_only, module_only], &intra).len(), 0);
}

#[test]
fn a_start_shared_with_a_binding_import_keeps_its_uses() {
    let mut type_only = import(7);
    type_only.is_type = true;
    let uses = ImportUses::from_edges(&[type_only, import(7)], &[edge(50, 7)]);

    assert_eq!(uses.use_starts(7), vec![7, 50]);
}

#[test]
fn every_binding_matches_the_scan_of_the_whole_edge_vector() {
    let intra: Vec<ResolvedEdge> = (0..400u32)
        .map(|i| edge(1000 + (i * 7) % 53, [3, 7, 11, 500][(i % 4) as usize]))
        .collect();
    let imports = [import(3), import(7), import(11)];
    let uses = ImportUses::from_edges(&imports, &intra);

    for local_start in [3, 7, 11, 500, 0] {
        assert_eq!(
            uses.use_starts(local_start),
            if local_start == 500 || local_start == 0 {
                vec![local_start]
            } else {
                reference_use_starts(local_start, &intra)
            },
            "binding {local_start}"
        );
    }
}

#[test]
fn what_is_kept_scales_with_distinct_uses_not_with_edges() {
    let intra: Vec<ResolvedEdge> = (0..4096).map(|i| edge(1000 + i % 8, 7)).collect();
    let mut uses = ImportUses::from_edges(&[import(7)], &intra);
    uses.shrink_to_fit();

    assert_eq!(uses.len(), 8);
    assert_eq!(uses.heap_bytes(), 8 * std::mem::size_of::<(u32, u32)>());
}
