//! Where a component archive comes from, and when a download is refused.
//!
//! The lock pins each artifact's size and SHA-256, and a release lock also pins its signature, so
//! the URL is a location and never the authority. A mirror therefore only has to serve the bytes;
//! the release base keeps GitHub's layout, one directory per release
//! (`<base>/v<version>/<archive>`), the same layout `BASEMIND_RELEASE_BASE_URL` gives the launcher
//! (`docs/network.md`).

use alef_component_runtime::ComponentLockEntry;

/// GitHub's release host, the default for every lock entry.
pub const GITHUB_RELEASE_BASE: &str = "https://github.com/Goldziher/basemind/releases/download";

/// The directory of one release under a release base: `v0.35.0`.
#[must_use]
pub fn release_dir(version: &str) -> String {
    format!("v{version}")
}

/// A release base a component download may use, validated as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseBase(String);

impl ReleaseBase {
    /// Validate `raw` as a component release base, without a trailing slash.
    ///
    /// Accepted: `https://`, `file:///` and an `http://` URL on a loopback host. Plain HTTP to
    /// another host carries the archive and its lock-side digest alike over an unauthenticated
    /// channel, so a network attacker could replace both; only a loopback host is allowed it, which
    /// is what a test server and a local mirror use.
    ///
    /// # Errors
    ///
    /// Returns the refusal as written, naming the variable and the accepted forms.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(
                "BASEMIND_RELEASE_BASE_URL is empty; use an https://, file:/// or loopback http:// URL".to_owned(),
            );
        }
        let accepted = validate_url(trimmed);
        accepted.map_err(|reason| {
            format!(
                "BASEMIND_RELEASE_BASE_URL=\"{raw}\" {reason}; the component mirror accepts https://, \
                 file:/// or a loopback http:// base"
            )
        })?;
        Ok(Self(trimmed.to_owned()))
    }

    /// The base as validated, without a trailing slash.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Where `entry` is served under this base for release `version`.
    ///
    /// # Errors
    ///
    /// When the lock entry's URL has no usable archive file name.
    pub fn url_for(&self, entry: &ComponentLockEntry, version: &str) -> Result<String, String> {
        let name = archive_name(entry)?;
        Ok(format!("{}/{}/{}", self.0, release_dir(version), name))
    }
}

/// Reject a URL this process will not fetch: an insecure scheme anywhere in the chain.
///
/// # Errors
///
/// When `url` is not `https://`, `file:///` or a loopback `http://` URL.
pub fn validate_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") && url.len() > "https://".len() {
        return Ok(());
    }
    if url.starts_with("file:///") && url.len() > "file:///".len() {
        return Ok(());
    }
    if let Some(host) = url.strip_prefix("http://") {
        let host = host.split(['/', '?', '#']).next().unwrap_or(host);
        let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
        if is_loopback_host(host) {
            return Ok(());
        }
        return Err(format!(
            "uses plain http:// to `{host}`, which does not authenticate the archive: use https://, \
             file:///, or a loopback http:// host"
        ));
    }
    Err("is not an https://, file:/// or loopback http:// URL".to_owned())
}

/// Whether `host` (with an optional port) names this machine.
fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        host.split(':').next().unwrap_or(host)
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

/// The archive file name a lock entry's URL ends in.
///
/// A name from the lock is not trusted to be a path: it is one plain file name, with no directory
/// separator and no parent component, so a URL cannot name a location outside the release
/// directory.
///
/// # Errors
///
/// When the URL ends in nothing usable, or in a name that is not one plain path segment.
pub fn archive_name(entry: &ComponentLockEntry) -> Result<&str, String> {
    let name = entry
        .url
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("the lock entry's URL `{}` names no archive file", entry.url))?;
    // One plain file name only: no directory separator, no parent component and no percent
    // escape. A `file://` URL is percent-decoded before it is opened, so `a%2F..%2Fb` would
    // otherwise name a path outside the release directory.
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
        && !name.starts_with('.');
    if !plain {
        return Err(format!(
            "the lock entry's URL `{}` ends in `{name}`, which is not one plain archive file name",
            entry.url
        ));
    }
    Ok(name)
}

/// The refusal for a component that is missing while network access is off.
#[must_use]
pub fn offline_refusal(component: &str) -> String {
    format!(
        "component `{component}` is not installed and BASEMIND_OFFLINE is set; run \
         `basemind component install {component}` on a connected machine, or point \
         BASEMIND_COMPONENT_STORE at a store holding it"
    )
}
