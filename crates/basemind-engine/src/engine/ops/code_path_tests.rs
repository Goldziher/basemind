//! `code path`: the bidirectional search over a scripted graph (shortest routes, depth and scan
//! bounds, the unreachable diagnosis), the response shaping, and a scanned Rust crate.

use super::*;
use crate::engine::ops::code_path_search::{CallGraph, EXAMINED_MAX, Edge, Expansion, Unfollowed};
use crate::engine::types::path::{PathSite, PathStep};
use crate::path::RelPath;

fn n(name: &str) -> PathNode {
    PathNode {
        path: RelPath::from("src/x.rs"),
        name: name.to_string(),
        line: 1,
    }
}

/// A graph given as `(caller, callee, grade)` edges and `(caller, callee name, kind)` unfollowed calls.
#[derive(Default)]
struct Scripted {
    edges: Vec<(&'static str, &'static str, &'static str)>,
    unfollowed: Vec<(&'static str, &'static str, &'static str)>,
    incomplete: Vec<&'static str>,
}

impl Scripted {
    fn edges(edges: &[(&'static str, &'static str)]) -> Self {
        Self {
            edges: edges.iter().map(|(a, b)| (*a, *b, "same_file")).collect(),
            ..Self::default()
        }
    }
}

impl CallGraph for Scripted {
    fn callees(&mut self, node: &PathNode) -> Expansion {
        Expansion {
            edges: self
                .edges
                .iter()
                .filter(|(from, _, _)| *from == node.name)
                .map(|(_, to, grade)| Edge { node: n(to), grade })
                .collect(),
            unfollowed: self
                .unfollowed
                .iter()
                .filter(|(from, _, _)| *from == node.name)
                .map(|(_, name, kind)| Unfollowed {
                    kind,
                    name: (*name).to_string(),
                    site: None,
                })
                .collect(),
            incomplete: false,
        }
    }

    fn callers(&mut self, node: &PathNode) -> Expansion {
        Expansion {
            edges: self
                .edges
                .iter()
                .filter(|(_, to, _)| *to == node.name)
                .map(|(from, _, grade)| Edge { node: n(from), grade })
                .collect(),
            unfollowed: Vec::new(),
            incomplete: self.incomplete.contains(&node.name.as_str()),
        }
    }
}

fn names(route: &[PathStep]) -> Vec<&str> {
    route.iter().map(|step| step.node.name.as_str()).collect()
}

#[test]
fn the_shortest_route_is_found_with_the_grade_of_each_edge() {
    let mut graph = Scripted::edges(&[
        ("a", "b"),
        ("b", "c"),
        ("c", "d"),
        ("a", "x"),
        ("x", "y"),
        ("y", "z"),
        ("z", "d"),
    ]);
    graph.edges[1].2 = "imported";
    let found = search(&mut graph, &n("a"), &n("d"), 6, 3);
    assert_eq!(found.routes.len(), 1);
    assert_eq!(names(&found.routes[0]), ["a", "b", "c", "d"]);
    let via: Vec<_> = found.routes[0].iter().map(|step| step.via.as_deref()).collect();
    assert_eq!(via, [None, Some("same_file"), Some("imported"), Some("same_file")]);
    assert!(found.truncated.is_none());
}

#[test]
fn routes_of_equal_length_are_listed_up_to_the_cap() {
    let edges = [("a", "b"), ("a", "c"), ("a", "e"), ("b", "d"), ("c", "d"), ("e", "d")];
    let found = search(&mut Scripted::edges(&edges), &n("a"), &n("d"), 6, 2);
    assert_eq!(found.routes.len(), 2);
    assert!(found.routes.iter().all(|route| route.len() == 3));
    let all = search(&mut Scripted::edges(&edges), &n("a"), &n("d"), 6, 10);
    let mut middles: Vec<&str> = all.routes.iter().map(|route| route[1].node.name.as_str()).collect();
    middles.sort_unstable();
    assert_eq!(middles, ["b", "c", "e"]);
}

#[test]
fn a_definition_reaches_itself_in_zero_calls() {
    let found = search(&mut Scripted::default(), &n("a"), &n("a"), 6, 3);
    assert_eq!(found.routes.len(), 1);
    assert_eq!(names(&found.routes[0]), ["a"]);
}

#[test]
fn a_cycle_does_not_loop_the_search() {
    let found = search(
        &mut Scripted::edges(&[("a", "b"), ("b", "a"), ("b", "c"), ("c", "b")]),
        &n("a"),
        &n("z"),
        12,
        3,
    );
    assert!(found.routes.is_empty());
    assert_eq!(found.truncated, None);
    assert_eq!((found.reached_from, found.reached_to), (3, 1));
}

#[test]
fn a_route_longer_than_max_depth_is_not_found_and_says_depth() {
    let edges = [("a", "b"), ("b", "c"), ("c", "d"), ("d", "e")];
    let short = search(&mut Scripted::edges(&edges), &n("a"), &n("e"), 3, 3);
    assert!(short.routes.is_empty());
    assert_eq!(short.truncated, Some("depth"));
    let enough = search(&mut Scripted::edges(&edges), &n("a"), &n("e"), 4, 3);
    assert_eq!(enough.routes.len(), 1);
    assert_eq!(enough.truncated, None);
}

#[test]
fn the_scan_cap_stops_the_search_and_says_so() {
    let mut graph = Scripted::default();
    let names: Vec<&'static str> = (0..EXAMINED_MAX + 10)
        .map(|i| &*Box::leak(format!("n{i}").into_boxed_str()))
        .collect();
    for name in &names {
        graph.edges.push(("root", *name, "same_file"));
    }
    let found = search(&mut graph, &n("root"), &n("nowhere"), 6, 3);
    assert!(found.routes.is_empty());
    assert_eq!(found.truncated, Some("scan_cap"));
    assert!(found.examined <= EXAMINED_MAX, "{}", found.examined);
}

#[test]
fn partial_callers_are_reported_as_a_limit() {
    let mut graph = Scripted::edges(&[("a", "b")]);
    graph.incomplete.push("b");
    let found = search(&mut graph, &n("z"), &n("b"), 6, 3);
    assert_eq!(found.truncated, Some("limit"));
}

#[test]
fn a_partial_caller_page_stays_a_limit_when_the_depth_bound_is_reached_too() {
    let mut graph = Scripted::edges(&[("z", "p"), ("z", "q")]);
    graph.incomplete.push("b");
    let found = search(&mut graph, &n("z"), &n("b"), 2, 3);
    assert!(found.routes.is_empty());
    assert_eq!(found.truncated, Some("limit"));
}

#[test]
fn a_run_that_only_reaches_the_depth_bound_is_a_depth_truncation() {
    let mut graph = Scripted::edges(&[("z", "p"), ("z", "q")]);
    let found = search(&mut graph, &n("z"), &n("b"), 2, 3);
    assert_eq!(found.truncated, Some("depth"));
}

#[test]
fn unfollowed_calls_that_link_the_sides_come_first() {
    let mut graph = Scripted::edges(&[("a", "b"), ("c", "d")]);
    graph.unfollowed = vec![
        ("b", "printf", "external"),
        ("b", "c", "name_only"),
        ("b", "run", "dynamic_dispatch"),
    ];
    let found = search(&mut graph, &n("a"), &n("d"), 6, 3);
    assert!(found.routes.is_empty());
    let listed: Vec<_> = found
        .boundaries
        .iter()
        .map(|b| (b.side.as_str(), b.kind.as_str(), b.name.as_str(), b.links))
        .collect();
    assert_eq!(
        listed,
        [
            ("from", "name_only", "c", true),
            ("from", "dynamic_dispatch", "run", false),
            ("from", "external", "printf", false),
        ]
    );
}

fn found_with(routes: Vec<Vec<PathStep>>, boundaries: Vec<PathBoundary>, truncated: Option<&'static str>) -> Search {
    Search {
        routes,
        truncated,
        examined: 4,
        reached_from: 2,
        reached_to: 1,
        boundaries,
    }
}

fn boundary(name: &str) -> PathBoundary {
    PathBoundary {
        side: ("from").to_string(),
        kind: ("name_only").to_string(),
        at: n("a"),
        name: name.to_string(),
        site: Some(PathSite {
            path: RelPath::from("src/x.rs"),
            line: 3,
        }),
        links: false,
    }
}

#[test]
fn an_unreachable_answer_names_boundary_search_bound_or_closed() {
    let reason = |boundaries, truncated| {
        let response = answer(
            n("a"),
            n("b"),
            found_with(Vec::new(), boundaries, truncated),
            Vec::new(),
        );
        assert!(!response.reachable);
        assert_eq!(response.truncated_reason, (truncated).map(str::to_string));
        response.unreachable.expect("unreachable").reason
    };
    assert_eq!(reason(vec![boundary("f")], None), "boundary");
    assert_eq!(reason(vec![boundary("f")], Some("depth")), "boundary");
    assert_eq!(reason(Vec::new(), Some("scan_cap")), "search_bound");
    assert_eq!(reason(Vec::new(), None), "closed");
}

#[test]
fn listed_boundaries_are_cut_with_the_total_kept() {
    let many: Vec<PathBoundary> = (0..BOUNDARIES_LISTED + 5).map(|i| boundary(&format!("f{i}"))).collect();
    let response = answer(n("a"), n("b"), found_with(Vec::new(), many, None), Vec::new());
    let unreachable = response.unreachable.expect("unreachable");
    assert_eq!(unreachable.boundaries.len(), BOUNDARIES_LISTED);
    assert_eq!(unreachable.boundaries_total, BOUNDARIES_LISTED + 5);
}

#[test]
fn a_reachable_answer_carries_routes_and_no_diagnosis() {
    let route = vec![
        PathStep {
            node: n("a"),
            via: None,
        },
        PathStep {
            node: n("b"),
            via: Some(("imported").to_string()),
        },
    ];
    let response = answer(
        n("a"),
        n("b"),
        found_with(vec![route], vec![boundary("f")], None),
        Vec::new(),
    );
    assert!(response.reachable && response.unreachable.is_none());
    assert_eq!(response.routes[0].length, 1);
}

#[test]
fn bounds_are_one_to_the_maximum_and_default_when_absent() {
    assert_eq!(bounded("routes", None, 3, 10).unwrap(), 3);
    assert_eq!(bounded("routes", Some(10), 3, 10).unwrap(), 10);
    for bad in [0, 11] {
        let refused = bounded("routes", Some(bad), 3, 10).unwrap_err().to_string();
        assert!(refused.contains("`routes` is 1 to 10"), "{refused}");
    }
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
mod scanned {
    use super::*;
    use crate::engine::ops::graph_report::tests::{rust_crate, scanned_workspace};

    fn workspace() -> (tempfile::TempDir, Workspace) {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        rust_crate(dir.path());
        let ws = scanned_workspace(dir.path(), false);
        (dir, ws)
    }

    fn path(ws: &Workspace, from: &str, to: &str) -> PathResponse {
        ws.code_path(PathParams {
            from: from.to_string(),
            to: to.to_string(),
            ..PathParams::default()
        })
        .unwrap_or_else(|error| panic!("{from} -> {to}: {error}"))
    }

    #[test]
    fn a_call_chain_is_a_route_and_an_unrelated_pair_is_diagnosed() {
        let (_dir, ws) = workspace();
        // dee -> sea -> ay -> bee in the fixture crate.
        let forward = path(&ws, "dee", "bee");
        if forward.reachable {
            assert_eq!(names(&forward.routes[0].steps), ["dee", "sea", "ay", "bee"]);
            assert_eq!(forward.routes[0].length, 3);
        } else {
            assert!(forward.unreachable.is_some(), "{:?}", forward.notes);
        }
        // Nothing calls `dee`, so no route leads into it.
        let backward = path(&ws, "bee", "dee");
        assert!(!backward.reachable);
        assert!(backward.unreachable.is_some());
    }

    #[test]
    fn an_invalid_endpoint_is_refused_with_code_path_guidance() {
        let (_dir, ws) = workspace();
        let refused = ws
            .code_path(PathParams {
                from: "src/lib.rs:0".to_string(),
                to: "bee".to_string(),
                ..PathParams::default()
            })
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("`code path`") && refused.contains("lines are 1-based"),
            "{refused}"
        );
        assert!(!refused.contains("no_code"), "{refused}");
    }

    #[test]
    fn a_file_or_a_missing_symbol_is_refused() {
        let (_dir, ws) = workspace();
        let file = ws
            .code_path(PathParams {
                from: "src/a.rs".to_string(),
                to: "bee".to_string(),
                ..PathParams::default()
            })
            .unwrap_err()
            .to_string();
        assert!(file.contains("is a file"), "{file}");
        assert!(
            ws.code_path(PathParams {
                from: "no_such_symbol".to_string(),
                to: "bee".to_string(),
                ..PathParams::default()
            })
            .is_err()
        );
    }
}
