//! Tests of Solidity import resolution.

use ahash::AHashSet;

use super::*;
use crate::intel::resolver::ProbeSet;

/// Resolve `specifiers` (as written in the source, quotes included) of `importer` against `files`
/// (`(path, text)`) written to a temporary repository.
fn resolve(files: &[(&str, &str)], importer: &str, specifiers: &[&str]) -> (Vec<ModuleImport>, ProbeSet) {
    let dir = tempfile::tempdir().unwrap();
    for (rel, text) in files {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let indexed: AHashSet<String> = files
        .iter()
        .filter(|(rel, _)| rel.ends_with(".sol"))
        .map(|(rel, _)| (*rel).to_string())
        .collect();
    let lookup = |rel: &str| indexed.contains(rel);
    let imports: Vec<Import> = specifiers
        .iter()
        .map(|specifier| Import {
            module: Some((*specifier).to_string()),
            raw: format!("import {specifier};"),
            start_byte: 3,
            end_byte: 3,
        })
        .collect();
    let mut probes = ProbeSet::default();
    let resolved = SolidityImports::default().resolve(
        &mut Probe {
            root: dir.path(),
            indexed: &lookup,
            probes: &mut probes,
        },
        importer,
        &imports,
    );
    (resolved, probes)
}

fn files(paths: &[&str]) -> ModuleTarget {
    ModuleTarget::Files(paths.iter().map(|path| (*path).to_string()).collect())
}

fn targets(resolved: &[ModuleImport]) -> Vec<ModuleTarget> {
    resolved.iter().map(|import| import.target.clone()).collect()
}

#[test]
fn a_relative_import_names_the_file_beside_or_above_the_importer() {
    let (resolved, probes) = resolve(
        &[("src/Token.sol", ""), ("src/IToken.sol", ""), ("lib/Math.sol", "")],
        "src/Token.sol",
        &["\"./IToken.sol\"", "'../lib/Math.sol'", "\"./Gone.sol\""],
    );
    assert_eq!(
        targets(&resolved),
        [
            files(&["src/IToken.sol"]),
            files(&["lib/Math.sol"]),
            ModuleTarget::Unresolved
        ]
    );
    assert_eq!(
        resolved[0].specifier, "./IToken.sol",
        "the quotes are not part of the specifier"
    );
    assert!(probes.contains("src/Gone.sol"));
}

#[test]
fn a_remapping_replaces_the_longest_matching_prefix() {
    let (resolved, probes) = resolve(
        &[
            (
                "remappings.txt",
                "# libraries\n@oz/=lib/openzeppelin/contracts/\n@oz/token/=vendor/token/\n",
            ),
            ("lib/openzeppelin/contracts/access/Ownable.sol", ""),
            ("vendor/token/ERC20.sol", ""),
            ("src/Vault.sol", ""),
        ],
        "src/Vault.sol",
        &[
            "\"@oz/access/Ownable.sol\"",
            "\"@oz/token/ERC20.sol\"",
            "\"@oz/missing/X.sol\"",
        ],
    );
    assert_eq!(
        targets(&resolved),
        [
            files(&["lib/openzeppelin/contracts/access/Ownable.sol"]),
            files(&["vendor/token/ERC20.sol"]),
            ModuleTarget::External,
        ]
    );
    assert!(probes.contains("remappings.txt"));
    assert!(probes.contains("lib/openzeppelin/contracts/access/Ownable.sol"));
}

#[test]
fn foundry_remappings_and_libs_apply_to_the_importers_project() {
    let toml = "[profile.default]\nremappings = [\"ds-test/=lib/ds-test/src/\"]\nlibs = [\"deps\"]\n";
    let (resolved, probes) = resolve(
        &[
            ("foundry.toml", toml),
            ("lib/ds-test/src/test.sol", ""),
            ("deps/forge-std/src/Test.sol", ""),
            ("lib/forge-std/src/Test.sol", ""),
            ("src/A.sol", ""),
        ],
        "src/A.sol",
        &["\"ds-test/test.sol\"", "\"forge-std/Test.sol\""],
    );
    assert_eq!(
        targets(&resolved),
        [
            files(&["lib/ds-test/src/test.sol"]),
            files(&["deps/forge-std/src/Test.sol"])
        ],
        "`libs` replaces the default library directories"
    );
    assert!(probes.contains("foundry.toml"));
}

#[test]
fn a_remapping_context_scopes_it_to_the_importers_under_it() {
    let (resolved, _) = resolve(
        &[
            ("remappings.txt", "src/legacy:@lib/=lib/old/\n@lib/=lib/new/\n"),
            ("lib/old/L.sol", ""),
            ("lib/new/L.sol", ""),
            ("src/legacy/A.sol", ""),
            ("src/modern/B.sol", ""),
        ],
        "src/legacy/A.sol",
        &["\"@lib/L.sol\""],
    );
    assert_eq!(targets(&resolved), [files(&["lib/old/L.sol"])]);
    let (resolved, _) = resolve(
        &[
            ("remappings.txt", "src/legacy:@lib/=lib/old/\n@lib/=lib/new/\n"),
            ("lib/old/L.sol", ""),
            ("lib/new/L.sol", ""),
            ("src/modern/B.sol", ""),
        ],
        "src/modern/B.sol",
        &["\"@lib/L.sol\""],
    );
    assert_eq!(targets(&resolved), [files(&["lib/new/L.sol"])]);
}

#[test]
fn a_hardhat_import_finds_node_modules_and_the_project_root() {
    let (resolved, probes) = resolve(
        &[
            ("node_modules/@openzeppelin/contracts/token/ERC20/ERC20.sol", ""),
            ("contracts/Token.sol", ""),
            ("contracts/Vault.sol", ""),
        ],
        "contracts/Vault.sol",
        &[
            "\"@openzeppelin/contracts/token/ERC20/ERC20.sol\"",
            "\"contracts/Token.sol\"",
            "\"hardhat/console.sol\"",
        ],
    );
    assert_eq!(
        targets(&resolved),
        [
            files(&["node_modules/@openzeppelin/contracts/token/ERC20/ERC20.sol"]),
            files(&["contracts/Token.sol"]),
            ModuleTarget::External,
        ]
    );
    assert!(probes.contains("contracts/node_modules/hardhat/console.sol"));
}

#[test]
fn a_nested_project_reads_its_own_manifest_not_the_repository_roots() {
    let (resolved, probes) = resolve(
        &[
            ("remappings.txt", "@a/=wrong/\n"),
            ("wrong/X.sol", ""),
            ("pkg/remappings.txt", "@a/=lib/a/\n"),
            ("pkg/lib/a/X.sol", ""),
            ("pkg/src/M.sol", ""),
        ],
        "pkg/src/M.sol",
        &["\"@a/X.sol\""],
    );
    assert_eq!(targets(&resolved), [files(&["pkg/lib/a/X.sol"])]);
    assert!(probes.contains("pkg/remappings.txt"));
    assert!(
        !probes.contains("remappings.txt"),
        "no manifest above the project is read"
    );
}

#[test]
fn urls_are_external_and_an_empty_path_is_unresolved() {
    let (resolved, _) = resolve(
        &[("src/A.sol", "")],
        "src/A.sol",
        &["\"https://github.com/o/r/contracts/C.sol\"", "\"\""],
    );
    assert_eq!(targets(&resolved), [ModuleTarget::External, ModuleTarget::Unresolved]);
}

#[test]
fn remapping_lines_parse_with_and_without_a_context() {
    assert_eq!(
        parse_remappings("# comment\n\n@a/=lib/a/\nctx:@b/ = lib/b/\nbroken\n=x\n"),
        [
            Remapping {
                context: String::new(),
                prefix: "@a/".to_string(),
                target: "lib/a/".to_string()
            },
            Remapping {
                context: "ctx".to_string(),
                prefix: "@b/".to_string(),
                target: "lib/b/".to_string()
            },
        ]
    );
}
