//! Whether a symbol is a test, read from the attributes, annotations and naming conventions each
//! language uses: Rust `#[test]`, Java `@Test`, C# `[Fact]`, Python `test_*`, Go `TestXxx(t *testing.T)`
//! and a JS/TS definition named as a `describe`/`it`/`test` callback.

use ahash::AHashSet;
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

/// The JavaScript and TypeScript test entry points: a definition passed to one as its callback is a
/// test. `it.only`, `test.skip` and `describe.each([...])(...)` call the same entry point.
const JS_TEST_CALLS: &[&str] = &["describe", "it", "test"];

/// The definitions a JS/TS file passes to a `describe`, `it` or `test` call by name.
///
/// A callback written inline (`it('adds', () => …)`) is an arrow or function expression the outline
/// does not name, so no symbol exists to mark. A callback named by reference (`it('adds', adds)`)
/// points at a definition the outline already holds, and that definition is the test.
#[derive(Default)]
pub(super) struct JsTestCallbacks(AHashSet<String>);

impl JsTestCallbacks {
    /// The callback names of every `describe`/`it`/`test` call in one file. Empty for a language
    /// outside JavaScript and TypeScript, which costs one match and no walk.
    pub(super) fn collect(lang: LangId, root: Node<'_>, source: &[u8]) -> Self {
        let mut names = AHashSet::new();
        if !is_js(lang) {
            return Self(names);
        }
        let mut stack = vec![root];
        let mut cursor = root.walk();
        while let Some(node) = stack.pop() {
            if node.kind() == "call_expression"
                && let Some(name) = callback_name(node, source)
            {
                names.insert(name.to_string());
            }
            stack.extend(node.children(&mut cursor));
        }
        Self(names)
    }

    fn names(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

fn is_js(lang: LangId) -> bool {
    matches!(lang, "javascript" | "typescript" | "tsx")
}

/// The name a `describe`/`it`/`test` call passes as its callback: its last argument, when that is
/// an identifier. A callback written inline names nothing here.
fn callback_name<'s>(call: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    let callee = root_callee(call.child_by_field_name("function")?, source)?;
    if !JS_TEST_CALLS.contains(&callee) {
        return None;
    }
    let arguments = call.child_by_field_name("arguments")?;
    let index = u32::try_from(arguments.named_child_count().checked_sub(1)?).ok()?;
    let last = arguments.named_child(index)?;
    (last.kind() == "identifier")
        .then(|| last.utf8_text(source).ok())
        .flatten()
}

/// The leftmost identifier of a callee: `it`, `it.only`, `describe.each([...])` and
/// `test.concurrent.each([...])(...)` all name their entry point.
fn root_callee<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    match node.kind() {
        "identifier" => node.utf8_text(source).ok(),
        "member_expression" => root_callee(node.child_by_field_name("object")?, source),
        "call_expression" => root_callee(node.child_by_field_name("function")?, source),
        _ => None,
    }
}

/// True when the definition at `node` is a test: marked by an attribute or annotation, named as the
/// language's test runner expects, or a JS/TS function the file passes to a test call by name.
pub(super) fn is_test(
    lang: LangId,
    node: Node<'_>,
    source: &[u8],
    name: &str,
    kind: SymbolKind,
    signature: &str,
    js_callbacks: &JsTestCallbacks,
) -> bool {
    has_marker(node, source)
        || named_as_test(lang, name, kind, signature)
        || (is_js(lang) && is_callable(kind) && js_callbacks.names(name))
}

fn is_callable(kind: SymbolKind) -> bool {
    matches!(kind, SymbolKind::Function | SymbolKind::Method)
}

fn named_as_test(lang: LangId, name: &str, kind: SymbolKind, signature: &str) -> bool {
    let callable = is_callable(kind);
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
