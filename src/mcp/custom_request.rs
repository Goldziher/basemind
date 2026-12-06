//! Requests rmcp could not type: a standard method whose params did not parse arrives as a custom
//! request, which the trait's default answers `-32601 Method not found`. The method exists, so the
//! answer is `-32602 Invalid params` naming what was wrong; a method no MCP version defines keeps
//! `-32601`.

use rmcp::ErrorData as McpError;
use rmcp::model::{
    CallToolRequestParams, CompleteRequestParams, ErrorCode, GetPromptRequestParams, PaginatedRequestParams,
    ReadResourceRequestParams,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// The error a request of `method` with `params` deserves when rmcp handed it over untyped.
pub(super) fn untyped_request_error(method: &str, params: Option<&Value>) -> McpError {
    let parsed = match method {
        "tools/call" => check::<CallToolRequestParams>(params, true),
        "prompts/get" => check::<GetPromptRequestParams>(params, true),
        "resources/read" => check::<ReadResourceRequestParams>(params, false),
        "completion/complete" => check::<CompleteRequestParams>(params, false),
        "tools/list" | "prompts/list" | "resources/list" | "resources/templates/list" => {
            check::<PaginatedRequestParams>(params, false)
        }
        _ => return McpError::new(ErrorCode::METHOD_NOT_FOUND, method.to_string(), None),
    };
    let problem = match parsed {
        Err(problem) => problem,
        // The params parse, so the request was untyped for another reason; the method is still known.
        Ok(()) => "the params are not valid for this method".to_string(),
    };
    McpError::invalid_params(format!("`{method}`: {problem}"), None)
}

/// Why `params` is not a `T`, naming the field. `has_arguments` is set for a method whose params
/// carry an `arguments` object, which serde's own message does not name.
fn check<T: DeserializeOwned>(params: Option<&Value>, has_arguments: bool) -> Result<(), String> {
    let empty = Value::Object(Map::new());
    let params = params.unwrap_or(&empty);
    let Some(object) = params.as_object() else {
        return Err("`params` must be an object".to_string());
    };
    if has_arguments && object.get("arguments").is_some_and(|arguments| !arguments.is_object()) {
        return Err("`arguments` must be an object".to_string());
    }
    serde_json::from_value::<T>(params.clone())
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use rmcp::model::ErrorCode;
    use serde_json::{Value, json};

    use super::untyped_request_error;

    /// A `tools/call` whose params do not parse is `-32602` naming the field, never `-32601`.
    #[test]
    fn tools_call_with_malformed_params_is_invalid_params() {
        for (params, named) in [
            (json!({"arguments": {}}), "`name`"),
            (json!({"name": "code_symbols", "arguments": [1]}), "`arguments` must be an object"),
            (json!({"name": "code_symbols", "arguments": "x"}), "`arguments` must be an object"),
            (json!([1]), "`params` must be an object"),
        ] {
            let error = untyped_request_error("tools/call", Some(&params));
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{params}: {error:?}");
            assert!(error.message.contains(named), "{params}: {error:?}");
        }
        let missing = untyped_request_error("tools/call", None);
        assert_eq!(missing.code, ErrorCode::INVALID_PARAMS, "{missing:?}");
        assert!(missing.message.contains("`name`"), "{missing:?}");
    }

    /// The other standard methods answer `-32602` too.
    #[test]
    fn every_standard_method_with_bad_params_is_invalid_params() {
        for method in [
            "prompts/get",
            "resources/read",
            "completion/complete",
            "tools/list",
            "resources/list",
        ] {
            let error = untyped_request_error(method, Some(&Value::String("x".into())));
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{method}: {error:?}");
        }
    }

    /// A method MCP does not define is still `-32601`, naming the method.
    #[test]
    fn an_unknown_method_is_still_method_not_found() {
        let error = untyped_request_error("tools/frobnicate", Some(&json!({})));
        assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND);
        assert_eq!(error.message, "tools/frobnicate");
    }
}
