//! The syntax walk of the Ruby engine ([`crate::intel::ruby_prism`]): one pass over prism's tree
//! that binds locals as it goes and records everything the later passes need, as owned data.
//!
//! Locals are bound here because prism has already done the scoping: every local read or write
//! carries the number of scopes (`depth`) between the use and the scope that owns the name, so a
//! stack of scopes is enough. A `def`, `class`, `module`, `class << self` and the program are hard
//! scopes; a block or lambda is a scope too, and its `depth` counts it.
//!
//! Constants, definitions, method definitions, ancestors and calls are recorded with their lexical
//! [`Frame`] and resolved by [`crate::intel::ruby_prism`] once the whole file has been seen, so a
//! use that precedes its definition binds the same as one that follows it.

use ahash::AHashMap;
use ruby_prism::{
    BlockLocalVariableNode, BlockNode, BlockParameterNode, CallNode, ClassNode, ConstantOrWriteNode, ConstantPathNode,
    ConstantReadNode, ConstantWriteNode, DefNode, KeywordRestParameterNode, LambdaNode, LocalVariableAndWriteNode,
    LocalVariableOperatorWriteNode, LocalVariableOrWriteNode, LocalVariableReadNode, LocalVariableTargetNode,
    LocalVariableWriteNode, ModuleNode, Node, OptionalKeywordParameterNode, OptionalParameterNode, ProgramNode,
    RequiredKeywordParameterNode, RequiredParameterNode, RestParameterNode, SingletonClassNode, Visit,
};

use crate::intel::model::ResolvedEdge;

/// One segment of a written constant path, with the span of its identifier.
#[derive(Debug, Clone)]
pub(super) struct Segment {
    pub name: String,
    pub start: u32,
    pub end: u32,
}

/// A lexical namespace: the body of a `class`, `module` or `class << self`.
#[derive(Debug)]
pub(super) struct Frame {
    /// The fully qualified name of the class or module; empty when the path is not a plain
    /// constant path. A `class << self` frame has the name of the class around it.
    pub fqn: String,
    pub singleton: bool,
    pub parent: Option<usize>,
}

/// A constant read, written as `A`, `A::B` or `::A::B`.
#[derive(Debug)]
pub(super) struct ConstUse {
    pub segments: Vec<Segment>,
    pub absolute: bool,
    pub frame: Option<usize>,
}

/// The kind of definition a [`Declaration`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeclKind {
    /// A `class` or `module`: a name another file may reopen.
    Namespace,
    /// A constant assignment.
    Constant,
}

/// A class, module or constant the file defines.
#[derive(Debug)]
pub(super) struct Declaration {
    pub fqn: String,
    pub kind: DeclKind,
    pub start: u32,
    pub end: u32,
}

/// A method the file defines on `owner`; `instance` is `false` for a singleton method.
#[derive(Debug)]
pub(super) struct MethodDecl {
    pub owner: String,
    pub instance: bool,
    pub name: String,
    pub start: u32,
    pub end: u32,
}

/// How an ancestor reaches its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Superclass,
    Include,
    Prepend,
    Extend,
}

/// An ancestor of `owner`: a superclass or a module it includes, prepends or extends, as the
/// [`ConstUse`] that names it.
#[derive(Debug)]
pub(super) struct Heritage {
    pub owner: String,
    pub role: Role,
    pub const_use: usize,
}

/// A call with the implicit receiver or `self.`: it targets a method of the class around it.
#[derive(Debug)]
pub(super) struct CallUse {
    pub name: String,
    pub start: u32,
    pub end: u32,
    /// The class or module the call sits in; `Object` at the top level.
    pub owner: String,
    /// Whether `self` is an instance of `owner` (inside an instance method) or `owner` itself.
    pub instance: bool,
}

/// Everything the walk recorded about one file.
#[derive(Debug, Default)]
pub(super) struct Walk {
    pub intra: Vec<ResolvedEdge>,
    pub frames: Vec<Frame>,
    pub consts: Vec<ConstUse>,
    pub declarations: Vec<Declaration>,
    pub methods: Vec<MethodDecl>,
    pub heritage: Vec<Heritage>,
    pub calls: Vec<CallUse>,
}

#[derive(Default)]
struct Scope {
    defs: AHashMap<Vec<u8>, (u32, u32)>,
}

/// Where `self` points while a body is walked.
#[derive(Clone, Copy)]
struct SelfKind {
    instance: bool,
}

/// Names whose implicit-receiver calls are Kernel or Module macros, never methods of the class.
const KERNEL_CALLS: &[&str] = &[
    "attr_accessor",
    "attr_reader",
    "attr_writer",
    "catch",
    "extend",
    "format",
    "include",
    "lambda",
    "loop",
    "module_function",
    "p",
    "prepend",
    "print",
    "private",
    "private_constant",
    "proc",
    "protected",
    "public",
    "puts",
    "raise",
    "require",
    "require_relative",
    "sprintf",
    "throw",
];

pub(super) struct Walker {
    out: Walk,
    scopes: Vec<Scope>,
    frame: Option<usize>,
    selves: Vec<SelfKind>,
}

/// Walk `root` and return what it recorded.
pub(super) fn walk(root: &Node<'_>) -> Walk {
    let mut walker = Walker {
        out: Walk::default(),
        scopes: Vec::new(),
        frame: None,
        selves: vec![SelfKind { instance: true }],
    };
    walker.visit(root);
    walker.out
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl Walker {
    /// The innermost namespace that is not a `class << self` body, as a frame index.
    fn namespace_frame(&self) -> Option<usize> {
        let mut at = self.frame;
        while let Some(index) = at {
            let frame = &self.out.frames[index];
            if !frame.singleton {
                return Some(index);
            }
            at = frame.parent;
        }
        None
    }

    /// The fully qualified name of the namespace around the walk; empty at the top level.
    fn namespace(&self) -> &str {
        self.namespace_frame()
            .map_or("", |index| self.out.frames[index].fqn.as_str())
    }

    /// The class or module methods and calls here belong to: `Object` at the top level.
    fn owner(&self) -> String {
        match self.namespace() {
            "" => "Object".to_string(),
            fqn => fqn.to_string(),
        }
    }

    fn with_scope(&mut self, body: impl FnOnce(&mut Self)) {
        self.scopes.push(Scope::default());
        body(self);
        self.scopes.pop();
    }

    fn with_frame(&mut self, fqn: String, singleton: bool, instance: bool, body: impl FnOnce(&mut Self)) {
        let parent = self.frame;
        self.out.frames.push(Frame { fqn, singleton, parent });
        self.frame = Some(self.out.frames.len() - 1);
        self.selves.push(SelfKind { instance });
        self.with_scope(body);
        self.selves.pop();
        self.frame = parent;
    }

    /// Record `name` as a local of the innermost scope.
    fn define(&mut self, name: &[u8], start: u32, end: u32) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.defs.entry(name.to_vec()).or_insert((start, end));
        }
    }

    /// A write or a read of the local `name`, `depth` scopes up: an edge to its first definition, or
    /// the definition itself when this is the first.
    fn local(&mut self, name: &[u8], depth: u32, start: u32, end: u32, defines: bool) {
        let Some(index) = self
            .scopes
            .len()
            .checked_sub(1)
            .and_then(|top| top.checked_sub(depth as usize))
        else {
            return;
        };
        let scope = &mut self.scopes[index];
        match scope.defs.get(name) {
            Some(&(def_start, def_end)) => self.out.intra.push(ResolvedEdge {
                use_start: start,
                use_end: end,
                def_start,
                def_end,
            }),
            None if defines => {
                scope.defs.insert(name.to_vec(), (start, end));
            }
            None => {}
        }
    }

    fn const_use(&mut self, segments: Vec<Segment>, absolute: bool) -> usize {
        self.out.consts.push(ConstUse {
            segments,
            absolute,
            frame: self.namespace_frame(),
        });
        self.out.consts.len() - 1
    }

    fn declare(&mut self, fqn: String, kind: DeclKind, start: u32, end: u32) {
        self.out.declarations.push(Declaration { fqn, kind, start, end });
    }

    fn method(&mut self, name: String, instance: bool, start: u32, end: u32) {
        let owner = self.owner();
        self.out.methods.push(MethodDecl {
            owner,
            instance,
            name,
            start,
            end,
        });
    }

    /// A class or module: its name is a definition and its leading path segments are uses. Returns
    /// the fully qualified name, empty when the path is dynamic.
    fn namespace_definition(&mut self, path: &Node<'_>, kind: DeclKind) -> String {
        let Some((absolute, mut segments)) = flatten(path) else {
            return String::new();
        };
        let last = segments.pop().expect("a flattened path has a segment");
        let outer = if absolute { "" } else { self.namespace() };
        let prefix: Vec<&str> = segments.iter().map(|segment| segment.name.as_str()).collect();
        let fqn = join(&[outer, prefix.join("::").as_str(), last.name.as_str()]);
        if !segments.is_empty() {
            self.const_use(segments, absolute);
        }
        self.declare(fqn.clone(), kind, last.start, last.end);
        fqn
    }

    /// The ancestor `node` names, recorded against `owner` when it is a constant.
    fn ancestor(&mut self, owner: &str, role: Role, node: &Node<'_>) {
        let before = self.out.consts.len();
        self.visit(node);
        let named = self.out.consts[before..].iter().position(|used| is_path_of(node, used));
        if let Some(offset) = named {
            self.out.heritage.push(Heritage {
                owner: owner.to_string(),
                role,
                const_use: before + offset,
            });
        }
    }

    /// Whether the walk is inside a `class << self` body.
    fn in_singleton(&self) -> bool {
        self.frame.is_some_and(|index| self.out.frames[index].singleton)
    }

    /// `attr_reader`, `attr_writer` and `attr_accessor` define methods at their symbol arguments.
    fn attributes(&mut self, call: &CallNode<'_>, name: &str) {
        let Some(arguments) = call.arguments() else { return };
        let instance = !self.in_singleton();
        for argument in arguments.arguments().iter() {
            let Some(symbol) = argument.as_symbol_node() else {
                continue;
            };
            let written = text(symbol.unescaped());
            let location = symbol.location();
            let (start, end) = (location.start() + 1, location.end());
            if name != "attr_writer" {
                self.method(written.clone(), instance, start, end);
            }
            if name != "attr_reader" {
                self.method(format!("{written}="), instance, start, end);
            }
        }
    }
}

/// The segments of a constant read or path, outermost first, and whether it starts with `::`.
/// `None` when the path hangs off an expression (`foo::Bar`).
fn flatten(node: &Node<'_>) -> Option<(bool, Vec<Segment>)> {
    if let Some(read) = node.as_constant_read_node() {
        let location = read.location();
        return Some((
            false,
            vec![Segment {
                name: text(read.name().as_slice()),
                start: location.start(),
                end: location.end(),
            }],
        ));
    }
    let mut path = node.as_constant_path_node()?;
    let mut segments = Vec::new();
    let absolute = loop {
        let name = path.name()?;
        let location = path.name_loc();
        segments.push(Segment {
            name: text(name.as_slice()),
            start: location.start(),
            end: location.end(),
        });
        match path.parent() {
            None => break true,
            Some(parent) => {
                if let Some(read) = parent.as_constant_read_node() {
                    let location = read.location();
                    segments.push(Segment {
                        name: text(read.name().as_slice()),
                        start: location.start(),
                        end: location.end(),
                    });
                    break false;
                }
                path = parent.as_constant_path_node()?;
            }
        }
    };
    segments.reverse();
    Some((absolute, segments))
}

/// Whether `used` was recorded for the constant `node` itself.
fn is_path_of(node: &Node<'_>, used: &ConstUse) -> bool {
    used.segments
        .last()
        .is_some_and(|last| last.end == node.location().end())
}

/// `parts` joined with `::`, empty parts skipped.
pub(super) fn join(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("::")
}

impl<'pr> Visit<'pr> for Walker {
    fn visit_program_node(&mut self, node: &ProgramNode<'pr>) {
        self.with_scope(|walker| ruby_prism::visit_program_node(walker, node));
    }

    fn visit_block_node(&mut self, node: &BlockNode<'pr>) {
        self.with_scope(|walker| ruby_prism::visit_block_node(walker, node));
    }

    fn visit_lambda_node(&mut self, node: &LambdaNode<'pr>) {
        self.with_scope(|walker| ruby_prism::visit_lambda_node(walker, node));
    }

    fn visit_class_node(&mut self, node: &ClassNode<'pr>) {
        let fqn = self.namespace_definition(&node.constant_path(), DeclKind::Namespace);
        if let Some(superclass) = node.superclass() {
            self.ancestor(&fqn, Role::Superclass, &superclass);
        }
        self.with_frame(fqn, false, false, |walker| {
            if let Some(body) = node.body() {
                walker.visit(&body);
            }
        });
    }

    fn visit_module_node(&mut self, node: &ModuleNode<'pr>) {
        let fqn = self.namespace_definition(&node.constant_path(), DeclKind::Namespace);
        self.with_frame(fqn, false, false, |walker| {
            if let Some(body) = node.body() {
                walker.visit(&body);
            }
        });
    }

    fn visit_singleton_class_node(&mut self, node: &SingletonClassNode<'pr>) {
        self.visit(&node.expression());
        let fqn = self.namespace().to_string();
        self.with_frame(fqn, true, false, |walker| {
            if let Some(body) = node.body() {
                walker.visit(&body);
            }
        });
    }

    fn visit_def_node(&mut self, node: &DefNode<'pr>) {
        let receiver = node.receiver();
        if let Some(receiver) = &receiver {
            self.visit(receiver);
        }
        let location = node.name_loc();
        let singleton_body = self.in_singleton();
        let own_receiver = receiver.as_ref().is_some_and(|node| node.as_self_node().is_some());
        if receiver.is_none() || own_receiver {
            self.method(
                text(node.name().as_slice()),
                receiver.is_none() && !singleton_body,
                location.start(),
                location.end(),
            );
        }
        let instance = receiver.is_none() && !singleton_body;
        self.selves.push(SelfKind { instance });
        self.with_scope(|walker| {
            if let Some(parameters) = node.parameters() {
                walker.visit_parameters_node(&parameters);
            }
            if let Some(body) = node.body() {
                walker.visit(&body);
            }
        });
        self.selves.pop();
    }

    fn visit_required_parameter_node(&mut self, node: &RequiredParameterNode<'pr>) {
        let location = node.location();
        self.define(node.name().as_slice(), location.start(), location.end());
    }

    fn visit_optional_parameter_node(&mut self, node: &OptionalParameterNode<'pr>) {
        let location = node.name_loc();
        self.define(node.name().as_slice(), location.start(), location.end());
        ruby_prism::visit_optional_parameter_node(self, node);
    }

    fn visit_rest_parameter_node(&mut self, node: &RestParameterNode<'pr>) {
        if let (Some(name), Some(location)) = (node.name(), node.name_loc()) {
            self.define(name.as_slice(), location.start(), location.end());
        }
    }

    fn visit_keyword_rest_parameter_node(&mut self, node: &KeywordRestParameterNode<'pr>) {
        if let (Some(name), Some(location)) = (node.name(), node.name_loc()) {
            self.define(name.as_slice(), location.start(), location.end());
        }
    }

    fn visit_block_parameter_node(&mut self, node: &BlockParameterNode<'pr>) {
        if let (Some(name), Some(location)) = (node.name(), node.name_loc()) {
            self.define(name.as_slice(), location.start(), location.end());
        }
    }

    fn visit_required_keyword_parameter_node(&mut self, node: &RequiredKeywordParameterNode<'pr>) {
        let location = node.name_loc();
        self.define(node.name().as_slice(), location.start(), location.end());
    }

    fn visit_optional_keyword_parameter_node(&mut self, node: &OptionalKeywordParameterNode<'pr>) {
        let location = node.name_loc();
        self.define(node.name().as_slice(), location.start(), location.end());
        ruby_prism::visit_optional_keyword_parameter_node(self, node);
    }

    fn visit_block_local_variable_node(&mut self, node: &BlockLocalVariableNode<'pr>) {
        let location = node.location();
        self.define(node.name().as_slice(), location.start(), location.end());
    }

    fn visit_local_variable_read_node(&mut self, node: &LocalVariableReadNode<'pr>) {
        let location = node.location();
        self.local(
            node.name().as_slice(),
            node.depth(),
            location.start(),
            location.end(),
            false,
        );
    }

    fn visit_local_variable_write_node(&mut self, node: &LocalVariableWriteNode<'pr>) {
        let location = node.name_loc();
        self.local(
            node.name().as_slice(),
            node.depth(),
            location.start(),
            location.end(),
            true,
        );
        ruby_prism::visit_local_variable_write_node(self, node);
    }

    fn visit_local_variable_or_write_node(&mut self, node: &LocalVariableOrWriteNode<'pr>) {
        let location = node.name_loc();
        self.local(
            node.name().as_slice(),
            node.depth(),
            location.start(),
            location.end(),
            true,
        );
        ruby_prism::visit_local_variable_or_write_node(self, node);
    }

    fn visit_local_variable_and_write_node(&mut self, node: &LocalVariableAndWriteNode<'pr>) {
        let location = node.name_loc();
        self.local(
            node.name().as_slice(),
            node.depth(),
            location.start(),
            location.end(),
            true,
        );
        ruby_prism::visit_local_variable_and_write_node(self, node);
    }

    fn visit_local_variable_operator_write_node(&mut self, node: &LocalVariableOperatorWriteNode<'pr>) {
        let location = node.name_loc();
        self.local(
            node.name().as_slice(),
            node.depth(),
            location.start(),
            location.end(),
            true,
        );
        ruby_prism::visit_local_variable_operator_write_node(self, node);
    }

    fn visit_local_variable_target_node(&mut self, node: &LocalVariableTargetNode<'pr>) {
        let location = node.location();
        self.local(
            node.name().as_slice(),
            node.depth(),
            location.start(),
            location.end(),
            true,
        );
    }

    fn visit_constant_read_node(&mut self, node: &ConstantReadNode<'pr>) {
        let location = node.location();
        let segment = Segment {
            name: text(node.name().as_slice()),
            start: location.start(),
            end: location.end(),
        };
        self.const_use(vec![segment], false);
    }

    fn visit_constant_path_node(&mut self, node: &ConstantPathNode<'pr>) {
        match flatten(&node.as_node()) {
            Some((absolute, segments)) => {
                self.const_use(segments, absolute);
            }
            None => ruby_prism::visit_constant_path_node(self, node),
        }
    }

    fn visit_constant_write_node(&mut self, node: &ConstantWriteNode<'pr>) {
        self.constant_definition(node.name().as_slice(), node.name_loc().start(), node.name_loc().end());
        ruby_prism::visit_constant_write_node(self, node);
    }

    fn visit_constant_or_write_node(&mut self, node: &ConstantOrWriteNode<'pr>) {
        self.constant_definition(node.name().as_slice(), node.name_loc().start(), node.name_loc().end());
        ruby_prism::visit_constant_or_write_node(self, node);
    }

    fn visit_call_node(&mut self, node: &CallNode<'pr>) {
        let receiver = node.receiver();
        let implicit = receiver.as_ref().is_none_or(|node| node.as_self_node().is_some());
        let name = text(node.name().as_slice());
        if implicit
            && !KERNEL_CALLS.contains(&name.as_str())
            && let Some(message) = node.message_loc()
        {
            let instance = self.selves.last().is_some_and(|kind| kind.instance);
            self.out.calls.push(CallUse {
                name: name.clone(),
                start: message.start(),
                end: message.end(),
                owner: self.owner(),
                instance,
            });
        }
        ruby_prism::visit_call_node(self, node);
        if receiver.is_none() {
            self.macro_call(node, &name);
        }
    }
}

impl Walker {
    fn constant_definition(&mut self, name: &[u8], start: u32, end: u32) {
        let fqn = join(&[self.namespace(), text(name).as_str()]);
        self.declare(fqn, DeclKind::Constant, start, end);
    }

    /// The Module macros of a class body. They are recorded after the arguments were walked as
    /// ordinary expressions, so the constants `include M` names already hold their [`ConstUse`].
    fn macro_call(&mut self, node: &CallNode<'_>, name: &str) {
        let role = match name {
            "include" => Role::Include,
            "prepend" => Role::Prepend,
            "extend" => Role::Extend,
            "attr_reader" | "attr_writer" | "attr_accessor" => return self.attributes(node, name),
            _ => return,
        };
        let owner = self.owner();
        let Some(arguments) = node.arguments() else { return };
        for argument in arguments.arguments().iter() {
            let named = self.out.consts.iter().rposition(|used| is_path_of(&argument, used));
            if let Some(const_use) = named {
                self.out.heritage.push(Heritage {
                    owner: owner.clone(),
                    role,
                    const_use,
                });
            }
        }
    }
}
