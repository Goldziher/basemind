//! The joins of the multi-file Starlark and Bash fixtures, run the way the scan runs them.
//!
//! A Starlark section's `load()` symbols bind to the exports of the file their label names, as the
//! binding stitch binds them; a Bash section's unbound commands bind to the functions of the scripts
//! it sources, as the `source` join binds them. The section paths place the files in directories.

use std::path::Path;

use super::{Joined, Resolved, line_of};
use crate::intel::module_resolver::{ModuleTarget, Probe};
use crate::intel::module_shell::ShellSources;
use crate::intel::module_shell::source_join::{Script, bind, closure};
use crate::intel::module_starlark::main_repository_file;
use crate::intel::resolver::ProbeSet;
use crate::lang::LangId;

/// Bind the references of every section the way its language's join binds them.
pub(super) fn join_sections(lang: LangId, resolved: &[Resolved]) -> Vec<Joined> {
    match lang {
        "starlark" => join_loads(resolved),
        _ => join_sources(lang, resolved),
    }
}

fn section_of<'a>(resolved: &'a [Resolved], path: &str) -> Option<&'a Resolved> {
    resolved.iter().find(|section| section.path == path)
}

fn join_loads(resolved: &[Resolved]) -> Vec<Joined> {
    let mut joined = Vec::new();
    for (index, section) in resolved.iter().enumerate() {
        for import in &section.refs.imports {
            let Some(target) = main_repository_file(&section.path, &import.specifier, &[])
                .and_then(|path| section_of(resolved, &path))
            else {
                continue;
            };
            let Some(export) = target
                .refs
                .exports
                .iter()
                .find(|export| Some(export.name.as_str()) == import.imported.as_deref())
            else {
                continue;
            };
            joined.extend(
                section
                    .refs
                    .intra
                    .iter()
                    .filter(|edge| edge.def_start == import.local_start)
                    .map(|edge| Joined {
                        section: index,
                        start: edge.use_start,
                        end: edge.use_end,
                        def_line: line_of(&target.masked, export.name_start),
                    }),
            );
        }
    }
    joined
}

fn sourced_by(lang: LangId, resolved: &[Resolved], section: &Resolved) -> Vec<String> {
    let Ok(l1) = crate::extract::l1::extract_l1(lang, section.masked.as_bytes()) else {
        return Vec::new();
    };
    let indexed = |rel: &str| section_of(resolved, rel).is_some();
    let mut probes = ProbeSet::default();
    ShellSources::default()
        .resolve(
            &mut Probe {
                root: Path::new("."),
                indexed: &indexed,
                probes: &mut probes,
            },
            &section.path,
            &l1.imports,
        )
        .into_iter()
        .filter_map(|import| match import.target {
            ModuleTarget::Files(files) => Some(files),
            _ => None,
        })
        .flatten()
        .collect()
}

fn join_sources(lang: LangId, resolved: &[Resolved]) -> Vec<Joined> {
    let mut joined = Vec::new();
    for (index, section) in resolved.iter().enumerate() {
        let levels = closure(&section.path, sourced_by(lang, resolved, section), &mut |file| {
            section_of(resolved, file).map_or_else(Script::default, |script| Script {
                exports: script.refs.exports.clone(),
                sourced: sourced_by(lang, resolved, script),
            })
        });
        for edge in bind(&section.refs.unbound, &levels) {
            let reference = section
                .refs
                .unbound
                .iter()
                .find(|reference| reference.start == edge.use_start)
                .expect("an edge is keyed on an unbound reference");
            let target = section_of(resolved, &edge.def).expect("an edge names a section");
            joined.push(Joined {
                section: index,
                start: reference.start,
                end: reference.end,
                def_line: line_of(&target.masked, edge.def_start),
            });
        }
    }
    joined
}
