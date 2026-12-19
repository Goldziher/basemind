//! Spike #827: Terraform address references resolved with `hcl-edit`.
//!
//! The stack-graph rules (`tsg/hcl.tsg`) bind a reference within one file and the module-directory
//! join ([`crate::intel::module_terraform`]) binds the rest. This module does both in one pass over
//! the files of a module directory, with the parse tree of `hcl-edit` instead of a rule set, so the
//! two can be graded against each other. It is measurement code: nothing in the resolve pass calls it.
//!
//! - **Declarations** are the top-level blocks: `var.x`, `local.x` (one per attribute of `locals`),
//!   `module.m`, `output.o`, `T.n` and `data.T.n`, anchored on the last label (the attribute name for
//!   a local), with the quotes of a string label left out.
//! - **References** are address chains read from every expression: `var.x`, `local.x`, `module.m`,
//!   `module.m.o`, `data.T.n`, `T.n` and the in-block roots `each`, `count` and `self`. A use span is
//!   the last step the address names (the `m` of `module.m`, the `o` of `module.m.o`), the root for
//!   `each`, `count` and `self`.
//! - **Binding** is by name within one directory (a name declared twice binds to both); `module.m.o`
//!   binds to the `output "o"` of the directory the `source` of `module "m"` names; `each`, `count`
//!   and `self` bind to the `for_each` or `count` attribute, or the name label, of the enclosing
//!   top-level block.
//!
//! A file `hcl-edit` rejects is reported in [`SpikeOutput::parse_failures`] and contributes nothing:
//! the production engine would keep the tree-sitter name matching for it.

use std::collections::BTreeMap;
use std::ops::Range;

use hcl_edit::Span;
use hcl_edit::expr::{Expression, TraversalOperator};
use hcl_edit::parser::parse_body;
use hcl_edit::structure::{Attribute, Block, BlockLabel};
use hcl_edit::visit::{Visit, visit_attr, visit_block, visit_expr};

use crate::intel::model::{ExportEdge, FileResolvedRefs, ResolvedEdge, UnboundRef};

/// A `.tf` file handed to the spike: its path relative to the corpus root, with `/` separators.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: String,
    pub text: String,
}

/// How far a reference reached to its declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeScope {
    /// The declaration is in the reference's own file (or the enclosing block, for `each`/`count`/`self`).
    SameFile,
    /// The declaration is in another file of the same module directory.
    SameModule,
    /// `module.m.o` reaching the `output "o"` of the module directory `m` names.
    ChildModule,
}

/// One resolved reference: a use span bound to a declaration span, in files named by path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpikeEdge {
    pub use_file: String,
    pub use_start: u32,
    pub use_end: u32,
    pub def_file: String,
    pub def_start: u32,
    pub def_end: u32,
    /// The address as written, for example `var.region` or `aws_s3_bucket.logs`.
    pub address: String,
    pub scope: EdgeScope,
}

/// A reference no declaration was found for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpikeUnbound {
    pub file: String,
    pub address: String,
    pub start: u32,
    pub end: u32,
}

/// What the spike found over a set of files.
#[derive(Debug, Default)]
pub struct SpikeOutput {
    pub edges: Vec<SpikeEdge>,
    pub unbound: Vec<SpikeUnbound>,
    /// Files `hcl-edit` could not parse, with the parser's message.
    pub parse_failures: Vec<(String, String)>,
    /// The per-file facts in the engine's model: exports, in-file edges, and the references left for
    /// the module join as unbound.
    pub facts: BTreeMap<String, FileResolvedRefs>,
}

#[derive(Debug, Clone)]
struct Decl {
    name: String,
    start: u32,
    end: u32,
}

#[derive(Debug, Clone)]
struct AddrRef {
    path: Vec<String>,
    start: u32,
    end: u32,
}

#[derive(Debug, Clone)]
struct ModuleSource {
    name: String,
    source: String,
}

/// Everything read from one file.
#[derive(Debug, Default)]
struct Scan {
    decls: Vec<Decl>,
    refs: Vec<AddrRef>,
    /// `each`, `count` and `self` edges, bound inside the file.
    owned: Vec<SpikeLocalEdge>,
    sources: Vec<ModuleSource>,
}

#[derive(Debug)]
struct SpikeLocalEdge {
    address: String,
    use_start: u32,
    use_end: u32,
    def_start: u32,
    def_end: u32,
}

/// Resolve the references of `files`, grouped into module directories by their parent path.
pub fn resolve(files: &[SourceFile]) -> SpikeOutput {
    let mut out = SpikeOutput::default();
    let mut dirs: BTreeMap<String, Vec<(&SourceFile, Scan)>> = BTreeMap::new();
    for file in files {
        match scan(&file.text) {
            Ok(scanned) => dirs
                .entry(parent(&file.path).to_string())
                .or_default()
                .push((file, scanned)),
            Err(message) => out.parse_failures.push((file.path.clone(), message)),
        }
    }
    for (dir, members) in &dirs {
        bind_directory(dir, members, &dirs, &mut out);
    }
    out
}

fn bind_directory(
    dir: &str,
    members: &[(&SourceFile, Scan)],
    dirs: &BTreeMap<String, Vec<(&SourceFile, Scan)>>,
    out: &mut SpikeOutput,
) {
    let declared = declarations(members);
    let sources: BTreeMap<&str, &str> = members
        .iter()
        .flat_map(|(_, scanned)| scanned.sources.iter())
        .map(|module| (module.name.as_str(), module.source.as_str()))
        .collect();
    for (file, scanned) in members {
        let mut facts = FileResolvedRefs::new("terraform");
        facts.exports = scanned
            .decls
            .iter()
            .map(|decl| ExportEdge {
                name: decl.name.clone(),
                name_start: decl.start,
            })
            .collect();
        for local in &scanned.owned {
            out.edges.push(SpikeEdge {
                use_file: file.path.clone(),
                use_start: local.use_start,
                use_end: local.use_end,
                def_file: file.path.clone(),
                def_start: local.def_start,
                def_end: local.def_end,
                address: local.address.clone(),
                scope: EdgeScope::SameFile,
            });
            facts.intra.push(ResolvedEdge {
                use_start: local.use_start,
                use_end: local.use_end,
                def_start: local.def_start,
                def_end: local.def_end,
            });
        }
        for reference in &scanned.refs {
            let address = reference.path.join(".");
            let targets = targets_of(reference, dir, &sources, &declared, dirs);
            if targets.is_empty() {
                if worth_reporting(reference) {
                    out.unbound.push(SpikeUnbound {
                        file: file.path.clone(),
                        address,
                        start: reference.start,
                        end: reference.end,
                    });
                }
                continue;
            }
            for (def_file, decl, scope) in targets {
                let scope = if def_file == file.path && scope == EdgeScope::SameModule {
                    EdgeScope::SameFile
                } else {
                    scope
                };
                if def_file == file.path {
                    facts.intra.push(ResolvedEdge {
                        use_start: reference.start,
                        use_end: reference.end,
                        def_start: decl.start,
                        def_end: decl.end,
                    });
                } else {
                    facts.unbound.push(UnboundRef {
                        path: reference.path.clone(),
                        start: reference.start,
                        end: reference.end,
                    });
                }
                out.edges.push(SpikeEdge {
                    use_file: file.path.clone(),
                    use_start: reference.start,
                    use_end: reference.end,
                    def_file,
                    def_start: decl.start,
                    def_end: decl.end,
                    address: address.clone(),
                    scope,
                });
            }
        }
        out.facts.insert(file.path.clone(), facts);
    }
}

type Declared<'a> = BTreeMap<&'a str, Vec<(&'a str, &'a Decl)>>;

fn declarations<'a>(members: &'a [(&'a SourceFile, Scan)]) -> Declared<'a> {
    let mut declared: Declared<'a> = BTreeMap::new();
    for (file, scanned) in members {
        for decl in &scanned.decls {
            declared
                .entry(decl.name.as_str())
                .or_default()
                .push((file.path.as_str(), decl));
        }
    }
    declared
}

fn targets_of(
    reference: &AddrRef,
    dir: &str,
    sources: &BTreeMap<&str, &str>,
    declared: &Declared<'_>,
    dirs: &BTreeMap<String, Vec<(&SourceFile, Scan)>>,
) -> Vec<(String, Decl, EdgeScope)> {
    let own = |name: &str, here: &Declared<'_>, in_dir: &str| -> Vec<(String, Decl, EdgeScope)> {
        here.get(name)
            .into_iter()
            .flatten()
            .map(|(path, decl)| {
                let scope = if in_dir == dir {
                    EdgeScope::SameModule
                } else {
                    EdgeScope::ChildModule
                };
                (path.to_string(), (*decl).clone(), scope)
            })
            .collect()
    };
    if reference.path.first().map(String::as_str) == Some("module") && reference.path.len() == 3 {
        let Some(source) = sources.get(reference.path[1].as_str()) else {
            return Vec::new();
        };
        let child = normalize(&join(dir, source));
        let Some(members) = dirs.get(&child) else {
            return Vec::new();
        };
        let child_declared = declarations(members);
        return own(&format!("output.{}", reference.path[2]), &child_declared, &child);
    }
    own(&reference.path.join("."), declared, dir)
}

/// Only an address that looks like a resource or data reference is worth listing when unbound: the
/// loop variable of a `for` expression has the same shape as `T.n` and no declaration.
fn worth_reporting(reference: &AddrRef) -> bool {
    match reference.path[0].as_str() {
        "var" | "local" | "module" | "data" => true,
        root => root.contains('_'),
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join(dir: &str, relative: &str) -> String {
    if dir.is_empty() {
        relative.to_string()
    } else {
        format!("{dir}/{relative}")
    }
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn scan(text: &str) -> Result<Scan, String> {
    let body = parse_body(text).map_err(|error| error.to_string())?;
    let mut walker = Walker {
        text,
        scan: Scan::default(),
        depth: 0,
        owner: None,
    };
    walker.visit_body(&body);
    Ok(walker.scan)
}

/// The top-level block being walked, with what `each`, `count` and `self` bind to.
struct Owner {
    kind: String,
    self_def: Option<(u32, u32)>,
    for_each: Option<(u32, u32)>,
    count: Option<(u32, u32)>,
    pending: Vec<(String, u32, u32)>,
}

struct Walker<'t> {
    text: &'t str,
    scan: Scan,
    depth: usize,
    owner: Option<Owner>,
}

impl Walker<'_> {
    fn range(&self, span: Option<Range<usize>>) -> Option<(u32, u32)> {
        let range = span?;
        let quoted = range.end - range.start >= 2
            && self.text.as_bytes().get(range.start) == Some(&b'"')
            && self.text.as_bytes().get(range.end - 1) == Some(&b'"');
        let (start, end) = if quoted {
            (range.start + 1, range.end - 1)
        } else {
            (range.start, range.end)
        };
        Some((u32::try_from(start).ok()?, u32::try_from(end).ok()?))
    }

    fn declare_block(&mut self, block: &Block) {
        let kind = block.ident.as_str();
        let labels: Vec<(&str, Option<Range<usize>>)> = block.labels.iter().map(label).collect();
        let name = match (kind, labels.as_slice()) {
            ("variable", [(name, _)]) => format!("var.{name}"),
            ("output", [(name, _)]) => format!("output.{name}"),
            ("module", [(name, _)]) => format!("module.{name}"),
            ("resource", [(kind, _), (name, _)]) => format!("{kind}.{name}"),
            ("data", [(kind, _), (name, _)]) => format!("data.{kind}.{name}"),
            _ => String::new(),
        };
        let last = labels.last().and_then(|(_, span)| self.range(span.clone()));
        if let (false, Some((start, end))) = (name.is_empty(), last) {
            self.scan.decls.push(Decl { name, start, end });
        }
        let self_def = if matches!(kind, "resource" | "data") {
            last
        } else {
            None
        };
        self.owner = Some(Owner {
            kind: kind.to_string(),
            self_def,
            for_each: None,
            count: None,
            pending: Vec::new(),
        });
    }

    fn finish_owner(&mut self) {
        let Some(owner) = self.owner.take() else { return };
        for (root, start, end) in owner.pending {
            let def = match root.as_str() {
                "each" => owner.for_each,
                "count" => owner.count,
                _ => owner.self_def,
            };
            if let Some((def_start, def_end)) = def {
                self.scan.owned.push(SpikeLocalEdge {
                    address: root,
                    use_start: start,
                    use_end: end,
                    def_start,
                    def_end,
                });
            }
        }
    }

    fn address(&mut self, root: &str, root_span: Option<Range<usize>>, steps: &[(String, Option<Range<usize>>)]) {
        match root {
            "each" | "count" | "self" => {
                let range = self.range(root_span);
                if let (Some(owner), Some((start, end))) = (self.owner.as_mut(), range) {
                    owner.pending.push((root.to_string(), start, end));
                }
            }
            "var" | "local" | "module" if !steps.is_empty() => {
                let take = if root == "module" { steps.len().min(2) } else { 1 };
                self.push_ref(root, &steps[..take]);
            }
            "data" if steps.len() >= 2 => self.push_ref(root, &steps[..2]),
            "path" | "terraform" | "var" | "local" | "module" | "data" => {}
            _ if !steps.is_empty() => self.push_ref(root, &steps[..1]),
            _ => {}
        }
    }

    fn push_ref(&mut self, root: &str, steps: &[(String, Option<Range<usize>>)]) {
        let Some((_, last)) = steps.last() else { return };
        let Some((start, end)) = self.range(last.clone()) else {
            return;
        };
        let mut path = vec![root.to_string()];
        path.extend(steps.iter().map(|(name, _)| name.clone()));
        self.scan.refs.push(AddrRef { path, start, end });
    }
}

fn label(label: &BlockLabel) -> (&str, Option<Range<usize>>) {
    match label {
        BlockLabel::String(text) => (text.as_str(), text.span()),
        BlockLabel::Ident(ident) => (ident.as_str(), ident.span()),
    }
}

impl Visit for Walker<'_> {
    fn visit_block(&mut self, node: &Block) {
        if self.depth == 0 {
            self.declare_block(node);
        }
        self.depth += 1;
        visit_block(self, node);
        self.depth -= 1;
        if self.depth == 0 {
            self.finish_owner();
        }
    }

    fn visit_attr(&mut self, node: &Attribute) {
        if self.depth == 1 {
            self.top_level_attribute(node);
        }
        visit_attr(self, node);
    }

    fn visit_expr(&mut self, node: &Expression) {
        match node {
            Expression::Variable(root) => self.address(root.as_str(), root.span(), &[]),
            Expression::Traversal(traversal) => {
                let Expression::Variable(root) = &traversal.expr else {
                    visit_expr(self, node);
                    return;
                };
                let steps: Vec<(String, Option<Range<usize>>)> = traversal
                    .operators
                    .iter()
                    .map_while(|operator| match operator.value() {
                        TraversalOperator::GetAttr(name) => Some((name.as_str().to_string(), name.span())),
                        _ => None,
                    })
                    .collect();
                self.address(root.as_str(), root.span(), &steps);
                for operator in &traversal.operators {
                    if let TraversalOperator::Index(index) = operator.value() {
                        self.visit_expr(index);
                    }
                }
            }
            _ => visit_expr(self, node),
        }
    }
}

impl Walker<'_> {
    /// An attribute directly inside a top-level block: a `locals` entry, a `module` source, or the
    /// `for_each` / `count` the in-block roots bind to.
    fn top_level_attribute(&mut self, node: &Attribute) {
        let key = node.key.as_str();
        let Some(kind) = self.owner.as_ref().map(|owner| owner.kind.clone()) else {
            return;
        };
        let span = self.range(node.key.span());
        match (kind.as_str(), key) {
            ("locals", _) => {
                if let Some((start, end)) = span {
                    self.scan.decls.push(Decl {
                        name: format!("local.{key}"),
                        start,
                        end,
                    });
                }
            }
            ("module", "source") => {
                if let Expression::String(source) = &node.value {
                    let name = self
                        .scan
                        .decls
                        .last()
                        .map(|decl| decl.name.trim_start_matches("module.").to_string());
                    self.scan.sources.extend(name.map(|name| ModuleSource {
                        name,
                        source: source.as_str().to_string(),
                    }));
                }
            }
            (_, "for_each") => self.set_owner(span, |owner| &mut owner.for_each),
            (_, "count") => self.set_owner(span, |owner| &mut owner.count),
            _ => {}
        }
    }

    fn set_owner(&mut self, span: Option<(u32, u32)>, slot: impl Fn(&mut Owner) -> &mut Option<(u32, u32)>) {
        if let Some(owner) = self.owner.as_mut() {
            *slot(owner) = span;
        }
    }
}

#[cfg(test)]
#[path = "hcl_spike_tests.rs"]
mod tests;
