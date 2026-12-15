//! Ruby `require` and `require_relative` resolution.
//!
//! `require_relative 'shapes'` reads the file beside the importer (Ruby adds `.rb`); `require
//! 'shapes'` searches the configured load paths (`[code_intel] ruby_load_paths`, `lib` by default)
//! and never the importer's own directory, matching Ruby's `$LOAD_PATH`. A literal path beginning
//! with `./` or `../` is relative even through `require`. Every candidate is recorded as a probe; a
//! `require` that matches no repository file is a gem or the standard library, so it is external
//! rather than unresolved.
//!
//! With the `code-intel-ruby` feature the module also holds Zeitwerk's constant-to-file mapping
//! ([`autoload_candidates`]): `Foo::BarBaz` is `foo/bar_baz.rb` under an autoload root
//! (`[code_intel] ruby_autoload_paths`), and the parent `foo.rb` holds a nested constant no file of
//! its own defines. The Ruby cross-file join of [`crate::intel::resolver`] probes these candidates.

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

/// The repo-relative files that may define `constant` (`Foo::BarBaz`), in the order they are
/// probed: for the whole path and then for each shorter prefix of it (a constant nested in a file
/// that Zeitwerk would not split out), every root in turn, each under the inflection Zeitwerk's
/// default inflector and ActiveSupport's `underscore` give (`html_parser`) and the all-lowercase
/// spelling an `inflect` acronym override produces (`htmlparser`).
#[cfg(feature = "code-intel-ruby")]
pub(crate) fn autoload_candidates(roots: &[String], constant: &str) -> Vec<String> {
    let segments: Vec<&str> = constant.split("::").filter(|segment| !segment.is_empty()).collect();
    let mut candidates: Vec<String> = Vec::new();
    for length in (1..=segments.len()).rev() {
        let prefix = &segments[..length];
        let mut spellings = vec![
            prefix
                .iter()
                .map(|segment| underscore(segment))
                .collect::<Vec<_>>()
                .join("/"),
        ];
        let lowered = prefix
            .iter()
            .map(|segment| segment.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join("/");
        if !spellings.contains(&lowered) {
            spellings.push(lowered);
        }
        for spelling in &spellings {
            for root in roots {
                let Some(base) = join_normalized(root, &format!("{spelling}.rb")) else {
                    continue;
                };
                if !candidates.contains(&base) {
                    candidates.push(base);
                }
            }
        }
    }
    candidates
}

/// ActiveSupport's `underscore` of one constant segment: a word break before an uppercase letter
/// that follows a lowercase letter or digit, and before the last capital of an acronym run that a
/// lowercase letter follows (`HTMLParser` is `html_parser`, `OAuth2Client` is `o_auth2_client`).
#[cfg(feature = "code-intel-ruby")]
pub(crate) fn underscore(segment: &str) -> String {
    let chars: Vec<char> = segment.chars().collect();
    let mut out = String::with_capacity(segment.len() + 4);
    for (index, &current) in chars.iter().enumerate() {
        if current.is_ascii_uppercase() {
            let previous = index.checked_sub(1).map(|before| chars[before]);
            let next = chars.get(index + 1).copied();
            let breaks = match previous {
                Some(before) if before.is_ascii_lowercase() || before.is_ascii_digit() => true,
                Some(before) if before.is_ascii_uppercase() => next.is_some_and(|after| after.is_ascii_lowercase()),
                _ => false,
            };
            if breaks {
                out.push('_');
            }
            out.push(current.to_ascii_lowercase());
        } else {
            out.push(current);
        }
    }
    out
}

#[cfg(all(test, feature = "code-intel-ruby"))]
mod autoload_tests {
    use super::*;

    fn roots(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_string()).collect()
    }

    #[test]
    fn underscore_follows_activesupport_including_acronyms() {
        for (constant, file) in [
            ("Invoice", "invoice"),
            ("BarBaz", "bar_baz"),
            ("HTMLParser", "html_parser"),
            ("APIClient", "api_client"),
            ("API", "api"),
            ("OAuth2Client", "o_auth2_client"),
            ("Base64Codec", "base64_codec"),
            ("V2", "v2"),
            ("XMLHTTPRequest", "xmlhttp_request"),
            ("Already_Snake", "already_snake"),
        ] {
            assert_eq!(underscore(constant), file, "{constant}");
        }
    }

    #[test]
    fn a_nested_constant_maps_to_its_directory_path_under_every_root_in_order() {
        let candidates = autoload_candidates(&roots(&["app/models", "lib"]), "Billing::InvoiceLine");
        assert_eq!(
            candidates,
            [
                "app/models/billing/invoice_line.rb",
                "lib/billing/invoice_line.rb",
                "app/models/billing/invoiceline.rb",
                "lib/billing/invoiceline.rb",
                "app/models/billing.rb",
                "lib/billing.rb",
            ]
        );
    }

    #[test]
    fn acronym_namespaces_keep_both_spellings() {
        let candidates = autoload_candidates(&roots(&["lib"]), "::HTMLParser::Node");
        assert_eq!(
            candidates,
            [
                "lib/html_parser/node.rb",
                "lib/htmlparser/node.rb",
                "lib/html_parser.rb",
                "lib/htmlparser.rb",
            ]
        );
    }

    #[test]
    fn a_trailing_slash_is_dropped_and_a_duplicate_candidate_is_kept_once() {
        assert_eq!(
            autoload_candidates(&roots(&["lib/", "lib"]), "Foo"),
            ["lib/foo.rb"],
            "a root spelled two ways probes one file"
        );
    }

    #[test]
    fn an_empty_constant_has_no_candidate() {
        assert!(autoload_candidates(&roots(&["lib"]), "::").is_empty());
    }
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
