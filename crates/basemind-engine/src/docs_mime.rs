//! The coarse `format` family of a MIME type — the `format` argument of `docs_search`.
//!
//! It lives here, ungated, because both document lanes apply it: the LanceDB engine
//! (`crate::lance::docs`) and the keyword lane a `slim` core answers with (ADR-0064). One mapping
//! keeps the two lanes' `format` filter the same.

/// The coarse kind of a MIME type, the `format` filter of `docs_search`.
pub fn mime_group(mime: &str) -> &'static str {
    let mime = mime.to_ascii_lowercase();
    let mime = mime.split(';').next().unwrap_or_default().trim();
    if mime == "application/pdf" {
        "pdf"
    } else if mime.contains("markdown") || mime == "text/mdx" || mime == "text/x-rst" || mime.contains("rst") {
        "markdown"
    } else if mime == "text/html" || mime == "application/xhtml+xml" {
        "html"
    } else if mime == "message/rfc822" || mime.contains("outlook") || mime == "application/mbox" {
        "email"
    } else if mime.contains("ipynb") {
        "notebook"
    } else if mime.contains("officedocument")
        || mime.contains("opendocument")
        || mime.contains("msword")
        || mime.contains("ms-excel")
        || mime.contains("ms-powerpoint")
        || mime == "application/rtf"
        || mime == "text/rtf"
    {
        "office"
    } else if mime.starts_with("text/") {
        "text"
    } else {
        "other"
    }
}

/// The values [`mime_group`] returns, which `format` accepts.
pub const MIME_GROUPS: &[&str] = &[
    "pdf", "office", "html", "markdown", "email", "notebook", "text", "other",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mime_type_lands_in_its_group() {
        assert_eq!(mime_group("application/pdf"), "pdf");
        assert_eq!(mime_group("text/markdown; charset=utf-8"), "markdown");
        assert_eq!(mime_group("text/plain"), "text");
        assert_eq!(
            mime_group("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            "office"
        );
        assert_eq!(mime_group("application/octet-stream"), "other");
        assert!(MIME_GROUPS.contains(&mime_group("application/x-ipynb+json")));
    }
}
