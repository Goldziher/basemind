use std::fs;

use tempfile::TempDir;

use super::*;

fn import(specifier: &str) -> ImportEdge {
    ImportEdge {
        local: "x".to_string(),
        specifier: specifier.to_string(),
        imported: Some("x".to_string()),
        is_type: false,
        local_start: 0,
        module_only: false,
    }
}

fn write(dir: &Path, rel: &str, body: &str) {
    let abs = dir.join(rel);
    fs::create_dir_all(abs.parent().unwrap()).unwrap();
    fs::write(abs, body).unwrap();
}

fn resolve(
    resolver: &SpecifierResolver,
    root: &Path,
    importer: &str,
    specifier: &str,
) -> (Option<RelPath>, ProbeSet) {
    let mut probes = ProbeSet::default();
    let hit = resolver.resolve(root, importer, &import(specifier), &mut probes);
    (hit, probes)
}

/// A TS-first resolver that found `util.js` must still depend on the `util.ts` it tried first:
/// adding that file shadows the hit.
#[test]
fn hit_and_the_higher_precedence_misses_are_recorded() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "util.js", "export const x = 1;\n");
    write(tmp.path(), "app.ts", "");
    let resolver = SpecifierResolver::for_language("typescript").unwrap();
    resolver.begin_importer();
    let (hit, probes) = resolve(&resolver, tmp.path(), "app.ts", "./util");
    assert_eq!(
        hit.and_then(|r| r.as_str().map(str::to_string)),
        Some("util.js".to_string())
    );
    assert!(probes.contains("util.ts"), "the shadowing candidate must be recorded");
    assert!(probes.contains("util.js"), "the hit must be recorded");
}

/// A tsconfig is state the result depends on: its path must be recorded so an edit re-stitches.
#[test]
fn the_tsconfig_that_governed_the_resolution_is_recorded() {
    let tmp = TempDir::new().unwrap();
    write(
        tmp.path(),
        "tsconfig.json",
        r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#,
    );
    write(tmp.path(), "lib/thing.ts", "export const x = 1;\n");
    write(tmp.path(), "src/app.ts", "");
    let resolver = SpecifierResolver::for_language("typescript").unwrap();
    resolver.begin_importer();
    let (hit, probes) = resolve(&resolver, tmp.path(), "src/app.ts", "@lib/thing");
    assert_eq!(
        hit.and_then(|r| r.as_str().map(str::to_string)),
        Some("lib/thing.ts".to_string())
    );
    assert!(probes.contains("tsconfig.json"));
    assert!(probes.contains("lib/thing.ts"));
}

/// A candidate oxc found absent (`util.ts`, tried before the `util.js` it resolved to) is part of
/// the resolver's recorded inputs, so a rescan that finds it present sees an input changed even
/// though the file is not indexed.
#[test]
fn an_absent_candidate_is_recorded_as_a_resolver_input() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "util.js", "export const x = 1;\n");
    write(tmp.path(), "app.ts", "");
    let recording = resolver_io::Recording::begin(tmp.path(), |rel| rel.ends_with(".js") || rel == "app.ts");
    let resolver = SpecifierResolver::for_language("typescript").unwrap();
    resolver.begin_importer();
    let (hit, _) = resolve(&resolver, tmp.path(), "app.ts", "./util");
    let recorded = recording.finish();
    assert!(hit.is_some());
    let seen = recorded.file("util.ts").expect("the absent candidate is recorded");
    assert_eq!(seen.seen, resolver_io::Seen::Absent);
    assert!(seen.probed);
    write(tmp.path(), "util.ts", "");
    assert!(recorded.differs(tmp.path()), "the candidate appearing must differ");
}

/// A config file is read from disk once per resolver: a later importer is served the bytes read
/// for the first, yet still lists the file among its probes.
#[test]
fn a_config_is_read_once_but_recorded_for_every_importer() {
    let tmp = TempDir::new().unwrap();
    let alias = r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#;
    write(tmp.path(), "tsconfig.json", alias);
    write(tmp.path(), "lib/thing.ts", "export const x = 1;\n");
    write(tmp.path(), "src/a.ts", "");
    write(tmp.path(), "src/b.ts", "");
    let resolver = SpecifierResolver::for_language("typescript").unwrap();

    resolver.begin_importer();
    let (first, _) = resolve(&resolver, tmp.path(), "src/a.ts", "@lib/thing");
    assert!(first.is_some());

    write(tmp.path(), "tsconfig.json", "{}");
    resolver.begin_importer();
    let (second, probes) = resolve(&resolver, tmp.path(), "src/b.ts", "@lib/thing");
    assert_eq!(
        second.and_then(|r| r.as_str().map(str::to_string)),
        Some("lib/thing.ts".to_string()),
        "the second importer must be served the tsconfig the first one read"
    );
    assert!(probes.contains("tsconfig.json"));
}

/// oxc memoises every stat. Without `begin_importer` a second importer's probes would silently
/// shrink to what the first one left uncached; with it they are complete again.
#[test]
fn begin_importer_makes_a_second_importers_probes_complete() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "util.ts", "export const x = 1;\n");
    write(tmp.path(), "a.ts", "");
    write(tmp.path(), "b.ts", "");
    let resolver = SpecifierResolver::for_language("typescript").unwrap();

    resolver.begin_importer();
    let (_, first) = resolve(&resolver, tmp.path(), "a.ts", "./util");
    let (_, cached) = resolve(&resolver, tmp.path(), "b.ts", "./util");
    assert!(first.contains("util.ts"));
    assert!(
        !cached.contains("util.ts"),
        "the cache must hide the probe, or this test proves nothing"
    );

    resolver.begin_importer();
    let (_, second) = resolve(&resolver, tmp.path(), "b.ts", "./util");
    assert!(second.contains("util.ts"));
}

/// An importer's probes are its own: resolving `a.ts` first in the same directory must not
/// charge `b.ts` with `a.ts`'s probes (a resolver that walks for a tsconfig from the importer
/// itself probes `a.ts/tsconfig.json`). Deleting `a.ts` re-stitches only the importers that probed it, so a
/// borrowed probe would survive in `b.ts`'s rows where a full scan writes none.
#[test]
fn an_importers_probes_do_not_depend_on_the_importers_before_it() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "util.ts", "export const x = 1;\n");
    write(tmp.path(), "a.ts", "");
    write(tmp.path(), "b.ts", "");

    let shared = SpecifierResolver::for_language("typescript").unwrap();
    shared.begin_importer();
    let _ = resolve(&shared, tmp.path(), "a.ts", "./util");
    shared.begin_importer();
    let (_, after_a) = resolve(&shared, tmp.path(), "b.ts", "./util");

    let fresh = SpecifierResolver::for_language("typescript").unwrap();
    fresh.begin_importer();
    let (_, alone) = resolve(&fresh, tmp.path(), "b.ts", "./util");

    assert!(!after_a.contains("a.ts/tsconfig.json"));
    assert_eq!(after_a.hashes(), alone.hashes());
}

/// A specifier that resolves to nothing is the case probes exist for: the candidates it failed
/// on are the only way a later-added file can find this importer.
#[test]
fn an_unresolved_specifier_still_records_what_it_tried() {
    let tmp = TempDir::new().unwrap();
    write(tmp.path(), "app.ts", "");
    let resolver = SpecifierResolver::for_language("typescript").unwrap();
    resolver.begin_importer();
    let (hit, probes) = resolve(&resolver, tmp.path(), "app.ts", "./missing");
    assert_eq!(hit, None);
    assert!(probes.contains("missing.ts"));
    assert!(
        probes.contains("missing"),
        "a directory candidate must be recorded for later creation"
    );
}
