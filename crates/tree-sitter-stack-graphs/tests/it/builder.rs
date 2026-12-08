// ------------------------------------------------------------------------------------------------
// Copyright © 2022, stack-graphs authors.
// Licensed under either of Apache License, Version 2.0, or MIT license, at your option.
// Please see the LICENSE-APACHE or LICENSE-MIT files in this distribution for license details.
// ------------------------------------------------------------------------------------------------

use stack_graphs::graph::StackGraph;
use tree_sitter_graph::Variables;
use tree_sitter_stack_graphs::FILE_PATH_VAR;
use tree_sitter_stack_graphs::NoCancellation;
use tree_sitter_stack_graphs::StackGraphLanguage;

use crate::edges::check_stack_graph_edges;
use crate::nodes::check_stack_graph_nodes;

#[test]
fn can_support_preexisting_nodes() {
    let tsg = r#"
    (module)@mod {
      node @mod.lexical_scope
    }
    "#;
    let python = "pass";

    let file_name = "test.py";

    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file(file_name);
    let node_id = graph.new_node_id(file);
    let _preexisting_node = graph.add_scope_node(node_id, true).unwrap();

    let mut globals = Variables::new();
    globals
        .add(FILE_PATH_VAR.into(), file_name.into())
        .expect("failed to add file path variable");

    let language = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), tsg).unwrap();
    language
        .build_stack_graph_into(&mut graph, file, python, &globals, &NoCancellation)
        .expect("Failed to build graph");
}

#[test]
fn can_support_several_clashing_preexisting_nodes() {
    let tsg = r#"
    (module)@mod {
      node first
      node second
      node third
    }
    "#;
    let python = "pass";

    let file_name = "test.py";

    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file(file_name);
    for _ in 0..2 {
        let node_id = graph.new_node_id(file);
        graph.add_scope_node(node_id, true).unwrap();
    }

    let mut globals = Variables::new();
    globals
        .add(FILE_PATH_VAR.into(), file_name.into())
        .expect("failed to add file path variable");

    let language = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), tsg).unwrap();
    language
        .build_stack_graph_into(&mut graph, file, python, &globals, &NoCancellation)
        .expect("Failed to build graph");

    assert_eq!(graph.nodes_for_file(file).count(), 5);
}

#[test]
fn can_support_injected_nodes() {
    let tsg = r#"
    global EXT_NODE
    (module)@mod {
      node @mod.lexical_scope
      edge @mod.lexical_scope -> EXT_NODE
    }
    "#;
    let python = "pass";

    let file_name = "test.py";

    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file(file_name);
    let node_id = graph.new_node_id(file);
    let _preexisting_node = graph.add_scope_node(node_id, true).unwrap();

    let language = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), tsg).unwrap();
    let mut builder = language.builder_into_stack_graph(&mut graph, file, python);

    let mut globals = Variables::new();
    globals
        .add(FILE_PATH_VAR.into(), file_name.into())
        .expect("failed to add file path variable");

    globals
        .add("EXT_NODE".into(), builder.inject_node(node_id).into())
        .expect("Failed to add EXT_NODE variable");

    builder.build(&globals, &NoCancellation).expect("Failed to build graph");

    check_stack_graph_nodes(&graph, file, &["[test.py(0) exported scope]", "[test.py(1) scope]"]);
    check_stack_graph_edges(&graph, &["[test.py(1) scope] -0-> [test.py(0) exported scope]"]);
}

const SAMPLE_TSG: &str = r#"
(module)@mod {
  node @mod.lexical_scope
  attr (@mod.lexical_scope) is_exported
}
(function_definition name:(identifier)@name)@func {
  node @name.def
  attr (@name.def) type = "pop_symbol", symbol = (source-text @name), is_definition, source_node = @name
  edge @name.def -> @func.after_scope
  node @func.after_scope
}
"#;
const SAMPLE_PYTHON: &str = "def foo():\n    pass\n\ndef bar():\n    pass\n";

fn build_sample(language: &StackGraphLanguage) -> (StackGraph, tree_sitter::Tree) {
    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file("test.py");
    let mut globals = Variables::new();
    globals
        .add(FILE_PATH_VAR.into(), "test.py".into())
        .expect("failed to add file path variable");
    let tree = language
        .build_stack_graph_into_with_tree(&mut graph, file, SAMPLE_PYTHON, &globals, &NoCancellation)
        .expect("Failed to build graph");
    (graph, tree)
}

fn describe(graph: &StackGraph) -> Vec<String> {
    graph
        .iter_nodes()
        .map(|node| graph[node].display(graph).to_string())
        .collect()
}

#[test]
fn build_with_tree_returns_the_parse_tree_after_one_parse() {
    let language = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), SAMPLE_TSG).unwrap();
    let before = tree_sitter_stack_graphs::parses_on_this_thread();
    let (graph, tree) = build_sample(&language);
    assert_eq!(tree_sitter_stack_graphs::parses_on_this_thread() - before, 1);
    assert_eq!(tree.root_node().kind(), "module");
    assert_eq!(tree.root_node().end_byte(), SAMPLE_PYTHON.len());
    assert!(graph.iter_nodes().count() > 2, "the rules must have produced nodes");
}

#[test]
fn disabling_debug_attributes_leaves_the_graph_unchanged() {
    let with_debug = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), SAMPLE_TSG).unwrap();
    let mut without_debug = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), SAMPLE_TSG).unwrap();
    without_debug.set_debug_attributes(false);

    let (expected, _) = build_sample(&with_debug);
    let (actual, _) = build_sample(&without_debug);
    assert_eq!(describe(&actual), describe(&expected));
}

#[test]
fn a_source_with_parse_errors_still_fails_the_build() {
    let language = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), SAMPLE_TSG).unwrap();
    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file("test.py");
    let globals = Variables::new();
    let result = language.build_stack_graph_into_with_tree(&mut graph, file, "def (:\n", &globals, &NoCancellation);
    assert!(result.is_err());
}

#[test]
fn disabling_source_metadata_keeps_the_node_spans() {
    let with_metadata = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), SAMPLE_TSG).unwrap();
    let mut without_metadata = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), SAMPLE_TSG).unwrap();
    without_metadata.set_source_metadata(false);

    let (expected, _) = build_sample(&with_metadata);
    let (actual, _) = build_sample(&without_metadata);
    let spans = |graph: &StackGraph| {
        graph
            .iter_nodes()
            .map(|node| graph.source_info(node).map(|info| info.span.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(spans(&actual), spans(&expected));
    assert!(
        spans(&actual).iter().any(Option::is_some),
        "the sample rules attach source nodes, so some spans exist"
    );
    let defined = actual
        .iter_nodes()
        .filter_map(|node| actual.source_info(node))
        .all(|info| info.containing_line.is_none());
    assert!(defined, "no containing line text is interned when metadata is off");
}
