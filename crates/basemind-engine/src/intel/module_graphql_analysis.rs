//! The pure core of the GraphQL join: the definitions of one schema root and the references of a
//! file to them.
//!
//! Every file of a root is parsed with `apollo-compiler`'s parser, which keeps going past a syntax
//! error and returns what it parsed, so an invalid file still contributes the definitions before the
//! error. The definitions of all files form one index: a type (its definition, else its first
//! extension), the fields and argument names of each type with the extensions merged in, the
//! directive definitions and the fragments. [`Analysis::edges_for`] then walks one file and binds
//!
//! - every named type it mentions (a field or argument type, an interface, a union member, a
//!   variable type, a fragment type condition, the name of an `extend`) to the type's definition;
//! - every directive it applies to the directive's definition;
//! - in an operation or fragment, every field selection to the field definition of the type the
//!   selection is made on, every argument name to the argument definition, and every fragment spread
//!   to the fragment.
//!
//! An operation starts on the `Query`, `Mutation` or `Subscription` type. A name no file defines (a
//! built-in scalar, a type of another schema) binds to nothing. Only edges into another file are
//! returned: a use inside its own file is the per-file pass's to bind.

use ahash::AHashMap;
use apollo_compiler::ast::{self, Definition, OperationType, Selection, Type};
use apollo_compiler::parser::Parser;
use apollo_compiler::{Name, Node};

use crate::intel::model::DegradedReason;
use crate::intel::module_terraform::directory_join::JoinedEdge;

/// A name's position: the file it is in and the byte offset of its first character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Site {
    file: usize,
    start: u32,
}

fn site(file: usize, name: &Name) -> Option<Site> {
    let start = u32::try_from(name.location()?.offset()).ok()?;
    Some(Site { file, start })
}

#[derive(Debug)]
struct FieldInfo {
    site: Site,
    /// The named type the field returns (or, for an input field, holds), wrappers removed.
    ty: String,
    args: AHashMap<String, Site>,
}

#[derive(Debug, Default)]
struct TypeInfo {
    site: Option<Site>,
    fields: AHashMap<String, FieldInfo>,
}

#[derive(Debug, Default)]
struct Index {
    types: AHashMap<String, TypeInfo>,
    directives: AHashMap<String, Site>,
    fragments: AHashMap<String, Site>,
}

struct FieldShape<'a> {
    name: &'a Name,
    ty: &'a Type,
    args: &'a [Node<ast::InputValueDefinition>],
    directives: &'a ast::DirectiveList,
}

/// What every type definition and type extension has in common.
struct Shape<'a> {
    name: &'a Name,
    extension: bool,
    /// Interfaces implemented and union members: the other types the declaration names.
    references: Vec<&'a Name>,
    directives: &'a ast::DirectiveList,
    fields: Vec<FieldShape<'a>>,
}

fn output_fields(fields: &[Node<ast::FieldDefinition>]) -> Vec<FieldShape<'_>> {
    fields
        .iter()
        .map(|field| FieldShape {
            name: &field.name,
            ty: &field.ty,
            args: &field.arguments,
            directives: &field.directives,
        })
        .collect()
}

fn input_fields(fields: &[Node<ast::InputValueDefinition>]) -> Vec<FieldShape<'_>> {
    fields
        .iter()
        .map(|field| FieldShape {
            name: &field.name,
            ty: &field.ty,
            args: &[],
            directives: &field.directives,
        })
        .collect()
}

fn shape(definition: &Definition) -> Option<Shape<'_>> {
    let (name, extension, references, directives, fields): (
        &Name,
        bool,
        Vec<&Name>,
        &ast::DirectiveList,
        Vec<FieldShape<'_>>,
    ) = match definition {
        Definition::ObjectTypeDefinition(def) => (
            &def.name,
            false,
            def.implements_interfaces.iter().collect(),
            &def.directives,
            output_fields(&def.fields),
        ),
        Definition::ObjectTypeExtension(def) => (
            &def.name,
            true,
            def.implements_interfaces.iter().collect(),
            &def.directives,
            output_fields(&def.fields),
        ),
        Definition::InterfaceTypeDefinition(def) => (
            &def.name,
            false,
            def.implements_interfaces.iter().collect(),
            &def.directives,
            output_fields(&def.fields),
        ),
        Definition::InterfaceTypeExtension(def) => (
            &def.name,
            true,
            def.implements_interfaces.iter().collect(),
            &def.directives,
            output_fields(&def.fields),
        ),
        Definition::InputObjectTypeDefinition(def) => {
            (&def.name, false, Vec::new(), &def.directives, input_fields(&def.fields))
        }
        Definition::InputObjectTypeExtension(def) => {
            (&def.name, true, Vec::new(), &def.directives, input_fields(&def.fields))
        }
        Definition::UnionTypeDefinition(def) => (
            &def.name,
            false,
            def.members.iter().collect(),
            &def.directives,
            Vec::new(),
        ),
        Definition::UnionTypeExtension(def) => (
            &def.name,
            true,
            def.members.iter().collect(),
            &def.directives,
            Vec::new(),
        ),
        Definition::EnumTypeDefinition(def) => (&def.name, false, Vec::new(), &def.directives, Vec::new()),
        Definition::EnumTypeExtension(def) => (&def.name, true, Vec::new(), &def.directives, Vec::new()),
        Definition::ScalarTypeDefinition(def) => (&def.name, false, Vec::new(), &def.directives, Vec::new()),
        Definition::ScalarTypeExtension(def) => (&def.name, true, Vec::new(), &def.directives, Vec::new()),
        _ => return None,
    };
    Some(Shape {
        name,
        extension,
        references,
        directives,
        fields,
    })
}

impl Index {
    fn build(documents: &[ast::Document]) -> Self {
        let mut index = Self::default();
        // Definitions first, so an extension read earlier never stands in for the definition.
        for extensions in [false, true] {
            for (file, document) in documents.iter().enumerate() {
                for definition in &document.definitions {
                    index.add(file, definition, extensions);
                }
            }
        }
        index
    }

    fn add(&mut self, file: usize, definition: &Definition, extensions: bool) {
        match definition {
            Definition::DirectiveDefinition(def) if !extensions => {
                if let Some(site) = site(file, &def.name) {
                    self.directives.entry(def.name.to_string()).or_insert(site);
                }
            }
            Definition::FragmentDefinition(def) if !extensions => {
                if let Some(site) = site(file, &def.name) {
                    self.fragments.entry(def.name.to_string()).or_insert(site);
                }
            }
            _ => {
                if let Some(shape) = shape(definition).filter(|shape| shape.extension == extensions) {
                    self.declare(file, &shape);
                }
            }
        }
    }

    fn declare(&mut self, file: usize, shape: &Shape<'_>) {
        let info = self.types.entry(shape.name.to_string()).or_default();
        if info.site.is_none() {
            info.site = site(file, shape.name);
        }
        for field in &shape.fields {
            let Some(field_site) = site(file, field.name) else {
                continue;
            };
            info.fields.entry(field.name.to_string()).or_insert_with(|| FieldInfo {
                site: field_site,
                ty: field.ty.inner_named_type().to_string(),
                args: field
                    .args
                    .iter()
                    .filter_map(|arg| Some((arg.name.to_string(), site(file, &arg.name)?)))
                    .collect(),
            });
        }
    }
}

/// Whether `apollo-compiler`'s parser accepts `source` without a syntax error, and the reason it
/// does not otherwise.
pub(crate) fn parse_outcome(source: &[u8]) -> Result<(), DegradedReason> {
    let text = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    Parser::new()
        .parse_ast(text, "")
        .map(|_| ())
        .map_err(|_| DegradedReason::Error)
}

/// The parsed files of one schema root and the index of their definitions.
pub(crate) struct Analysis {
    paths: Vec<String>,
    documents: Vec<ast::Document>,
    index: Index,
}

impl Analysis {
    /// Parse `files` (repo-relative path, text) and index their definitions. Sorted by path so the
    /// answer does not depend on listing order.
    pub(crate) fn build(mut files: Vec<(String, String)>) -> Self {
        files.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        let mut paths = Vec::with_capacity(files.len());
        let mut documents = Vec::with_capacity(files.len());
        for (path, text) in files {
            let document = Parser::new()
                .parse_ast(text, &path)
                .unwrap_or_else(|failed| failed.partial);
            paths.push(path);
            documents.push(document);
        }
        let index = Index::build(&documents);
        Self {
            paths,
            documents,
            index,
        }
    }

    /// The edges from the references in `path` to definitions in other files of the root, sorted and
    /// free of duplicates. Empty when `path` is not a file of the root.
    pub(crate) fn edges_for(&self, path: &str) -> Vec<JoinedEdge> {
        let Some(file) = self.paths.iter().position(|candidate| candidate == path) else {
            return Vec::new();
        };
        let mut linker = Linker {
            index: &self.index,
            paths: &self.paths,
            file,
            edges: Vec::new(),
        };
        for definition in &self.documents[file].definitions {
            linker.definition(definition);
        }
        let mut edges = linker.edges;
        edges.sort_unstable();
        edges.dedup();
        edges
    }
}

struct Linker<'a> {
    index: &'a Index,
    paths: &'a [String],
    file: usize,
    edges: Vec<JoinedEdge>,
}

impl Linker<'_> {
    fn link(&mut self, used: &Name, definition: Option<&Site>) {
        let (Some(definition), Some(use_start)) = (definition, site(self.file, used)) else {
            return;
        };
        if definition.file == self.file {
            return;
        }
        self.edges.push(JoinedEdge {
            use_start: use_start.start,
            def: self.paths[definition.file].clone(),
            def_start: definition.start,
        });
    }

    fn link_type(&mut self, name: &Name) {
        let index = self.index;
        self.link(name, index.types.get(name.as_str()).and_then(|info| info.site.as_ref()));
    }

    fn link_directives(&mut self, directives: &ast::DirectiveList) {
        let index = self.index;
        for directive in directives.iter() {
            self.link(&directive.name, index.directives.get(directive.name.as_str()));
        }
    }

    fn definition(&mut self, definition: &Definition) {
        match definition {
            Definition::OperationDefinition(operation) => {
                let root = match operation.operation_type {
                    OperationType::Query => "Query",
                    OperationType::Mutation => "Mutation",
                    OperationType::Subscription => "Subscription",
                };
                for variable in &operation.variables {
                    self.link_type(variable.ty.inner_named_type());
                    self.link_directives(&variable.directives);
                }
                self.link_directives(&operation.directives);
                self.selections(Some(root), &operation.selection_set);
            }
            Definition::FragmentDefinition(fragment) => {
                self.link_type(&fragment.type_condition);
                self.link_directives(&fragment.directives);
                self.selections(Some(fragment.type_condition.as_str()), &fragment.selection_set);
            }
            Definition::DirectiveDefinition(directive) => {
                for arg in &directive.arguments {
                    self.link_type(arg.ty.inner_named_type());
                }
            }
            _ => self.type_declaration(definition),
        }
    }

    fn type_declaration(&mut self, definition: &Definition) {
        let Some(shape) = shape(definition) else {
            return;
        };
        if shape.extension {
            self.link_type(shape.name);
        }
        for reference in &shape.references {
            self.link_type(reference);
        }
        self.link_directives(shape.directives);
        for field in &shape.fields {
            self.link_type(field.ty.inner_named_type());
            self.link_directives(field.directives);
            for arg in field.args {
                self.link_type(arg.ty.inner_named_type());
                self.link_directives(&arg.directives);
            }
        }
    }

    /// Bind the selections made on the type `parent` (`None` when the type is not known, so only the
    /// names that need no parent bind).
    fn selections(&mut self, parent: Option<&str>, selections: &[Selection]) {
        let index = self.index;
        for selection in selections {
            match selection {
                Selection::Field(field) => {
                    let info = parent
                        .and_then(|parent| index.types.get(parent))
                        .and_then(|info| info.fields.get(field.name.as_str()));
                    self.link(&field.name, info.map(|info| &info.site));
                    for arg in &field.arguments {
                        self.link(&arg.name, info.and_then(|info| info.args.get(arg.name.as_str())));
                    }
                    self.link_directives(&field.directives);
                    self.selections(info.map(|info| info.ty.as_str()), &field.selection_set);
                }
                Selection::FragmentSpread(spread) => {
                    self.link(
                        &spread.fragment_name,
                        index.fragments.get(spread.fragment_name.as_str()),
                    );
                    self.link_directives(&spread.directives);
                }
                Selection::InlineFragment(inline) => {
                    if let Some(condition) = &inline.type_condition {
                        self.link_type(condition);
                    }
                    self.link_directives(&inline.directives);
                    let on = inline.type_condition.as_ref().map(Name::as_str).or(parent);
                    self.selections(on, &inline.selection_set);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "module_graphql_analysis_tests.rs"]
mod tests;
