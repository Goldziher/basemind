//! MCP resources (`resources/list`, `resources/templates/list`, `resources/read`).
//!
//! A deliberately small surface that re-exposes existing tool output as addressable, on-demand
//! content. Nothing here is part of the always-loaded prompt: clients list resources lazily, so the
//! cost to a session that never touches them is zero. Every read runs the body of the matching
//! tool, so a resource body is byte-for-byte the tool result, in the tool's text encoding (ADR-0053):
//! TOON for an outline, compact JSON for the others.
//!
//! | URI                          | Backing tool call             |
//! |------------------------------|-------------------------------|
//! | `basemind://status`          | `index_status`                |
//! | `basemind://outline/{path}`  | `code_outline`                |
//! | `basemind://memory/{key}`    | `memory_search` with `key`    |
//!
//! `{path}` is repo-relative and validated before it reaches the index (no absolute paths, `..`,
//! backslashes, NUL, empty segments); the downstream code-only/document-tier policy still applies,
//! so an outline of a non-code file errors "not indexed". `resources/subscribe` is intentionally not
//! implemented: the status payload changes with every scan, but a correct implementation needs a
//! per-peer subscription registry and a scan-completion hook on every writer path.

use rmcp::ErrorData as McpError;
use rmcp::model::{
    CacheScope, CallToolResult, ContentBlock, ListResourceTemplatesResult, ListResourcesResult, ReadResourceResult,
    Resource, ResourceContents, ResourceTemplate,
};
use serde_json::{Value, json};

use super::BasemindServer;
use super::admission::WorkClass;
use super::echo::bounded;
use super::tool_contract::{redaction_for, scrub};
use crate::engine::EngineError;
use crate::engine::error_kind::ErrorKind;
use super::server_handler::LIST_CACHE_TTL_MS;

const SCHEME: &str = "basemind://";
const URI_STATUS: &str = "basemind://status";
const TEMPLATE_OUTLINE: &str = "basemind://outline/{path}";
const TEMPLATE_MEMORY: &str = "basemind://memory/{key}";
/// The longest `resources/read` URI accepted. A repo path is far shorter; a longer one is not a
/// resource and is refused before it is decoded or echoed.
const MAX_URI_BYTES: usize = 4096;
const MIME_JSON: &str = "application/json";
/// The media type the TOON specification registers.
const MIME_TOON: &str = "text/toon";

/// A parsed `basemind://` resource URI.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ResourceUri {
    Status,
    Outline(String),
    Memory(String),
}

/// Parse and validate a resource URI. The error string is client-facing.
pub(super) fn parse_uri(uri: &str) -> Result<ResourceUri, String> {
    if uri.len() > MAX_URI_BYTES {
        return Err(format!(
            "resource URI {:?} is {} bytes; at most {MAX_URI_BYTES} are accepted",
            bounded(uri),
            uri.len()
        ));
    }
    let rest = uri.strip_prefix(SCHEME).ok_or_else(|| {
        format!(
            "unsupported resource URI {:?}: expected the basemind:// scheme",
            bounded(uri)
        )
    })?;
    if rest.contains(['?', '#']) {
        return Err(format!(
            "resource URI {:?} must not carry a query or fragment",
            bounded(uri)
        ));
    }
    if rest == "status" {
        return Ok(ResourceUri::Status);
    }
    if let Some(encoded) = rest.strip_prefix("outline/") {
        return Ok(ResourceUri::Outline(validate_rel_path(&percent_decode(encoded)?)?));
    }
    if let Some(encoded) = rest.strip_prefix("memory/") {
        let key = percent_decode(encoded)?;
        if key.is_empty() || key.contains('\0') {
            return Err("memory resource key must be non-empty and free of NUL".to_string());
        }
        return Ok(ResourceUri::Memory(key));
    }
    Err(format!("unknown resource {:?}", bounded(uri)))
}

/// Reject anything that is not a plain repo-relative forward-slash path.
fn validate_rel_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("outline resource path is empty".to_string());
    }
    if path.contains(['\0', '\\']) {
        return Err(format!("path {:?} contains a NUL or backslash", bounded(path)));
    }
    if path.starts_with('/') || path.as_bytes().get(1) == Some(&b':') {
        return Err(format!("path {:?} must be repo-relative, not absolute", bounded(path)));
    }
    if path.split('/').any(|segment| matches!(segment, "" | "." | "..")) {
        return Err(format!("path {:?} has an empty, `.` or `..` segment", bounded(path)));
    }
    Ok(path.to_string())
}

/// Decode `%XX` escapes (UTF-8 only). Done before validation so `%2e%2e` cannot smuggle a `..`.
fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = input
                .get(index + 1..index + 3)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| format!("invalid percent-escape in {:?}", bounded(input)))?;
            out.push(hex);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("resource URI {:?} is not valid UTF-8 once decoded", bounded(input)))
}

/// Percent-encode a repo path for use in an `outline` URI (unreserved chars and `/` pass through).
#[cfg(test)]
pub(super) fn outline_uri(path: &str) -> String {
    let mut uri = String::from("basemind://outline/");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// The JSON-RPC error a failed read reports, in the code its kind stands for (unmarked: internal).
fn failure(kind: Option<ErrorKind>, message: String) -> McpError {
    let error = match kind {
        Some(ErrorKind::InvalidArgument) => EngineError::invalid_argument(message),
        Some(ErrorKind::Unavailable) => EngineError::unavailable(message),
        Some(ErrorKind::IndexUnavailable) => EngineError::index_unavailable(message),
        Some(ErrorKind::Busy) => EngineError::busy(message),
        Some(ErrorKind::Cancelled) => EngineError::Cancelled,
        Some(ErrorKind::Internal) | None => EngineError::internal(message),
    };
    crate::dispatch::mcp_error(error)
}

/// First text block of a tool result, or an error when the tool reported one.
fn tool_text(result: CallToolResult, uri: &str) -> Result<String, McpError> {
    let text = result.content.iter().find_map(|block| match block {
        ContentBlock::Text(text) => Some(text.text.clone()),
        _ => None,
    });
    if result.is_error == Some(true) {
        let message = text.unwrap_or_else(|| format!("reading {} failed", bounded(uri)));
        return Err(failure(ErrorKind::marked(result.structured_content.as_ref()), message));
    }
    text.ok_or_else(|| McpError::internal_error(format!("{uri}: tool returned no text content"), None))
}

pub(super) fn static_resources() -> Vec<Resource> {
    vec![
        Resource::new(URI_STATUS, "status")
            .with_title("Index status")
            .with_description("Index health: file counts, languages, lifecycle flags. Same as the index_status tool.")
            .with_mime_type(MIME_JSON),
    ]
}

pub(super) fn resource_templates() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate::new(TEMPLATE_OUTLINE, "file-outline")
            .with_title("File outline")
            .with_description(
                "Symbols and imports of one indexed code file (repo-relative path). Same as the code_outline tool.",
            )
            .with_mime_type(MIME_TOON),
        ResourceTemplate::new(TEMPLATE_MEMORY, "memory-entry")
            .with_title("Memory entry")
            .with_description("One shared memory note by key. Same as memory_search with a key.")
            .with_mime_type(MIME_JSON),
    ]
}

impl BasemindServer {
    pub(super) fn list_resources_result(&self) -> ListResourcesResult {
        ListResourcesResult::with_all_items(static_resources())
            .with_ttl_ms(LIST_CACHE_TTL_MS)
            .with_cache_scope(CacheScope::Public)
    }

    pub(super) fn list_resource_templates_result(&self) -> ListResourceTemplatesResult {
        ListResourceTemplatesResult::with_all_items(resource_templates())
            .with_ttl_ms(LIST_CACHE_TTL_MS)
            .with_cache_scope(CacheScope::Public)
    }

    /// `resources/read`: parse the URI, then run the body of the equivalent tool.
    pub(super) async fn read_resource_uri(&self, uri: &str) -> Result<ReadResourceResult, McpError> {
        self.read_resource_unredacted(uri)
            .await
            .map_err(|error| scrub(&redaction_for(&self.state.shared.root), error))
    }

    /// [`Self::read_resource_uri`] before its failures are redacted of host paths.
    async fn read_resource_unredacted(&self, uri: &str) -> Result<ReadResourceResult, McpError> {
        let parsed = parse_uri(uri)
            .map_err(|message| McpError::invalid_params(message, Some(json!({ "uri": bounded(uri) }))))?;
        let _admission = self
            .heavy_admission
            .admit(WorkClass::Control)
            .await
            .map_err(McpError::from)?;
        // ~keep No map wait: status, an outline and a note read the store, as their tools do.
        let state = &self.state;
        let (result, mime) = match parsed {
            ResourceUri::Status => {
                let params = super::types_tools::IndexStatusParams {};
                let result =
                    super::adapter::mirror(&state.shared, params, crate::engine::Workspace::index_status).await?;
                (result, MIME_JSON)
            }
            ResourceUri::Outline(path) => {
                let params: super::types_tools::CodeOutlineParams = from_args(json!({ "path": path }))?;
                let result =
                    super::adapter::mirror(&state.shared, params, crate::engine::Workspace::code_outline).await?;
                (result, MIME_TOON)
            }
            ResourceUri::Memory(key) => {
                let params: super::types_tools::MemorySearchToolParams = from_args(json!({ "key": key }))?;
                let result =
                    super::adapter::mirror(&state.shared, params, crate::engine::Workspace::memory_search).await?;
                let missing = result
                    .structured_content
                    .as_ref()
                    .and_then(|body| body.get("found"))
                    .is_some_and(|found| found == &serde_json::Value::Bool(false));
                let text = tool_text(result, uri)?;
                if missing {
                    return Err(McpError::resource_not_found(
                        format!("no memory entry {:?}", bounded(&key)),
                        Some(json!({ "uri": bounded(uri) })),
                    ));
                }
                return Ok(contents(uri, text, MIME_JSON));
            }
        };
        Ok(contents(uri, tool_text(result, uri)?, mime))
    }

    /// Completion for resource-template arguments: `outline`'s `path` completes against indexed paths.
    pub(super) fn complete_resource_argument(&self, template_uri: &str, argument: &str, value: &str) -> Vec<String> {
        match (template_uri, argument) {
            (TEMPLATE_OUTLINE, "path") => self.complete_file_paths(value),
            _ => Vec::new(),
        }
    }
}

fn contents(uri: &str, text: String, mime: &str) -> ReadResourceResult {
    ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime)])
}

fn from_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, McpError> {
    serde_json::from_value(args).map_err(|e| McpError::invalid_params(format!("resource params: {}", bounded(&e.to_string())), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed_result(kind: ErrorKind) -> CallToolResult {
        super::super::tool_contract::tool_error(kind, "it failed")
    }

    /// A failed mirrored read keeps the kind its tool result carried instead of reading as a bad URI.
    #[test]
    fn a_failed_read_keeps_the_kind_of_its_tool_result() {
        use rmcp::model::ErrorCode;

        let cases = [
            (ErrorKind::InvalidArgument, ErrorCode::INVALID_PARAMS),
            (ErrorKind::Unavailable, ErrorCode::INVALID_REQUEST),
            (ErrorKind::IndexUnavailable, ErrorCode::INVALID_REQUEST),
            (ErrorKind::Busy, ErrorCode::INVALID_REQUEST),
            (ErrorKind::Internal, ErrorCode::INTERNAL_ERROR),
        ];
        for (kind, code) in cases {
            let error = tool_text(failed_result(kind), "basemind://status").expect_err("a failure");
            assert_eq!(error.code, code, "{}", kind.code());
            assert_eq!(super::super::tool_contract::kind_of(&error), kind, "{}", kind.code());
        }
    }

    /// Params that do not parse come from the caller's URI, so they are the caller's to fix.
    #[test]
    fn unparsable_resource_params_are_invalid_params() {
        let error = from_args::<super::super::types_tools::CodeOutlineParams>(json!({ "path": 5 }))
            .err()
            .expect("a number is not a path");
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    }

    #[test]
    fn parses_static_and_templated_uris() {
        assert_eq!(parse_uri("basemind://status"), Ok(ResourceUri::Status));
        assert!(
            parse_uri("basemind://repo/map").is_err(),
            "the repo map resource is gone"
        );
        assert_eq!(
            parse_uri("basemind://outline/src/a%20b.rs"),
            Ok(ResourceUri::Outline("src/a b.rs".to_string()))
        );
        assert_eq!(
            parse_uri("basemind://memory/skill/x"),
            Ok(ResourceUri::Memory("skill/x".to_string()))
        );
    }

    #[test]
    fn outline_uri_round_trips() {
        let uri = outline_uri("src/weird name#1.rs");
        assert_eq!(
            parse_uri(&uri),
            Ok(ResourceUri::Outline("src/weird name#1.rs".to_string()))
        );
    }

    #[test]
    fn rejects_traversal_and_malformed_paths() {
        for bad in [
            "basemind://outline/",
            "basemind://outline/../etc/passwd",
            "basemind://outline/a/../b.rs",
            "basemind://outline/%2e%2e/secret",
            "basemind://outline/%2E%2E%2Fsecret",
            "basemind://outline//etc/passwd",
            "basemind://outline/%2Fetc/passwd",
            "basemind://outline/a//b.rs",
            "basemind://outline/./a.rs",
            "basemind://outline/a%5Cb.rs",
            "basemind://outline/a%00b.rs",
            "basemind://outline/C:/x.rs",
            "basemind://outline/a.rs?x=1",
            "basemind://outline/%zz",
            "basemind://outline/%ff",
            "basemind://memory/",
            "basemind://nope",
            "file:///etc/passwd",
        ] {
            assert!(parse_uri(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn a_hostile_uri_is_refused_with_a_bounded_echo() {
        let long = format!("basemind://outline/{}", "a".repeat(1_000_000));
        let mid = format!("basemind://outline/{}", "é/".repeat(10_000));
        let escapes = format!("basemind://outline/{}", "%zz".repeat(1300));
        let traversal = format!("basemind://outline/{}/../x", "d/".repeat(1000));
        let scheme = "z".repeat(1_000_000);
        let query = format!("basemind://outline/a?{}", "q".repeat(1_000_000));
        for uri in [long, mid, escapes, traversal, scheme, query] {
            let message = parse_uri(&uri).expect_err("refused");
            assert!(
                message.len() < 1_000,
                "{} bytes for a {} byte URI",
                message.len(),
                uri.len()
            );
        }
        let accepted = format!("basemind://outline/{}", "a/".repeat(100) + "b.rs");
        assert!(parse_uri(&accepted).is_ok());
    }

    #[test]
    fn a_uri_at_the_length_cap_parses_and_one_past_it_does_not() {
        let at_cap = format!(
            "basemind://memory/{}",
            "k".repeat(MAX_URI_BYTES - "basemind://memory/".len())
        );
        assert!(parse_uri(&at_cap).is_ok());
        assert!(
            parse_uri(&format!("{at_cap}k"))
                .expect_err("one byte over")
                .contains("at most 4096")
        );
    }

    #[test]
    fn advertised_templates_and_resources_parse() {
        for resource in static_resources() {
            assert!(parse_uri(&resource.uri).is_ok(), "{}", resource.uri);
        }
        assert_eq!(resource_templates().len(), 2);
    }
}
