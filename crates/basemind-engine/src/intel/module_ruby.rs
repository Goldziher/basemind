//! Ruby `require` and `require_relative` resolution.
//!
//! `require_relative 'shapes'` reads the file beside the importer (Ruby adds `.rb`); `require
//! 'shapes'` searches the configured load paths (`[code_intel] ruby_load_paths`, `lib` by default)
//! and never the importer's own directory, matching Ruby's `$LOAD_PATH`. A literal path beginning
//! with `./` or `../` is relative even through `require`. Every candidate is recorded as a probe; a
//! `require` that matches no repository file is a gem or the standard library, so it is external
//! rather than unresolved.

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join_normalized, parent_dir};

/// Resolves Ruby `require` and `require_relative` calls.
#[derive(Debug, Default)]
pub struct RubyRequires;

impl RubyRequires {
    pub(crate) fn resolve(
        &mut self,
        probe: &mut Probe<'_>,
        load_paths: &[String],
        importer: &str,
        imports: &[Import],
    ) -> Vec<ModuleImport> {
        imports
            .iter()
            .filter_map(|import| {
                // The L1 module drops a leading `./`; the raw call still holds it, and it decides
                // whether the loader searches beside the importer or along `$LOAD_PATH`.
                let written = ruby_literal(&import.raw).or(import.module.as_deref())?;
                let relative = is_relative(&import.raw, written);
                let target = if relative {
                    resolve_relative(probe, importer, written)
                } else {
                    resolve_load_path(probe, load_paths, written)
                };
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: import.module.clone().unwrap_or_else(|| written.to_string()),
                    target,
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }
}

/// The path written in the call: the first quoted literal of `require` / `require_relative`.
fn ruby_literal(raw: &str) -> Option<&str> {
    let at = raw.find(['\'', '"'])?;
    let quote = raw.as_bytes()[at] as char;
    let rest = &raw[at + 1..];
    let end = rest.find(quote)?;
    Some(&rest[..end])
}

/// Whether the call is `require_relative` or a literal relative path.
fn is_relative(raw: &str, specifier: &str) -> bool {
    raw.contains("require_relative") || specifier.starts_with("./") || specifier.starts_with("../")
}

fn resolve_relative(probe: &mut Probe<'_>, importer: &str, specifier: &str) -> ModuleTarget {
    let specifier = specifier.strip_prefix("./").unwrap_or(specifier);
    let Some(base) = join_normalized(parent_dir(importer), specifier) else {
        return ModuleTarget::Unresolved;
    };
    for candidate in ruby_candidates(&base) {
        if probe.indexed(&candidate) {
            return ModuleTarget::Files(vec![candidate]);
        }
    }
    ModuleTarget::Unresolved
}

fn resolve_load_path(probe: &mut Probe<'_>, load_paths: &[String], specifier: &str) -> ModuleTarget {
    let specifier = specifier.strip_prefix("./").unwrap_or(specifier);
    for load_path in load_paths {
        let Some(base) = join_normalized(load_path, specifier) else {
            continue;
        };
        for candidate in ruby_candidates(&base) {
            if probe.indexed(&candidate) {
                return ModuleTarget::Files(vec![candidate]);
            }
        }
    }
    ModuleTarget::External
}

/// `base` and `base.rb`, the two shapes Ruby's loader tries.
fn ruby_candidates(base: &str) -> Vec<String> {
    let mut candidates = vec![base.to_string()];
    if !base.ends_with(".rb") {
        candidates.push(format!("{base}.rb"));
    }
    candidates
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ahash::AHashSet;

    use super::*;
    use crate::intel::resolver::ProbeSet;

    fn import(raw: &str, module: &str) -> Import {
        Import {
            module: Some(module.to_string()),
            raw: raw.to_string(),
            start_byte: 0,
            end_byte: raw.len() as u32,
        }
    }

    fn resolve(indexed: &[&str], load_paths: &[&str], importer: &str, imports: &[Import]) -> Vec<ModuleTarget> {
        let files: AHashSet<String> = indexed.iter().map(|file| file.to_string()).collect();
        let lookup = |rel: &str| files.contains(rel);
        let paths: Vec<String> = load_paths.iter().map(|path| (*path).to_string()).collect();
        let mut probes = ProbeSet::default();
        RubyRequires
            .resolve(
                &mut Probe {
                    root: Path::new("."),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                &paths,
                importer,
                imports,
            )
            .into_iter()
            .map(|import| import.target)
            .collect()
    }

    fn files(path: &str) -> ModuleTarget {
        ModuleTarget::Files(vec![path.to_string()])
    }

    #[test]
    fn require_relative_reads_beside_the_importer() {
        let targets = resolve(
            &["app/shapes.rb"],
            &[],
            "app/main.rb",
            &[import("require_relative 'shapes'", "shapes")],
        );
        assert_eq!(targets, [files("app/shapes.rb")]);
    }

    #[test]
    fn require_searches_the_configured_load_paths_and_a_miss_is_external() {
        let targets = resolve(
            &["lib/shapes.rb", "app/json.rb"],
            &["lib"],
            "app/main.rb",
            &[
                import("require 'shapes'", "shapes"),
                import("require 'json'", "json"),
                import("require './json'", "json"),
            ],
        );
        assert_eq!(
            targets,
            [files("lib/shapes.rb"), ModuleTarget::External, files("app/json.rb")],
            "a gem is external; a literal path is relative"
        );
    }
}
