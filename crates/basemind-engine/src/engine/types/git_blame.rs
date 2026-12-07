//! Types of the `git_blame` answer: a file or span of rendered hunk rows, and a symbol's.

use serde::{Deserialize, Serialize};

use crate::engine::cursor::Cursor;
use crate::path::RelPath;

/// One blame hunk: a run of lines one commit last changed. Written as a row of
/// [`BlameHunks`], its commit's author, time and summary once per page under `commits`.
#[derive(Debug, Clone, PartialEq)]
pub struct BlameHunkView {
    pub commit_sha: String,
    /// 1-based first line of the hunk in the blamed file.
    pub start_line: u32,
    /// 1-based last line of the hunk, inclusive.
    pub end_line: u32,
    pub author: String,
    pub author_time_unix: i64,
    pub summary: String,
    /// The file the lines came from in that commit, when it is not the blamed path.
    pub source_path: Option<RelPath>,
}

impl BlameHunkView {
    /// The commit's sha as a row names it: [`BLAME_SHA_ABBREV`] hex digits, as in a `git_log` list.
    pub(crate) fn sha(&self) -> &str {
        &self.commit_sha[..self.commit_sha.len().min(BLAME_SHA_ABBREV)]
    }

    /// `"<line>[-<end_line>] <sha>[ <source_path>]"`.
    pub(crate) fn row(&self) -> String {
        let mut row = self.start_line.to_string();
        if self.end_line != self.start_line {
            row.push_str(&format!("-{}", self.end_line));
        }
        row.push(' ');
        row.push_str(self.sha());
        if let Some(source) = &self.source_path {
            row.push(' ');
            row.push_str(&source.to_str_lossy());
        }
        row
    }
}

/// Hex digits of a commit sha in a blame row; the same twelve as a `git_log` list.
const BLAME_SHA_ABBREV: usize = 12;

/// A page of blame hunks, written as two keys of the response: `hunks`, one
/// `"<line>[-<end_line>] <sha>[ <source_path>]"` row per hunk, and `commits`, each sha's `author`,
/// `time` (unix seconds) and `summary` once, left out with no hunk.
#[derive(Debug, Default, PartialEq)]
pub struct BlameHunks(pub Vec<BlameHunkView>);

impl Serialize for BlameHunks {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        #[derive(Serialize, PartialEq)]
        struct Commit<'a> {
            author: &'a str,
            time: i64,
            summary: &'a str,
        }
        struct Commits<'a>(&'a [BlameHunkView]);
        impl Serialize for Commits<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut seen: Vec<&str> = Vec::new();
                let mut map = serializer.serialize_map(None)?;
                for hunk in self.0 {
                    if seen.contains(&hunk.sha()) {
                        continue;
                    }
                    seen.push(hunk.sha());
                    let commit = Commit {
                        author: &hunk.author,
                        time: hunk.author_time_unix,
                        summary: &hunk.summary,
                    };
                    map.serialize_entry(hunk.sha(), &commit)?;
                }
                map.end()
            }
        }
        let rows: Vec<String> = self.0.iter().map(BlameHunkView::row).collect();
        let mut map = serializer.serialize_map(Some(if rows.is_empty() { 1 } else { 2 }))?;
        map.serialize_entry("hunks", &rows)?;
        if !rows.is_empty() {
            map.serialize_entry("commits", &Commits(&self.0))?;
        }
        map.end()
    }
}

/// The wire form of a blame page: `<line>[-<end_line>] <sha>[ <source>]` rows, and the commit each
/// abbreviated sha stands for.
#[derive(Deserialize)]
struct BlameWire {
    #[serde(default)]
    hunks: Vec<String>,
    #[serde(default)]
    commits: std::collections::BTreeMap<String, BlameCommitWire>,
}

#[derive(Deserialize)]
struct BlameCommitWire {
    author: String,
    time: i64,
    summary: String,
}

impl<'de> Deserialize<'de> for BlameHunks {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let wire = BlameWire::deserialize(deserializer)?;
        let mut hunks = Vec::with_capacity(wire.hunks.len());
        for row in &wire.hunks {
            let malformed = || D::Error::custom(format!("a blame row that is not `<line>[-<end>] <sha>`: {row}"));
            let (range, rest) = row.split_once(' ').ok_or_else(malformed)?;
            let (start_line, end_line) = match range.split_once('-') {
                Some((start, end)) => (
                    start.parse().map_err(|_| malformed())?,
                    end.parse().map_err(|_| malformed())?,
                ),
                None => {
                    let line = range.parse().map_err(|_| malformed())?;
                    (line, line)
                }
            };
            let (sha, source) = match rest.split_once(' ') {
                Some((sha, source)) => (sha, Some(source)),
                None => (rest, None),
            };
            let commit = wire.commits.get(sha).ok_or_else(malformed)?;
            hunks.push(BlameHunkView {
                commit_sha: sha.to_string(),
                start_line,
                end_line,
                author: commit.author.clone(),
                author_time_unix: commit.time,
                summary: commit.summary.clone(),
                source_path: source.map(Into::into),
            });
        }
        Ok(Self(hunks))
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct BlameResponse {
    /// `hunks` and `commits` ([`BlameHunks`]).
    #[serde(flatten)]
    #[schemars(skip)]
    pub hunks: BlameHunks,
    /// True when the token budget dropped trailing hunks; `next_cursor` resumes at the first one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// Opaque cursor to pass back on the next call when more hunks are available. Encodes
    /// the last-returned hunk's `end_line` so the next page resumes immediately after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    /// Server-side handler latency in microseconds — the tool body's own execution (git walk /
    /// index lookup + response construction), excluding MCP transport, argument deserialization,
    /// and response serialization. A first call against a cold server also includes lazily
    /// building or loading the git-history index. See [`crate::engine::timing`] for the
    /// full contract.
    #[serde(default)]
    pub elapsed_us: u64,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[non_exhaustive]
pub struct BlameSymbolResponse {
    /// 1-based first line of the symbol, as `code_outline` reports it.
    #[serde(rename = "line")]
    pub line_start: u32,
    /// 1-based last line of the symbol, inclusive.
    #[serde(rename = "end_line")]
    pub line_end: u32,
    /// `hunks` and `commits` ([`BlameHunks`]).
    #[serde(flatten)]
    #[schemars(skip)]
    pub hunks: BlameHunks,
    /// True when the token budget dropped trailing hunks; `next_cursor` resumes at the first one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budgeted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    /// Opaque cursor to pass back on the next call when more hunks are available. Encodes
    /// the last-returned hunk's `end_line` so the next page resumes immediately after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Cursor>,
    /// Server-side handler latency in microseconds — the tool body's own execution (git walk /
    /// index lookup + response construction), excluding MCP transport, argument deserialization,
    /// and response serialization. A first call against a cold server also includes lazily
    /// building or loading the git-history index. See [`crate::engine::timing`] for the
    /// full contract.
    #[serde(default)]
    pub elapsed_us: u64,
}
