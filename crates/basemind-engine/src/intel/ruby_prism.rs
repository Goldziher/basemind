//! Ruby reference resolution on the `ruby-prism` parser (feature `code-intel-ruby`).
//!
//! basemind owns the resolver; prism only parses. [`crate::intel::ruby_prism_walk`] walks the tree
//! once and records locals, constants, definitions, method definitions, ancestors and calls, and
//! this module turns that record into the engine-independent facts of [`FileResolvedRefs`]:
//!
//! - a local read or write is an intra [`ResolvedEdge`] to the first binding of the name, through
//!   prism's own `depth`;
//! - a class, module or constant definition is an [`ExportEdge`] keyed by its fully qualified name
//!   (`Billing::Invoice`); a second definition of the name in the file, a reopened class, is an
//!   intra edge to the first;
//! - a constant is looked up through the lexical nesting (`module A; class B; X` tries `A::B::X`,
//!   `A::X`, then `X`), then through the in-file ancestors of the class around it. A name the file
//!   defines is an intra edge; any other name is an [`ImportEdge`] whose `specifier` and `imported`
//!   are the candidate fully qualified name, one per nesting level, innermost first, which the Ruby
//!   resolver ([`crate::intel::resolver`]) maps to its file through the Zeitwerk autoload paths;
//! - a class or module definition is also an import of its own name, so a class reopened in another
//!   file joins the file that defines it;
//! - methods are exports keyed `Class#method` (instance) and `Class.method` (singleton), `attr_*`
//!   included. A call with the implicit receiver or `self.` binds to the first method found along
//!   the class, its prepended and included modules and its superclass chain, as an intra edge when
//!   the file defines it and as an import of `Ancestor#method` when an ancestor or the class itself
//!   lives in another file.
//!
//! Out of scope: `method_missing`, `send`, `define_method` and calls on a receiver of a known type.
//! A file prism rejects, one it panics on and one over the size cap get no facts from this engine:
//! the caller answers with tree-sitter `locals` and records why.
//!
//! [`configure`] selects the engine for the process, like the other engines: the scan calls it once
//! before the resolve pass fans out.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

use ahash::AHashMap;

use crate::config::RubyResolver;
use crate::intel::model::{DegradedReason, ExportEdge, FileResolvedRefs, ImportEdge, ResolveEngine, ResolvedEdge};
use crate::intel::ruby_prism_walk::{self, Role, Walk, join};

/// The prism release the facts are computed with; part of the cache stamp so a bump recomputes them.
const PRISM_VERSION: &str = "2.3.0";

/// How many mixins and superclasses a method or constant lookup follows before it stops.
const MAX_CHAIN_DEPTH: usize = 12;

/// Constants Ruby itself defines. A use of one the file does not define is not a repository import.
const CORE_CONSTANTS: &[&str] = &[
    "Array",
    "ArgumentError",
    "BasicObject",
    "Class",
    "Comparable",
    "Complex",
    "Data",
    "Dir",
    "ENV",
    "Encoding",
    "Enumerable",
    "Enumerator",
    "Errno",
    "Exception",
    "FalseClass",
    "Fiber",
    "File",
    "Float",
    "FrozenError",
    "GC",
    "Hash",
    "IO",
    "IOError",
    "IndexError",
    "Integer",
    "Kernel",
    "KeyError",
    "LoadError",
    "Marshal",
    "MatchData",
    "Math",
    "Method",
    "Module",
    "Mutex",
    "NameError",
    "NilClass",
    "NoMethodError",
    "NotImplementedError",
    "Numeric",
    "Object",
    "ObjectSpace",
    "Proc",
    "Process",
    "Queue",
    "Random",
    "Range",
    "RangeError",
    "Rational",
    "Regexp",
    "RuntimeError",
    "Signal",
    "StandardError",
    "StopIteration",
    "String",
    "Struct",
    "Symbol",
    "SystemExit",
    "Thread",
    "Time",
    "TrueClass",
    "TypeError",
    "UnboundMethod",
    "ZeroDivisionError",
];

static PRISM_ENABLED: AtomicBool = AtomicBool::new(true);

/// Select the engine that resolves Ruby files for the rest of the process.
pub fn configure(resolver: RubyResolver) {
    PRISM_ENABLED.store(resolver == RubyResolver::Prism, Ordering::Relaxed);
}

/// Whether Ruby files resolve through prism.
pub fn enabled() -> bool {
    PRISM_ENABLED.load(Ordering::Relaxed)
}

/// The cache stamp of the Ruby engine: non-zero while prism resolves Ruby, `0` otherwise, so
/// switching the engine or bumping prism reads every cached Ruby blob as a miss.
pub fn stamp() -> u32 {
    stamp_for(enabled())
}

fn stamp_for(prism: bool) -> u32 {
    if !prism {
        return 0;
    }
    let digest = crate::intel::resolver_io::digest(format!("prism {PRISM_VERSION}").as_bytes());
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]).max(1)
}

/// Resolve a Ruby file's names. The error is why prism gave up on the file; the caller answers with
/// the tree-sitter facts and records it.
pub fn resolve(source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    let src = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if crate::intel::stackgraph::skips_stackgraph(src) {
        return Err(DegradedReason::NodeCap);
    }
    catch_unwind(AssertUnwindSafe(|| facts_of(source))).unwrap_or(Err(DegradedReason::Error))
}

fn facts_of(source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    let parsed = ruby_prism::parse(source);
    if parsed.errors().next().is_some() {
        return Err(DegradedReason::Error);
    }
    let walk = ruby_prism_walk::walk(&parsed.node());
    Ok(Resolution::new(&walk).finish())
}

/// What a constant or an ancestor names: a definition of this file, or the candidate fully
/// qualified names of a definition elsewhere, innermost nesting first.
#[derive(Debug, Clone)]
enum Target {
    Local(String),
    Remote(Vec<String>),
}

#[derive(Debug)]
struct Ancestor {
    role: Role,
    target: Target,
}

/// One class or module on a method lookup path; `instance` says which of its methods are looked up.
#[derive(Debug)]
struct Link {
    target: Target,
    instance: bool,
}

type Span = (u32, u32);

struct Resolution<'a> {
    walk: &'a Walk,
    declared: AHashMap<&'a str, Span>,
    methods: AHashMap<String, Span>,
    ancestors: AHashMap<String, Vec<Ancestor>>,
    out: FileResolvedRefs,
}

impl<'a> Resolution<'a> {
    fn new(walk: &'a Walk) -> Self {
        let mut out = FileResolvedRefs::new("ruby");
        out.engine = Some(ResolveEngine::Prism);
        out.intra.clone_from(&walk.intra);
        let mut resolution = Self {
            walk,
            declared: AHashMap::new(),
            methods: AHashMap::new(),
            ancestors: AHashMap::new(),
            out,
        };
        resolution.index_definitions();
        resolution.index_ancestors();
        resolution
    }

    fn finish(mut self) -> FileResolvedRefs {
        let walk = self.walk;
        for used in &walk.consts {
            self.resolve_const(used);
        }
        for call in &walk.calls {
            self.resolve_call(call);
        }
        self.out.intra.sort_by_key(|edge| edge.use_start);
        self.out.imports.sort_by_key(|import| import.local_start);
        self.out
    }

    /// Exports and the table of what the file defines. A name defined again is an intra edge to its
    /// first definition; a class or module is also an import of its own name for the file that
    /// defines it first elsewhere.
    fn index_definitions(&mut self) {
        let walk = self.walk;
        for declaration in &walk.declarations {
            let span = (declaration.start, declaration.end);
            let first = self.declared.get(declaration.fqn.as_str()).copied();
            match first {
                Some(first) => self.edge(span, first),
                None => {
                    self.declared.insert(declaration.fqn.as_str(), span);
                    self.out.exports.push(ExportEdge {
                        name: declaration.fqn.clone(),
                        name_start: declaration.start,
                    });
                    if declaration.kind == ruby_prism_walk::DeclKind::Namespace {
                        self.out
                            .imports
                            .push(import_of(declaration.start, &declaration.fqn, &declaration.fqn));
                    }
                }
            }
        }
        for method in &walk.methods {
            let key = method_key(&method.owner, method.instance, &method.name);
            if self.methods.contains_key(&key) {
                continue;
            }
            self.methods.insert(key.clone(), (method.start, method.end));
            self.out.exports.push(ExportEdge {
                name: key,
                name_start: method.start,
            });
        }
    }

    fn index_ancestors(&mut self) {
        let walk = self.walk;
        for heritage in &walk.heritage {
            let used = &walk.consts[heritage.const_use];
            let names: Vec<&str> = used.segments.iter().map(|segment| segment.name.as_str()).collect();
            let target = self.target_of(used.frame, used.absolute, &names, false);
            self.ancestors
                .entry(heritage.owner.clone())
                .or_default()
                .push(Ancestor {
                    role: heritage.role,
                    target,
                });
        }
    }

    fn edge(&mut self, (use_start, use_end): Span, (def_start, def_end): Span) {
        self.out.intra.push(ResolvedEdge {
            use_start,
            use_end,
            def_start,
            def_end,
        });
    }

    /// The namespaces a constant written in `frame` is looked up in, innermost first, ending with
    /// the top level (`""`).
    fn crefs(&self, frame: Option<usize>, absolute: bool) -> Vec<String> {
        let mut crefs = Vec::new();
        if !absolute {
            let mut at = frame;
            while let Some(index) = at {
                let frame = &self.walk.frames[index];
                if !frame.singleton && !frame.fqn.is_empty() {
                    crefs.push(frame.fqn.clone());
                }
                at = frame.parent;
            }
        }
        crefs.push(String::new());
        crefs
    }

    /// The constant `names` written in `frame`. The first name is looked up lexically, then (with
    /// `ancestors`) through the in-file ancestors of the class around it; the rest are members of it.
    fn target_of(&self, frame: Option<usize>, absolute: bool, names: &[&str], ancestors: bool) -> Target {
        let crefs = self.crefs(frame, absolute);
        let first = names[0];
        let tail = names.join("::");
        let lexical = crefs
            .iter()
            .find(|cref| self.declared.contains_key(join(&[cref.as_str(), first]).as_str()))
            .cloned();
        let pick = lexical.or_else(|| {
            if ancestors {
                self.ancestor_of(frame, first)
            } else {
                None
            }
        });
        match pick {
            Some(cref) => {
                let full = join(&[cref.as_str(), tail.as_str()]);
                if self.declared.contains_key(full.as_str()) {
                    Target::Local(full)
                } else {
                    Target::Remote(vec![full])
                }
            }
            None => Target::Remote(crefs.iter().map(|cref| join(&[cref.as_str(), tail.as_str()])).collect()),
        }
    }

    /// The in-file ancestor of the class around `frame` that defines the constant `first`.
    fn ancestor_of(&self, frame: Option<usize>, first: &str) -> Option<String> {
        let owner = self.walk.frames[frame?].fqn.as_str();
        let mut links = Vec::new();
        self.chain(owner, true, 0, &mut links);
        links.into_iter().find_map(|link| match link.target {
            Target::Local(name) if self.declared.contains_key(join(&[name.as_str(), first]).as_str()) => Some(name),
            _ => None,
        })
    }

    fn resolve_const(&mut self, used: &ruby_prism_walk::ConstUse) {
        let names: Vec<&str> = used.segments.iter().map(|segment| segment.name.as_str()).collect();
        let core = !used.absolute && CORE_CONSTANTS.contains(&names[0]);
        for (index, segment) in used.segments.iter().enumerate() {
            match self.target_of(used.frame, used.absolute, &names[..=index], true) {
                Target::Local(fqn) => {
                    if let Some(def) = self.declared.get(fqn.as_str()).copied() {
                        self.edge((segment.start, segment.end), def);
                    }
                }
                Target::Remote(_) if core => {}
                Target::Remote(candidates) => {
                    for candidate in candidates {
                        self.out.imports.push(import_of(segment.start, &candidate, &candidate));
                    }
                }
            }
        }
    }

    /// The classes and modules a method lookup on `owner` visits, in order: for an instance, the
    /// prepended modules, the class, the included modules and the superclass chain; for the class
    /// itself, its singleton methods, the extended modules and the superclass's singleton methods.
    fn chain(&self, owner: &str, instance: bool, depth: usize, links: &mut Vec<Link>) {
        if depth > MAX_CHAIN_DEPTH {
            return;
        }
        let list = self.ancestors.get(owner).map(Vec::as_slice).unwrap_or_default();
        let of_role = |role: Role| list.iter().rev().filter(move |ancestor| ancestor.role == role);
        let own = || Link {
            target: Target::Local(owner.to_string()),
            instance,
        };
        if instance {
            for ancestor in of_role(Role::Prepend) {
                self.follow(&ancestor.target, true, depth, links);
            }
            links.push(own());
            for ancestor in of_role(Role::Include) {
                self.follow(&ancestor.target, true, depth, links);
            }
        } else {
            links.push(own());
            for ancestor in of_role(Role::Extend) {
                self.follow(&ancestor.target, true, depth, links);
            }
        }
        for ancestor in of_role(Role::Superclass) {
            self.follow(&ancestor.target, instance, depth, links);
        }
    }

    fn follow(&self, target: &Target, instance: bool, depth: usize, links: &mut Vec<Link>) {
        match target {
            Target::Local(name) => self.chain(name, instance, depth + 1, links),
            Target::Remote(_) => links.push(Link {
                target: target.clone(),
                instance,
            }),
        }
    }

    fn resolve_call(&mut self, call: &ruby_prism_walk::CallUse) {
        let mut links = Vec::new();
        self.chain(&call.owner, call.instance, 0, &mut links);
        links.push(Link {
            target: Target::Local("Object".to_string()),
            instance: true,
        });
        let mut elsewhere: Vec<(String, String)> = Vec::new();
        for link in links {
            match link.target {
                Target::Local(owner) => {
                    let key = method_key(&owner, link.instance, &call.name);
                    if let Some(&def) = self.methods.get(&key) {
                        self.edge((call.start, call.end), def);
                        return;
                    }
                    if owner == call.owner && owner != "Object" {
                        elsewhere.push((owner, key));
                    }
                }
                Target::Remote(candidates) => {
                    for candidate in candidates {
                        let key = method_key(&candidate, link.instance, &call.name);
                        elsewhere.push((candidate, key));
                    }
                }
            }
        }
        for (specifier, key) in elsewhere {
            self.out.imports.push(ImportEdge {
                local: call.name.clone(),
                specifier,
                imported: Some(key),
                is_type: false,
                local_start: call.start,
                module_only: false,
            });
        }
    }
}

fn method_key(owner: &str, instance: bool, name: &str) -> String {
    let separator = if instance { '#' } else { '.' };
    format!("{owner}{separator}{name}")
}

fn import_of(start: u32, specifier: &str, imported: &str) -> ImportEdge {
    ImportEdge {
        local: imported.to_string(),
        specifier: specifier.to_string(),
        imported: Some(imported.to_string()),
        is_type: false,
        local_start: start,
        module_only: false,
    }
}

#[cfg(test)]
#[path = "ruby_prism_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ruby_prism_golden_tests.rs"]
mod golden;

#[cfg(test)]
#[path = "ruby_prism_gate_tests.rs"]
mod gate;

#[cfg(test)]
#[path = "ruby_prism_budget_tests.rs"]
mod budget;
