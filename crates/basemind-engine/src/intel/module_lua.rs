//! Lua `require` resolution.
//!
//! `require("a.b")` names the module `a.b`; Lua's loader turns the dots into `/` and tries each
//! template of `package.path` in turn. The templates are `?.lua` and `?/init.lua` from the repository
//! root unless the repository's `.luarc.json` says otherwise: `runtime.path` replaces them and each
//! `workspace.library` directory adds `<dir>/?.lua` and `<dir>/?/init.lua`. A template outside the
//! repository (absolute, `~`, an unexpanded variable) is ignored. Every candidate and `.luarc.json`
//! are recorded as probes. A `require` matching no repository file is a rock or the standard library,
//! so it is external rather than unresolved.

use std::path::Path;

use serde_json::Value;

use crate::extract::Import;
use crate::index::keys::EdgeKinds;
use crate::intel::module_resolver::{ModuleImport, ModuleTarget, Probe, join_normalized};

/// The configuration file the templates are read from.
const LUARC: &str = ".luarc.json";

/// The editor's own spelling of the repository root inside a configured path.
const WORKSPACE_FOLDER: &str = "${workspaceFolder}/";

/// The templates Lua searches when `.luarc.json` sets none.
const DEFAULT_TEMPLATES: [&str; 2] = ["?.lua", "?/init.lua"];

/// Resolves Lua `require` calls with a literal module name.
#[derive(Debug, Default)]
pub struct LuaRequires {
    /// The templates of the repository, read from `.luarc.json` on the first `require`.
    templates: Option<Vec<String>>,
}

impl LuaRequires {
    pub(crate) fn resolve(&mut self, probe: &mut Probe<'_>, imports: &[Import]) -> Vec<ModuleImport> {
        if imports.is_empty() {
            return Vec::new();
        }
        probe.record(LUARC);
        let templates = self.templates.get_or_insert_with(|| load_templates(probe.root));
        imports
            .iter()
            .filter_map(|import| {
                let module = import.module.as_deref()?;
                Some(ModuleImport {
                    anchor: import.start_byte,
                    specifier: module.to_string(),
                    target: resolve_module(probe, templates, module),
                    kind: EdgeKinds::IMPORT,
                })
            })
            .collect()
    }
}

fn resolve_module(probe: &mut Probe<'_>, templates: &[String], module: &str) -> ModuleTarget {
    for candidate in candidates(templates, module) {
        if probe.indexed(&candidate) {
            return ModuleTarget::Files(vec![candidate]);
        }
    }
    ModuleTarget::External
}

/// The repo-relative files `module` may be, in the order the loader tries them. A name with an empty
/// segment (`a..b`) names no module.
fn candidates(templates: &[String], module: &str) -> Vec<String> {
    if module.split('.').any(str::is_empty) {
        return Vec::new();
    }
    let name = module.replace('.', "/");
    templates
        .iter()
        .filter_map(|template| join_normalized("", &template.replace('?', &name)))
        .collect()
}

/// The templates of the repository at `root`: `.luarc.json`'s, else the defaults.
fn load_templates(root: &Path) -> Vec<String> {
    let config = std::fs::read_to_string(root.join(LUARC))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let Some(config) = config else {
        return default_templates();
    };
    let mut templates = match setting(&config, "runtime", "path") {
        Some(paths) => paths
            .iter()
            .filter_map(|path| in_repository(path))
            .filter(|path| path.contains('?'))
            .collect(),
        None => default_templates(),
    };
    for dir in setting(&config, "workspace", "library")
        .unwrap_or_default()
        .iter()
        .filter_map(|dir| in_repository(dir))
    {
        let dir = dir.trim_end_matches('/');
        templates.extend(DEFAULT_TEMPLATES.iter().map(|template| format!("{dir}/{template}")));
    }
    templates
}

fn default_templates() -> Vec<String> {
    DEFAULT_TEMPLATES
        .iter()
        .map(|template| (*template).to_string())
        .collect()
}

/// The string list `.luarc.json` holds under `section.key`, spelled nested or as one dotted key.
fn setting<'a>(config: &'a Value, section: &str, key: &str) -> Option<Vec<&'a str>> {
    let value = config
        .get(section)
        .and_then(|section| section.get(key))
        .or_else(|| config.get(format!("{section}.{key}")))?;
    Some(value.as_array()?.iter().filter_map(Value::as_str).collect())
}

/// `path` relative to the repository root, `None` when it points outside the repository.
fn in_repository(path: &str) -> Option<String> {
    let path = path.strip_prefix(WORKSPACE_FOLDER).unwrap_or(path);
    (!path.starts_with(['/', '~']) && !path.contains("${")).then(|| path.to_string())
}

#[cfg(test)]
#[path = "module_lua_tests.rs"]
mod tests;
