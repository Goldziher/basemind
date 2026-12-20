//! Pinned releases of the indexers that ship as one prebuilt binary (issues #813, #816).
//!
//! One row per indexer: the upstream repository, the tested version and, per platform, the release
//! asset and its SHA-256. [`plan_download`] turns a row into the URL to fetch and the digest to
//! verify, under the rules of `docs/network.md`: `BASEMIND_OFFLINE` turns the download off, and a
//! mirror replaces the GitHub host. It reads no environment variable and fetches nothing; the
//! caller passes the flags and downloads. A digest of `""` means the asset is not pinned yet, and no
//! download is planned for it: an unverified binary is never fetched.

use std::fmt;

/// One platform a release has an asset for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asset {
    /// The platform in the indexer's own naming (`arm64-darwin`, `x86_64-linux`).
    pub platform: &'static str,
    /// The release asset's file name.
    pub name: &'static str,
    /// Lowercase hex SHA-256 of the asset, or `""` while it is not pinned.
    pub sha256: &'static str,
}

/// A pinned indexer release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Release {
    /// The `toolchain::FAMILIES` row this is the indexer of.
    pub family: &'static str,
    /// The indexer binary the asset is installed as.
    pub binary: &'static str,
    /// The upstream GitHub repository (`owner/name`).
    pub repo: &'static str,
    /// The pinned release tag.
    pub version: &'static str,
    pub assets: &'static [Asset],
}

/// The pinned releases.
pub const RELEASES: &[Release] = &[
    Release {
        family: "clang",
        binary: "scip-clang",
        repo: "sourcegraph/scip-clang",
        version: "v0.4.3",
        assets: &[
            Asset {
                platform: "arm64-darwin",
                name: "scip-clang-arm64-darwin",
                sha256: "",
            },
            Asset {
                platform: "x86_64-linux",
                name: "scip-clang-x86_64-linux",
                sha256: "",
            },
        ],
    },
    Release {
        family: "ruby",
        binary: "scip-ruby",
        repo: "sourcegraph/scip-ruby",
        version: "v0.5.1",
        assets: &[
            Asset {
                platform: "arm64-darwin",
                name: "scip-ruby-arm64-darwin",
                sha256: "",
            },
            Asset {
                platform: "x86_64-linux",
                name: "scip-ruby-x86_64-linux",
                sha256: "",
            },
        ],
    },
];

const GITHUB: &str = "https://github.com";

/// The release of `family`, when one is pinned.
pub fn release_of(family: &str) -> Option<&'static Release> {
    RELEASES.iter().find(|release| release.family == family)
}

/// The platform name of the running build, in the indexers' naming, when they publish for it.
pub fn host_platform() -> Option<&'static str> {
    platform_of(std::env::consts::OS, std::env::consts::ARCH)
}

/// The indexers' platform name for an operating system and architecture (the `std::env::consts` names).
pub fn platform_of(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("arm64-darwin"),
        ("linux", "x86_64") => Some("x86_64-linux"),
        _ => None,
    }
}

/// What to fetch and how to verify it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    pub asset: &'static str,
    pub sha256: &'static str,
}

/// Why no download is planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// `BASEMIND_OFFLINE` is on.
    Offline { asset: &'static str },
    /// The release publishes no asset for this platform.
    NoAsset { binary: &'static str, platform: String },
    /// The asset's digest is not pinned.
    Unpinned { asset: &'static str },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline { asset } => write!(
                f,
                "BASEMIND_OFFLINE is on: not downloading {asset}; install the indexer yourself and put it on PATH"
            ),
            Self::NoAsset { binary, platform } => {
                write!(
                    f,
                    "{binary} publishes no release asset for {platform}; build it from source"
                )
            }
            Self::Unpinned { asset } => write!(
                f,
                "the SHA-256 of {asset} is not pinned in this build; install the indexer yourself and put it on PATH"
            ),
        }
    }
}

/// Plan the download of `release` for `platform`. `offline` is the `BASEMIND_OFFLINE` flag and `mirror`
/// a base URL that replaces the GitHub host; the mirror serves `<mirror>/<binary>/<version>/<asset>`.
pub fn plan_download(
    release: &'static Release,
    platform: &str,
    offline: bool,
    mirror: Option<&str>,
) -> Result<Download, Refusal> {
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.platform == platform)
        .ok_or_else(|| Refusal::NoAsset {
            binary: release.binary,
            platform: platform.to_string(),
        })?;
    if offline {
        return Err(Refusal::Offline { asset: asset.name });
    }
    if asset.sha256.is_empty() {
        return Err(Refusal::Unpinned { asset: asset.name });
    }
    let url = match mirror
        .map(|base| base.trim_end_matches('/'))
        .filter(|base| !base.is_empty())
    {
        Some(base) => format!("{base}/{}/{}/{}", release.binary, release.version, asset.name),
        None => format!(
            "{GITHUB}/{}/releases/download/{}/{}",
            release.repo, release.version, asset.name
        ),
    };
    Ok(Download {
        url,
        asset: asset.name,
        sha256: asset.sha256,
    })
}

#[cfg(test)]
#[path = "release_tests.rs"]
mod tests;
