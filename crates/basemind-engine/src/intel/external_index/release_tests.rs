use super::*;
use crate::intel::external_index::toolchain::FAMILIES;

fn clang() -> &'static Release {
    release_of("clang").expect("clang release")
}

fn pinned(release: &'static Release) -> &'static Release {
    let assets: &'static [Asset] = Box::leak(
        release
            .assets
            .iter()
            .map(|asset| Asset {
                sha256: "ab".repeat(32).leak(),
                ..*asset
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    Box::leak(Box::new(Release { assets, ..*release }))
}

#[test]
fn every_release_names_a_family_and_its_binary() {
    for release in RELEASES {
        let family = FAMILIES
            .iter()
            .find(|family| family.name == release.family)
            .unwrap_or_else(|| panic!("{} is not a family", release.family));
        assert_eq!(family.binary, release.binary);
        assert!(release.version.starts_with('v'), "{}", release.binary);
    }
}

#[test]
fn every_asset_is_named_after_its_binary_and_platform_and_has_a_pinned_or_empty_digest() {
    for release in RELEASES {
        assert_eq!(release.assets.len(), 2, "{}", release.binary);
        for asset in release.assets {
            assert_eq!(asset.name, format!("{}-{}", release.binary, asset.platform));
            let valid = asset.sha256.is_empty()
                || (asset.sha256.len() == 64 && asset.sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            assert!(valid, "{}: {}", asset.name, asset.sha256);
        }
    }
}

#[test]
fn the_pinned_versions_are_the_tested_ones() {
    assert_eq!(clang().version, "v0.4.3");
    assert_eq!(release_of("ruby").expect("ruby").version, "v0.5.1");
    assert!(release_of("go").is_none());
}

#[test]
fn platforms_map_to_the_indexers_naming() {
    assert_eq!(platform_of("macos", "aarch64"), Some("arm64-darwin"));
    assert_eq!(platform_of("linux", "x86_64"), Some("x86_64-linux"));
    assert_eq!(platform_of("windows", "x86_64"), None);
    assert_eq!(platform_of("linux", "aarch64"), None);
}

#[test]
fn an_unpinned_digest_refuses_the_download() {
    let refusal = plan_download(clang(), "x86_64-linux", false, None).expect_err("unpinned");
    assert_eq!(
        refusal,
        Refusal::Unpinned {
            asset: "scip-clang-x86_64-linux"
        }
    );
    assert!(refusal.to_string().contains("not pinned"));
}

#[test]
fn a_pinned_release_downloads_from_github() {
    let download = plan_download(pinned(clang()), "arm64-darwin", false, None).expect("download");
    assert_eq!(
        download.url,
        "https://github.com/sourcegraph/scip-clang/releases/download/v0.4.3/scip-clang-arm64-darwin"
    );
    assert_eq!(download.asset, "scip-clang-arm64-darwin");
    assert_eq!(download.sha256, "ab".repeat(32));
}

#[test]
fn a_mirror_replaces_the_host_and_ignores_a_trailing_slash() {
    let release = pinned(release_of("ruby").expect("ruby"));
    let download =
        plan_download(release, "x86_64-linux", false, Some("https://mirror.example/idx/")).expect("download");
    assert_eq!(
        download.url,
        "https://mirror.example/idx/scip-ruby/v0.5.1/scip-ruby-x86_64-linux"
    );
    let empty = plan_download(release, "x86_64-linux", false, Some("")).expect("download");
    assert!(empty.url.starts_with("https://github.com/sourcegraph/scip-ruby/"));
}

#[test]
fn offline_wins_over_a_mirror_and_a_pinned_digest() {
    let refusal = plan_download(pinned(clang()), "arm64-darwin", true, Some("https://m.example")).expect_err("offline");
    assert_eq!(
        refusal,
        Refusal::Offline {
            asset: "scip-clang-arm64-darwin"
        }
    );
    assert!(refusal.to_string().contains("BASEMIND_OFFLINE"));
}

#[test]
fn a_platform_without_an_asset_is_refused_by_name() {
    let refusal = plan_download(clang(), "arm64-linux", false, None).expect_err("no asset");
    assert_eq!(
        refusal,
        Refusal::NoAsset {
            binary: "scip-clang",
            platform: "arm64-linux".to_string()
        }
    );
}
