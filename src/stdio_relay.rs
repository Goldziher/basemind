//! Protocol-aware stdio relay that can replace a failed daemon connection without closing the
//! MCP host's stdin/stdout pipes.

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};

const BACKEND_RESTARTED_CODE: i64 = -32001;
/// JSON-RPC code answering a request while no backend can be reached; the message says why.
const BACKEND_UNAVAILABLE_CODE: i64 = -32003;
const INITIAL_RECONNECT_DELAY: Duration = Duration::from_millis(250);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(5);
/// Cap on the back-off while something outside this process keeps the backend away.
const MAX_BLOCKED_RECONNECT_DELAY: Duration = Duration::from_secs(60);
/// How long the relay keeps answering the host after a fatal reconnect failure, so a request
/// already on its way gets the reason rather than a closed pipe.
const FATAL_ANSWER_WINDOW: Duration = Duration::from_secs(1);
/// How long a host that has sent nothing yet is given to send its first request after a fatal
/// failure. A session that cannot start still owes `initialize` the reason.
const FATAL_FIRST_REQUEST_WINDOW: Duration = Duration::from_secs(10);
/// How long a host frame waits for a backend that is not there. It runs from the moment the oldest
/// one began to wait, whether it arrived with no backend connected or was in flight when the
/// backend went. Until it ends everything waiting is kept and goes through if a backend arrives.
/// Past it the relay answers the host itself while the retries go on: `initialize` from this
/// binary, so the session starts, and a request only a backend can serve with the reason. A
/// connection attempt in flight extends the wait to [`ATTEMPT_HOLD_LIMIT`].
const HOLD_WINDOW: Duration = Duration::from_secs(10);
/// How long what is waiting is kept on one connection attempt that has neither failed nor
/// succeeded, when that is later than its [`HOLD_WINDOW`]. An attempt takes long by design: a
/// takeover waits up to 27 s for an older daemon to go, a spawned daemon gets 30 s to come up, and
/// the relay handshake then opens the workspace.
const ATTEMPT_HOLD_LIMIT: Duration = Duration::from_secs(90);
/// The reason given when the window ends before any connection attempt has failed.
const NOT_REACHED_YET: &str = "the basemind daemon has not become reachable yet; still trying";
/// Failed attempts in a row after which a restarting backend is reported at warn, and how often
/// after that.
const TRANSIENT_WARN_AFTER: u32 = 4;
const TRANSIENT_WARN_EVERY: u32 = 12;
/// The least time between two reconnect attempts that ask an older daemon to stop.
const STOP_REQUEST_INTERVAL: Duration = Duration::from_secs(60);

/// What a failed reconnect means for the relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReconnectFailure {
    /// The backend is restarting; retry soon.
    Transient,
    /// Something outside this process must change first, such as an older daemon that will not
    /// stop. Retried with a long back-off; once [`HOLD_WINDOW`] has passed, the host is answered
    /// with the reason meanwhile.
    Blocked,
    /// No retry can succeed. The relay answers what is pending with the reason and ends.
    Fatal,
}

/// An error a reconnect attempt can fail with.
pub(crate) trait ReconnectError: std::fmt::Display {
    /// How the relay should treat this failure.
    fn failure(&self) -> ReconnectFailure {
        ReconnectFailure::Transient
    }

    /// The text given to the host and the log.
    fn reason(&self) -> String {
        self.to_string()
    }
}

impl ReconnectError for &str {}

impl ReconnectError for anyhow::Error {
    fn failure(&self) -> ReconnectFailure {
        use crate::relay_refusal::RelayRefusal;
        use basemind::comms::singleton::SingletonError;
        if let Some(refusal) = self.chain().find_map(|cause| cause.downcast_ref::<RelayRefusal>()) {
            return refusal.failure();
        }
        match self.chain().find_map(|cause| cause.downcast_ref::<SingletonError>()) {
            // Nothing a retry does changes the installed version, the path or the platform.
            Some(
                SingletonError::NewerDaemon { .. } | SingletonError::NoDataDir | SingletonError::DaemonBinaryRefused(_),
            ) => ReconnectFailure::Fatal,
            #[cfg(unix)]
            Some(SingletonError::SocketPathTooLong { .. }) => ReconnectFailure::Fatal,
            // These clear when a daemon stops, exits or is started by whoever owns that.
            Some(
                SingletonError::BusyPredecessor { .. }
                | SingletonError::StalePredecessor { .. }
                | SingletonError::TooManyDaemons { .. }
                | SingletonError::AutospawnDisabled { .. },
            ) => ReconnectFailure::Blocked,
            _ => ReconnectFailure::Transient,
        }
    }

    fn reason(&self) -> String {
        format!("{self:#}")
    }
}

/// Decides which reconnect attempts may ask an older daemon to stop: any until one has sent
/// `Stop`, and then one per [`STOP_REQUEST_INTERVAL`], so a daemon that declined is not sent `Stop`
/// on every retry. Only a `Stop` that was sent counts; an attempt that found nothing to ask does
/// not use up the interval.
#[derive(Debug, Default)]
pub(crate) struct StopPacing {
    last_asked: Option<std::time::Instant>,
}

impl StopPacing {
    /// Whether the attempt starting now may ask.
    pub(crate) fn may_ask(&self) -> bool {
        self.may_ask_at(std::time::Instant::now())
    }

    /// Record that an attempt sent `Stop` just now.
    pub(crate) fn asked(&mut self) {
        self.asked_at(std::time::Instant::now());
    }

    fn may_ask_at(&self, now: std::time::Instant) -> bool {
        self.last_asked
            .is_none_or(|asked| now.duration_since(asked) >= STOP_REQUEST_INTERVAL)
    }

    fn asked_at(&mut self, now: std::time::Instant) {
        self.last_asked = Some(now);
    }
}
const REPLAY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_JSON_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Cap on a host line: the daemon's rmcp transport accepts lines up to 16 MiB
/// (`DEFAULT_MAX_LINE_LENGTH`), so the relay accepts the same. The terminating newline counts.
pub(crate) const MAX_CLIENT_LINE_BYTES: usize = 16 * 1024 * 1024;
/// How much of an over-cap line is kept to read its JSON-RPC `id` from.
const MALFORMED_PREFIX_BYTES: usize = 8 * 1024;

/// One line from the host. A line the relay cannot forward is answered locally and the session
/// continues: invalid UTF-8 or non-JSON is a JSON-RPC parse error, and a line past the relay's
/// limit is an invalid request (with the `id` its prefix carries, when it can be read).
#[derive(Debug)]
pub(super) enum ClientLine {
    /// Valid JSON, still to be forwarded.
    Text(String),
    /// Not UTF-8, or not JSON: `-32700`.
    ParseError,
    /// Past [`MAX_CLIENT_LINE_BYTES`]: `-32600`, with the id from the prefix or `null`.
    InvalidRequest { id: Value },
}

/// Reads host lines by bytes rather than `lines()`, which turns one invalid byte into an I/O error
/// that would end the session, and which buffers an over-cap line without bound.
///
/// The in-progress line lives on the struct, not in `next_line`'s locals, because every caller
/// polls it inside `tokio::select!`: a branch that wins drops the future, and a line partly read
/// into dropped locals would lose its bytes (and the request id in them). Resuming the same call
/// continues the same line.
pub(super) struct ClientLines<R> {
    inner: BufReader<R>,
    line: Vec<u8>,
    prefix: Vec<u8>,
    oversized: bool,
}

impl<R: AsyncRead + Unpin> ClientLines<R> {
    pub(super) fn new(input: R) -> Self {
        Self {
            inner: BufReader::new(input),
            line: Vec::new(),
            prefix: Vec::new(),
            oversized: false,
        }
    }

    pub(super) async fn next_line(&mut self) -> io::Result<Option<ClientLine>> {
        loop {
            let available = self.inner.fill_buf().await?;
            if available.is_empty() {
                if self.line.is_empty() && self.prefix.is_empty() && !self.oversized {
                    return Ok(None);
                }
                return Ok(Some(self.take_line()));
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let take = newline.map_or(available.len(), |at| at + 1);
            if self.oversized {
                let room = MALFORMED_PREFIX_BYTES.saturating_sub(self.prefix.len());
                self.prefix.extend_from_slice(&available[..take.min(room)]);
            } else {
                let room = MAX_CLIENT_LINE_BYTES + 1 - self.line.len();
                self.line.extend_from_slice(&available[..take.min(room)]);
                if self.line.len() > MAX_CLIENT_LINE_BYTES {
                    self.oversized = true;
                    self.prefix = self.line[..self.line.len().min(MALFORMED_PREFIX_BYTES)].to_vec();
                    self.line.clear();
                }
            }
            self.inner.consume(take);
            if newline.is_some() {
                return Ok(Some(self.take_line()));
            }
        }
    }

    fn take_line(&mut self) -> ClientLine {
        let line = std::mem::take(&mut self.line);
        let prefix = std::mem::take(&mut self.prefix);
        let oversized = std::mem::replace(&mut self.oversized, false);
        classify_client_line(line, prefix, oversized)
    }
}

fn classify_client_line(mut line: Vec<u8>, prefix: Vec<u8>, oversized: bool) -> ClientLine {
    if oversized {
        return ClientLine::InvalidRequest {
            id: id_from_prefix(&prefix),
        };
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    match String::from_utf8(line) {
        Ok(text) if serde_json::from_str::<Value>(&text).is_ok() => ClientLine::Text(text),
        _ => ClientLine::ParseError,
    }
}

/// The `id` of a request cut before its end, or `null`. The prefix is not valid JSON, so walk its
/// top level: `"id"` nested inside `params`/`arguments` is not the request's id, and a line with no
/// top-level `method` (a response the client sent) has no request to name.
fn id_from_prefix(prefix: &[u8]) -> Value {
    let (id, has_method) = top_level_id_and_method(prefix);
    if has_method { id } else { Value::Null }
}

fn top_level_id_and_method(prefix: &[u8]) -> (Value, bool) {
    let mut id = Value::Null;
    let mut method = false;
    let mut depth = 0i32;
    let mut i = 0;
    while i < prefix.len() {
        match prefix[i] {
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                i += 1;
            }
            b'"' => {
                // A string is opaque at every depth: a `}` or `[` inside one must not move the
                // depth, or the top-level `id` after it would be missed.
                let Some(end) = string_end(prefix, i) else {
                    break;
                };
                if depth == 1 {
                    let key = &prefix[i + 1..end - 1];
                    let mut at = end;
                    while prefix.get(at).is_some_and(u8::is_ascii_whitespace) {
                        at += 1;
                    }
                    if prefix.get(at) == Some(&b':') {
                        at += 1;
                        while prefix.get(at).is_some_and(u8::is_ascii_whitespace) {
                            at += 1;
                        }
                        if key == b"method" {
                            method = true;
                        } else if key == b"id"
                            && let Some((value, after)) = value_at(prefix, at)
                        {
                            id = value;
                            i = after;
                            continue;
                        }
                    }
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    (id, method)
}

/// The index just past the closing quote of the JSON string that starts at `start`.
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// A JSON value at `at`, and the index after it, from a prefix that may cut the value short.
fn value_at(bytes: &[u8], at: usize) -> Option<(Value, usize)> {
    if bytes.get(at) == Some(&b'"') {
        let end = string_end(bytes, at)?;
        let value = serde_json::from_slice::<Value>(&bytes[at..end]).ok()?;
        return Some((value, end));
    }
    let end = bytes[at..]
        .iter()
        .position(|byte| matches!(byte, b',' | b'}' | b']') || byte.is_ascii_whitespace())?;
    let value = serde_json::from_slice::<Value>(&bytes[at..at + end]).ok()?;
    Some((value, at + end))
}

/// The JSON-RPC answer to a line the relay refuses to forward.
pub(super) fn malformed_line_error(line: &ClientLine) -> String {
    let (code, message, id) = match line {
        ClientLine::Text(_) => return String::new(),
        ClientLine::ParseError => (-32700, "Parse error", Value::Null),
        ClientLine::InvalidRequest { id } => (-32600, "Invalid Request", id.clone()),
    };
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
    .to_string()
}
/// JSON-RPC code answering a request the backend never replied to within the relay deadline.
const BACKEND_TIMEOUT_CODE: i64 = -32002;
/// Env var overriding the per-request deadline, in seconds. `0` disables it.
pub(crate) const REQUEST_TIMEOUT_ENV: &str = "BASEMIND_RELAY_REQUEST_TIMEOUT_SECS";
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 180;
/// Cap on remembered abandoned request ids (late replies to these are dropped).
const ABANDONED_CAP: usize = 1_024;

/// JSON-RPC methods that only read, so re-sending them on a new backend is harmless.
const REPLAYABLE_METHODS: &[&str] = &[
    "ping",
    "tools/list",
    "resources/list",
    "resources/read",
    "resources/templates/list",
    "prompts/list",
    "prompts/get",
    "completion/complete",
];
/// Whether `tool` only reads, and is safe to replay after a backend restart. A tool is safe
/// because it is listed as safe, never because it is not listed as writing.
fn is_read_only_tool(tool: &str) -> bool {
    basemind::mcp::replay::REPLAY_SAFE_TOOLS.contains(&tool)
}
/// A request the relay may re-send once after a backend restart.
struct Replayable {
    line: String,
    replayed: bool,
}

/// Decide whether a `tools/call` / read request is safe to replay, stamping an agent tool's call
/// with a relay-generated replay key in its `_meta` (ADR-0021) so a replay returns the first
/// result instead of acting twice. Returns the line to forward and whether it is replayable.
fn classify_request(message: &mut Value, line: &str) -> (String, bool) {
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return (line.to_owned(), false);
    };
    if REPLAYABLE_METHODS.contains(&method) {
        return (line.to_owned(), true);
    }
    if method != "tools/call" {
        return (line.to_owned(), false);
    }
    let tool = message
        .pointer("/params/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if is_read_only_tool(tool) {
        return (line.to_owned(), true);
    }
    if !basemind::mcp::replay::KEYED_REPLAY_TOOLS.contains(&tool) {
        return (line.to_owned(), false);
    }
    let Some(params) = message.get_mut("params").and_then(Value::as_object_mut) else {
        return (line.to_owned(), false);
    };
    let meta = params
        .entry("_meta")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Some(meta) = meta.as_object_mut() else {
        return (line.to_owned(), false);
    };
    // Always the relay's own key: one the host put there could repeat across calls, and a ~keep
    // repeated key returns the first call's result instead of acting. ~keep
    meta.insert(
        basemind::mcp::replay::REPLAY_KEY_META.to_string(),
        Value::String(relay_replay_key()),
    );
    let mut rewritten = message.to_string();
    if line.ends_with('\n') {
        rewritten.push('\n');
    }
    (rewritten, true)
}

fn relay_replay_key() -> String {
    format!("relay-{}", basemind::comms::new_idempotency_key())
}

fn request_deadline_from_env() -> Option<Duration> {
    let secs = std::env::var(REQUEST_TIMEOUT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS);
    (secs > 0).then(|| Duration::from_secs(secs))
}

#[derive(Default)]
struct SessionState {
    initialize: Option<String>,
    initialized: Option<String>,
    initialize_id: Option<Value>,
    initialize_complete: bool,
    pending: BTreeMap<String, Value>,
    /// When each pending request was first forwarded, for the per-request deadline.
    started: BTreeMap<String, tokio::time::Instant>,
    /// Pending requests that may be re-sent once to a replacement backend instead of failing.
    replay: BTreeMap<String, Replayable>,
    /// Ids already answered with a timeout error; the backend's late reply is dropped so the host
    /// never sees two responses for one request.
    abandoned: std::collections::VecDeque<String>,
    /// Whether the host has sent anything yet.
    heard_from_host: bool,
    /// Host frames read while no backend was connected, in arrival order, each without its
    /// newline. They are forwarded when a backend arrives, or answered when the hold window ends.
    held: std::collections::VecDeque<String>,
    /// Whether `initialize` was answered from this binary, which told the host that the tool list
    /// can change.
    initialized_locally: bool,
    /// Whether the host holds an answer from this binary that the backend may give differently,
    /// and is owed `notifications/tools/list_changed` once a backend serves the session.
    owes_list_changed: bool,
}

/// The requests [`SessionState::expire`] gave up on.
struct Expired {
    /// The timeout errors to answer the host with, one JSON-RPC line each, without a newline.
    errors: Vec<String>,
    /// The `notifications/cancelled` lines to send the backend, each ending in a newline.
    cancels: Vec<String>,
}

impl SessionState {
    /// Track a host frame; returns the line to forward (rewritten for a keyless `post`).
    fn observe_client(&mut self, line: &str) -> String {
        self.heard_from_host = true;
        let Ok(mut message) = serde_json::from_str::<Value>(line) else {
            return line.to_owned();
        };
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|id| !id.is_null());
        if method == Some("initialize") {
            self.initialize = Some(line.to_owned());
            self.initialize_id = id.cloned();
            self.initialize_complete = false;
            self.initialized = None;
        } else if method == Some("notifications/initialized") {
            self.initialized = Some(line.to_owned());
        }
        if method == Some("notifications/cancelled")
            && let Some(request_id) = message.pointer("/params/requestId")
        {
            self.replay.remove(&id_key(request_id));
        }
        let mut forward = line.to_owned();
        if method.is_some()
            && let Some(id) = id.cloned()
        {
            let key = id_key(&id);
            if method != Some("initialize") {
                let (rewritten, replayable) = classify_request(&mut message, line);
                if replayable {
                    self.replay.insert(
                        key.clone(),
                        Replayable {
                            line: rewritten.clone(),
                            replayed: false,
                        },
                    );
                }
                forward = rewritten;
            }
            self.pending.insert(key.clone(), id);
            self.started.insert(key, tokio::time::Instant::now());
        }
        forward
    }

    /// Track a backend frame; returns `false` when it is the late reply to a request the relay
    /// already answered with a timeout error, which must not reach the host.
    fn observe_backend(&mut self, line: &str) -> bool {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if message.get("method").is_none()
            && let Some(id) = message.get("id").filter(|id| !id.is_null())
        {
            let key = id_key(id);
            if let Some(at) = self.abandoned.iter().position(|abandoned| *abandoned == key) {
                self.abandoned.remove(at);
                return false;
            }
            self.pending.remove(&key);
            self.started.remove(&key);
            self.replay.remove(&key);
            if self.initialize_id.as_ref() == Some(id) {
                self.initialize_complete = true;
            }
        }
        true
    }

    /// The instant the oldest pending request (other than `initialize`) hits `deadline`.
    fn next_expiry(&self, deadline: Duration) -> Option<tokio::time::Instant> {
        self.started
            .iter()
            .filter(|(key, _)| self.initialize_id.as_ref().map(id_key).as_ref() != Some(*key))
            .map(|(_, at)| *at + deadline)
            .min()
    }

    /// Fail every pending request older than `deadline` with a retryable timeout error, and tell the
    /// backend to stop each one, so the work the host gave up on frees its admission.
    fn expire(&mut self, deadline: Duration) -> Expired {
        let now = tokio::time::Instant::now();
        let init_key = self.initialize_id.as_ref().map(id_key);
        let expired: Vec<String> = self
            .started
            .iter()
            .filter(|(key, at)| Some(*key) != init_key.as_ref() && now.duration_since(**at) >= deadline)
            .map(|(key, _)| key.clone())
            .collect();
        let mut out = Expired {
            errors: Vec::with_capacity(expired.len()),
            cancels: Vec::with_capacity(expired.len()),
        };
        for key in expired {
            self.started.remove(&key);
            self.replay.remove(&key);
            let Some(id) = self.pending.remove(&key) else {
                continue;
            };
            if self.abandoned.len() >= ABANDONED_CAP {
                self.abandoned.pop_front();
            }
            self.abandoned.push_back(key);
            let reason = format!("no reply within {}s", deadline.as_secs());
            out.errors.push(
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": BACKEND_TIMEOUT_CODE,
                        "message": format!(
                            "backend_timeout: {reason}; the backend was told to cancel the request (a scan stops \
                             at its next file and keeps what it indexed), and it may or may not have been \
                             applied; retry with narrower `paths`, or raise {REQUEST_TIMEOUT_ENV}"
                        ),
                        "data": { "retryable": true }
                    }
                })
                .to_string(),
            );
            out.cancels.push(format!(
                "{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/cancelled",
                    "params": { "requestId": id, "reason": reason }
                })
            ));
        }
        out
    }

    /// Fail every in-flight request that cannot be replayed; replayable ones that have not yet been
    /// re-sent stay pending for [`Self::take_replays`]. A request already replayed once fails too,
    /// so a backend that keeps dying cannot loop it forever.
    /// Lines to re-send on the replacement backend, marking each as replayed and restarting its
    /// deadline clock.
    fn take_replays(&mut self) -> Vec<String> {
        let now = tokio::time::Instant::now();
        let mut lines = Vec::with_capacity(self.replay.len());
        for (key, entry) in &mut self.replay {
            entry.replayed = true;
            self.started.insert(key.clone(), now);
            lines.push(entry.line.clone());
        }
        lines
    }

    fn drain_restart_errors(&mut self) -> Vec<String> {
        let keep: Vec<String> = self
            .replay
            .iter()
            .filter(|(key, entry)| !entry.replayed && self.pending.contains_key(*key))
            .map(|(key, _)| key.clone())
            .collect();
        self.replay.retain(|key, _| keep.contains(key));
        let mut failing = std::mem::take(&mut self.pending);
        let mut kept = BTreeMap::new();
        for key in &keep {
            if let Some(id) = failing.remove(key) {
                kept.insert(key.clone(), id);
            }
        }
        self.pending = kept;
        self.started.retain(|key, _| self.pending.contains_key(key));
        failing
            .into_values()
            .filter(|id| self.initialize_id.as_ref() != Some(id))
            .map(|id| {
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": BACKEND_RESTARTED_CODE,
                        "message": "backend_restarted",
                        "data": { "retryable": true }
                    }
                })
                .to_string()
            })
            .collect()
    }
}

impl SessionState {
    /// The notification telling the host to list the tools again, once: when a backend serves a
    /// session this binary answered for and the host has said it is initialized, before which a
    /// server sends it nothing.
    fn list_changed_due(&mut self) -> Vec<String> {
        if !self.owes_list_changed || self.initialized.is_none() {
            return Vec::new();
        }
        self.owes_list_changed = false;
        vec![serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }).to_string()]
    }
}

fn id_key(id: &Value) -> String {
    id.to_string()
}

/// Relay newline-framed MCP messages until the client closes stdin. Every backend, the first
/// included, comes from `reconnect`, so a daemon that cannot be reached when the session starts is
/// handled exactly like one lost later: the host's pipes stay open and its requests are answered.
/// When the backend disappears, every in-flight request that cannot be replayed fails once with
/// `backend_restarted`; the proxy reconnects, silently replays MCP initialization, and forwards
/// later requests over the replacement connection.
pub(crate) async fn run<R, W, S, C, F, E>(input: R, output: W, reconnect: C) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
    C: FnMut() -> F,
    F: Future<Output = Result<S, E>>,
    E: ReconnectError,
{
    run_with_deadline(input, output, reconnect, request_deadline_from_env()).await
}

/// [`run`] with an explicit per-request `deadline`: a request still unanswered after it gets a
/// retryable `backend_timeout` error instead of hanging the host silently.
async fn run_with_deadline<R, W, S, C, F, E>(
    input: R,
    mut output: W,
    mut reconnect: C,
    deadline: Option<Duration>,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
    C: FnMut() -> F,
    F: Future<Output = Result<S, E>>,
    E: ReconnectError,
{
    let mut input = ClientLines::new(input);
    let mut state = SessionState::default();
    let mut connected_before = false;
    loop {
        let reconnected = reconnect_and_replay(&mut reconnect, &mut state, &mut input, &mut output).await?;
        let (mut stream, initialize_response, buffered) = match reconnected {
            Reconnected::Backend {
                stream,
                initialize_response,
                buffered,
            } => (stream, initialize_response, buffered),
            Reconnected::HostClosed => return Ok(()),
            Reconnected::Fatal(reason) => {
                tracing::error!(%reason, "daemon relay cannot connect; ending the session");
                write_lines(&mut output, state.fail_waiting(&reason)).await?;
                answer_before_ending(&mut input, &mut output, &mut state, &reason).await?;
                return Err(io::Error::other(reason));
            }
        };
        let mut lines = state.take_replays();
        for mut held in state.take_held() {
            held.push('\n');
            lines.push(state.observe_client(&held));
        }
        for line in lines {
            // A write failure here just means the replacement died too; the read half sees EOF and
            // the loop reconnects, failing the (now already replayed) requests.
            if stream.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
        let _ = stream.flush().await;
        if let Some(response) = initialize_response {
            output.write_all(response.as_bytes()).await?;
            output.write_all(b"\n").await?;
        }
        for frame in buffered {
            output.write_all(frame.as_bytes()).await?;
            output.write_all(b"\n").await?;
        }
        output.flush().await?;
        write_lines(&mut output, state.list_changed_due()).await?;
        if connected_before {
            tracing::info!("daemon relay backend reconnected");
        }
        connected_before = true;

        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut backend = BufReader::new(read_half).lines();
        loop {
            tokio::select! {
                read = input.next_line() => {
                    let Some(client_line) = read? else {
                        write_half.shutdown().await?;
                        return Ok(());
                    };
                    let ClientLine::Text(mut client_line) = client_line else {
                        write_lines(&mut output, vec![malformed_line_error(&client_line)]).await?;
                        continue;
                    };
                    client_line.push('\n');
                    let client_line = state.observe_client(&client_line);
                    if write_half.write_all(client_line.as_bytes()).await.is_err()
                        || write_half.flush().await.is_err()
                    {
                        break;
                    }
                    let due = state.list_changed_due();
                    if !due.is_empty() {
                        write_lines(&mut output, due).await?;
                    }
                }
                read = backend.next_line() => {
                    let mut backend_line = match read {
                        Ok(Some(line)) => line,
                        Ok(None) | Err(_) => break,
                    };
                    backend_line.push('\n');
                    if state.observe_backend(&backend_line) {
                        output.write_all(backend_line.as_bytes()).await?;
                        output.flush().await?;
                    }
                }
                () = async {
                    match deadline.and_then(|limit| state.next_expiry(limit)) {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(limit) = deadline {
                        let expired = state.expire(limit);
                        for error in expired.errors {
                            output.write_all(error.as_bytes()).await?;
                            output.write_all(b"\n").await?;
                        }
                        output.flush().await?;
                        // A failed write is a dead backend, which the read half reports as EOF.
                        for cancel in expired.cancels {
                            if write_half.write_all(cancel.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                        let _ = write_half.flush().await;
                    }
                }
            }
        }
        tracing::warn!(
            in_flight = state.pending.len(),
            "daemon relay backend disconnected; reconnecting"
        );
        write_lines(&mut output, state.drain_restart_errors()).await?;
    }
}

/// Obtaining a backend, and answering the host while there is none.
#[path = "stdio_relay_reconnect.rs"]
mod reconnect;
use reconnect::{Reconnected, answer_before_ending, reconnect_and_replay, write_lines};

#[cfg(test)]
#[path = "stdio_relay_tests.rs"]
mod tests;
