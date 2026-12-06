//! PHP `use` resolution: PSR-4 roots from `composer.json`, then the namespace index.
//!
//! A `use Geometry\Shapes\Shape;` names a class, so the target file is the one holding it. The
//! nearest `composer.json` maps a namespace prefix to one or more source roots (`"App\\": "src/"`);
//! the longest matching prefix turns the class name into `<root>/<remainder>.php`. A class no
//! PSR-4 root maps falls back to the L1 namespace index, which knows the files declaring the
//! namespace. A class neither source places is a package dependency, so it is external; a
//! repository namespace that declares no such class is unresolved.
//!
//! `use function` and `use const` import a symbol, not a file, and are external. Every composer
//! manifest and candidate file consulted is recorded as a probe.

use ahash::AHashMap;

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_namespaces::{NamespaceIndex, namespace_target};
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join, parent_dir};
use crate::intel::resolver_io;

/// The manifest PHP's autoloader reads.
const MANIFEST: &str = "composer.json";

/// Resolves PHP `use` declarations through PSR-4 and the namespace index.
#[derive(Debug, Default)]
pub struct PhpNamespaces {
    /// Manifest path -> its PSR-4 roots; `None` when the manifest is missing or unreadable.
    composers: AHashMap<String, Option<Composer>>,
}

/// A composer manifest's PSR-4 roots: namespace prefix (with its trailing `\`) -> directories.
#[derive(Debug, Clone, Default)]
struct Composer {
    roots: Vec<(String, Vec<String>)>,
}

impl PhpNamespaces {
    pub(crate) fn resolve(
        &mut self,
        probe: &mut Probe<'_>,
        namespaces: &NamespaceIndex,
        importer: &str,
        imports: &[Import],
    ) -> Vec<ModuleImport> {
        let composer = self.composer_of(probe, importer);
        let composer = composer.as_ref();
        imports
            .iter()
            .filter_map(|import| {
                let specifier = import.module.as_deref()?;
                let target = if is_symbol_import(&import.raw) || specifier.contains('{') {
                    ModuleTarget::External
                } else {
                    composer
                        .and_then(|composer| psr4_target(probe, composer, specifier))
                        .unwrap_or_else(|| {
                            let parts = php_parts(specifier);
                            namespace_target(probe, namespaces, &parts, '\\', true)
                                .unwrap_or(ModuleTarget::External)
                        })
                };
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: specifier.to_string(),
                    target,
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }

    /// The nearest `composer.json` above `importer`, parsed once per pass.
    fn composer_of(&mut self, probe: &mut Probe<'_>, importer: &str) -> Option<Composer> {
        let mut dir = parent_dir(importer);
        loop {
            let manifest = join(dir, MANIFEST);
            probe.record(&manifest);
            let parsed = match self.composers.get(&manifest) {
                Some(known) => known.clone(),
                None => {
                    let parsed = resolver_io::read_to_string(&probe.root.join(&manifest), resolver_io::Coverage::Probed)
                        .ok()
                        .map(|text| Composer::parse(&text));
                    self.composers.insert(manifest.clone(), parsed.clone());
                    parsed
                }
            };
            if parsed.is_some() || dir.is_empty() {
                return parsed;
            }
            dir = parent_dir(dir);
        }
    }
}

/// Whether the import names a function or a constant rather than a class.
fn is_symbol_import(raw: &str) -> bool {
    let raw = raw.trim_start().strip_prefix("use").unwrap_or(raw).trim_start();
    raw.starts_with("function ") || raw.starts_with("const ")
}

/// The class' parts, without a leading or trailing `\` or an alias.
fn php_parts(specifier: &str) -> Vec<String> {
    specifier
        .split(" as ")
        .next()
        .unwrap_or(specifier)
        .trim()
        .trim_matches('\\')
        .split('\\')
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// The file a PSR-4 root maps `specifier` to, when it is indexed.
fn psr4_target(probe: &mut Probe<'_>, composer: &Composer, specifier: &str) -> Option<ModuleTarget> {
    let specifier = specifier.trim_start_matches('\\');
    for (prefix, dirs) in &composer.roots {
        let Some(remainder) = specifier.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let rel = remainder.replace('\\', "/");
        for dir in dirs {
            let file = [dir.trim_end_matches('/'), &rel].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("/");
            let candidate = format!("{file}.php");
            if probe.indexed(&candidate) {
                return Some(ModuleTarget::Files(vec![candidate]));
            }
        }
    }
    None
}

impl Composer {
    /// The PSR-4 roots of a `composer.json`, longest namespace prefix first.
    fn parse(text: &str) -> Self {
        let mut roots = Vec::new();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return Self::default();
        };
        for section in ["autoload", "autoload-dev"] {
            let Some(psr4) = value.get(section).and_then(|autoload| autoload.get("psr-4")) else {
                continue;
            };
            let Some(map) = psr4.as_object() else { continue };
            for (prefix, target) in map {
                let dirs = match target {
                    serde_json::Value::String(dir) => vec![dir.clone()],
                    serde_json::Value::Array(items) => items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect(),
                    _ => Vec::new(),
                };
                if !dirs.is_empty() {
                    roots.push((prefix.clone(), dirs));
                }
            }
        }
        roots.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
        Self { roots }
    }
}

#[cfg(test)]
mod tests {
    use ahash::AHashSet;

    use super::*;
    use crate::intel::resolver::ProbeSet;

    fn import(raw: &str, module: &str) -> Import {
        Import {
            module: Some(module.to_string()),
            raw: raw.to_string(),
            start_byte: 0,
            end_byte: 0,
        }
    }

    #[test]
    fn a_psr4_root_maps_the_class_to_its_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("composer.json"),
            r#"{"autoload":{"psr-4":{"Acme\\":"src/"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src/Models")).unwrap();
        std::fs::write(dir.path().join("src/Models/User.php"), "").unwrap();
        let files: AHashSet<String> = ["src/Models/User.php"].iter().map(|file| (*file).to_string()).collect();
        let lookup = |rel: &str| files.contains(rel);
        let mut probes = ProbeSet::default();
        let mut resolver = PhpNamespaces::default();
        let targets: Vec<ModuleTarget> = resolver
            .resolve(
                &mut Probe {
                    root: dir.path(),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                &NamespaceIndex::default(),
                "src/App.php",
                &[import("use Acme\\Models\\User;", "Acme\\Models\\User")],
            )
            .into_iter()
            .map(|import| import.target)
            .collect();
        assert_eq!(targets, [ModuleTarget::Files(vec!["src/Models/User.php".to_string()])]);
        assert!(probes.contains("composer.json"));
        assert!(probes.contains("src/Models/User.php"));
    }

    #[test]
    fn without_a_composer_root_the_namespace_index_finds_the_class() {
        let index = NamespaceIndex::from_rows(&[("lib/Shape.php", "Geometry\\Shapes", &["Shape"])]);
        let dir = tempfile::tempdir().unwrap();
        let files: AHashSet<String> = ["lib/Shape.php"].iter().map(|file| (*file).to_string()).collect();
        let lookup = |rel: &str| files.contains(rel);
        let mut probes = ProbeSet::default();
        let targets: Vec<ModuleTarget> = PhpNamespaces::default()
            .resolve(
                &mut Probe {
                    root: dir.path(),
                    indexed: &lookup,
                    probes: &mut probes,
                },
                &index,
                "lib/Arc.php",
                &[
                    import("use Geometry\\Shapes\\Shape;", "Geometry\\Shapes\\Shape"),
                    import("use function strlen;", "strlen"),
                    import("use Vendor\\Gone\\Thing;", "Vendor\\Gone\\Thing"),
                ],
            )
            .into_iter()
            .map(|import| import.target)
            .collect();
        assert_eq!(
            targets,
            [
                ModuleTarget::Files(vec!["lib/Shape.php".to_string()]),
                ModuleTarget::External,
                ModuleTarget::External,
            ]
        );
    }

}
