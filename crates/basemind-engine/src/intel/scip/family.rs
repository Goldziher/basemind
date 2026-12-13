//! Per-indexer spelling rules for the freshness check (issues #812-#818).
//!
//! [`super::fresh`] compares the text at an occurrence with the last descriptor of its symbol. Some
//! indexers anchor a symbol on source text that does not spell its name: a Ruby `Foo.new` is a
//! reference to `initialize`, a Python `Foo()` to `__init__`, a Scala `Foo(1)` to `apply`, an
//! operator expression to the operator method. Those occurrences are valid, so the check must not
//! count them as a mismatch and drop the document or the use. The indexer is identified by the scheme
//! its symbols carry; an unknown scheme gets no exemption.

/// An indexer whose symbols carry names the source does not always spell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indexer {
    Python,
    Java,
    Clang,
    Dotnet,
    Ruby,
    Dart,
}

/// Kotlin's operator conventions: a use calls the function without writing its name.
const KOTLIN_IMPLICIT: &[&str] = &[
    "invoke",
    "get",
    "set",
    "iterator",
    "hasNext",
    "next",
    "contains",
    "compareTo",
    "equals",
    "plus",
    "minus",
    "times",
    "div",
    "rem",
    "rangeTo",
    "unaryPlus",
    "unaryMinus",
    "not",
    "inc",
    "dec",
    "getValue",
    "setValue",
    "provideDelegate",
];

/// Scala members a use reaches through syntax (`Foo(1)`, `case Foo(x)`, `a(i) = v`).
const SCALA_IMPLICIT: &[&str] = &["apply", "unapply", "unapplySeq", "update"];

impl Indexer {
    /// The indexer that wrote `symbol`, from its scheme; `None` for a local, an unknown scheme or one
    /// (such as `scip-go`) whose symbols are always spelled where they are anchored.
    pub fn of_symbol(symbol: &str) -> Option<Self> {
        match symbol.split(' ').next()? {
            "scip-python" => Some(Self::Python),
            "semanticdb" | "scip-java" => Some(Self::Java),
            "cxx" | "scip-clang" => Some(Self::Clang),
            "scip-dotnet" => Some(Self::Dotnet),
            "scip-ruby" => Some(Self::Ruby),
            "scip-dart" => Some(Self::Dart),
            _ => None,
        }
    }

    /// The toolchain family (`intel::external_index::toolchain::FAMILIES`) this indexer belongs to.
    pub fn family_name(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Java => "java",
            Self::Clang => "clang",
            Self::Dotnet => "dotnet",
            Self::Ruby => "ruby",
            Self::Dart => "dart",
        }
    }

    /// Whether an occurrence of `name` is legitimately written without spelling it. `language` is the
    /// document's `language` field; `definition` tells a definition from a use. A definition is
    /// spelled unless the indexer anchors it on something else (a .NET constructor).
    pub fn leaves_unspelled(self, language: &str, name: &str, definition: bool) -> bool {
        match self {
            Self::Dotnet if name.starts_with('.') => true,
            _ if definition => false,
            Self::Python => name.len() > 4 && name.starts_with("__") && name.ends_with("__"),
            Self::Ruby => name == "initialize",
            Self::Clang => is_cpp_operator(name),
            Self::Dotnet => name.starts_with("op_") || name == "Item",
            Self::Dart => name == "call",
            Self::Java => java_implicit(language, name),
        }
    }
}

/// A C++ operator-function name: `operator` followed by a symbol (`operator+`) or a space and a type
/// (`operator bool`), never by an identifier character (`operators_count`).
fn is_cpp_operator(name: &str) -> bool {
    name.strip_prefix("operator")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| !c.is_alphanumeric() && c != '_')
}

fn java_implicit(language: &str, name: &str) -> bool {
    match language.to_ascii_lowercase().as_str() {
        "kotlin" => KOTLIN_IMPLICIT.contains(&name) || is_component(name),
        "scala" => SCALA_IMPLICIT.contains(&name),
        _ => false,
    }
}

/// Kotlin's destructuring functions `component1`, `component2`, ...
fn is_component(name: &str) -> bool {
    name.strip_prefix("component")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether the text at an occurrence of `symbol` need not spell `name`.
pub fn leaves_unspelled(symbol: &str, language: &str, name: &str, definition: bool) -> bool {
    Indexer::of_symbol(symbol).is_some_and(|indexer| indexer.leaves_unspelled(language, name, definition))
}

#[cfg(test)]
#[path = "family_tests.rs"]
mod tests;
