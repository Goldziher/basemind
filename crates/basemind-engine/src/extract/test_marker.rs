//! Whether a symbol is a test, read from the attributes, annotations and naming conventions each
//! language uses: Rust `#[test]`, Java `@Test`, C# `[Fact]`, Python `test_*` and Go `TestXxx(t *testing.T)`.

use tree_sitter::Node;

use super::SymbolKind;
use crate::lang::LangId;

/// Attribute and annotation names (last path segment, lower case) that mark a test.
const TEST_ATTRIBUTES: &[&str] = &[
    "test",
    "rstest",
    "fact",
    "theory",
    "testcase",
    "testmethod",
    "datatestmethod",
    "parameterizedtest",
    "repeatedtest",
    "testfactory",
    "testtemplate",
];

/// Node kinds of an attribute or annotation written before or inside a definition.
const ATTRIBUTE_KINDS: &[&str] = &["attribute_item", "attribute_list", "marker_annotation", "annotation"];

/// True when the definition at `node` is a test: marked by an attribute or annotation, or named as the
/// language's test runner expects.
pub(super) fn is_test(
    lang: LangId,
    node: Node<'_>,
    source: &[u8],
    name: &str,
    kind: SymbolKind,
    signature: &str,
) -> bool {
    has_marker(node, source) || named_as_test(lang, name, kind, signature)
}

fn named_as_test(lang: LangId, name: &str, kind: SymbolKind, signature: &str) -> bool {
    let callable = matches!(kind, SymbolKind::Function | SymbolKind::Method);
    match lang {
        "python" => (callable && name.starts_with("test")) || (kind == SymbolKind::Class && name.starts_with("Test")),
        "go" => {
            callable
                && signature.contains("testing.T")
                && name
                    .strip_prefix("Test")
                    .is_some_and(|rest| !rest.starts_with(char::is_lowercase))
        }
        _ => false,
    }
}

fn has_marker(node: Node<'_>, source: &[u8]) -> bool {
    let mut texts: Vec<&str> = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if ATTRIBUTE_KINDS.contains(&child.kind()) {
            push_text(child, source, &mut texts);
        } else if child.kind() == "modifiers" {
            let mut inner = child.walk();
            for annotation in child.children(&mut inner) {
                if ATTRIBUTE_KINDS.contains(&annotation.kind()) {
                    push_text(annotation, source, &mut texts);
                }
            }
        }
    }
    if let Some(attributes) = node.child_by_field_name("attributes") {
        push_attribute_nodes(attributes, source, &mut texts);
    }
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous.filter(|sibling| sibling.kind() == "attribute_item" || sibling.is_extra()) {
        if sibling.kind() == "attribute_item" {
            push_text(sibling, source, &mut texts);
        }
        previous = sibling.prev_sibling();
    }
    texts.iter().any(|text| marks_test(text))
}

/// Push every attribute below `node`, or `node` itself when it is one: a grammar that groups a
/// definition's attributes under an `attributes` field wraps them in a container of its own.
fn push_attribute_nodes<'a>(node: Node<'_>, source: &'a [u8], out: &mut Vec<&'a str>) {
    if ATTRIBUTE_KINDS.contains(&node.kind()) {
        push_text(node, source, out);
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        push_attribute_nodes(child, source, out);
    }
}

fn push_text<'a>(node: Node<'_>, source: &'a [u8], out: &mut Vec<&'a str>) {
    if let Ok(text) = node.utf8_text(source) {
        out.push(text);
    }
}

/// True when one attribute or annotation text names a test attribute. A C# list (`[Fact, Trait("a")]`)
/// and a path (`tokio::test`, `org.junit.Test`) are read by their members and last segments.
fn marks_test(text: &str) -> bool {
    let inner = text
        .trim()
        .trim_start_matches("#[")
        .trim_start_matches(['@', '['])
        .trim_end_matches(']');
    inner.split(',').any(|member| {
        let name = member.split('(').next().unwrap_or_default().trim();
        let last = name.rsplit(['.', ':']).next().unwrap_or_default();
        TEST_ATTRIBUTES.contains(&last.to_ascii_lowercase().as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::marks_test;

    #[test]
    fn attribute_texts_are_matched_by_their_last_path_segment() {
        let cases = [
            ("#[test]", true),
            ("#[tokio::test(flavor = \"multi_thread\")]", true),
            ("@Test", true),
            ("@org.junit.Test", true),
            ("@ParameterizedTest(name = \"x\")", true),
            ("[Fact]", true),
            ("[Theory, InlineData(1)]", true),
            ("#[cfg(test)]", false),
            ("#[derive(Debug)]", false),
            ("@Override", false),
            ("[Serializable]", false),
        ];
        for (text, want) in cases {
            assert_eq!(marks_test(text), want, "{text}");
        }
    }
}
