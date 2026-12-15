//! Method calls on statically known PHP classes (`php_resolver = "mago-typed"`).
//!
//! The names tier binds identifiers; a member access needs the class of its receiver. Three
//! receivers have one without inference, and only those are bound:
//!
//! - `$this->m()`, `self::m()` and `static::m()` name the enclosing class;
//! - `new Foo()->m()` and `(new Foo())->m()` name `Foo`, as does `new self`/`new static`;
//! - `Foo::m()` names `Foo`.
//!
//! A receiver of any other shape (a variable, a call result, a property) has no known class and stays
//! name-matched. Method names are compared as written: PHP matches them case-insensitively, so a call
//! that differs from the declaration in case is not bound. Calls inside an anonymous class are not
//! bound (`$this` is not the enclosing class there). The class named is bound only to a method it
//! declares itself: a method it inherits or takes from a trait is not followed.

use mago_names::ResolvedNames;
use mago_span::{HasSpan, Span};
use mago_syntax::cst::{
    AnonymousClass, Class, ClassLikeMemberSelector, Enum, Expression, Interface, Method, MethodCall, Program,
    StaticMethodCall, Trait, Variable,
};
use mago_syntax::walker::Walker;

use crate::intel::php_mago::{lossy, trim_root};

/// A byte range of a method name.
pub(super) struct Site {
    pub start: u32,
    pub end: u32,
}

/// A method name inside a class, either a declaration or a call.
pub(super) struct Member {
    /// The fully-qualified name of the class.
    pub class: String,
    pub name: String,
    pub site: Site,
}

impl Member {
    /// `Class::method`, the export name of a method and the name a call imports.
    pub fn key(&self) -> String {
        format!("{}::{}", self.class, self.name)
    }
}

/// The methods a file declares and the calls it makes on known classes, in source order.
#[derive(Default)]
pub(super) struct Members {
    pub methods: Vec<Member>,
    pub calls: Vec<Member>,
}

/// Collect the methods and the bindable method calls of `program`.
pub(super) fn scan<'arena>(program: &Program<'arena>, names: &ResolvedNames<'arena>) -> Members {
    let mut scope = Scope {
        names,
        classes: Vec::new(),
        found: Members::default(),
    };
    Scan.walk_program(program, &mut scope);
    scope.found
}

struct Scope<'n, 'arena> {
    names: &'n ResolvedNames<'arena>,
    /// The enclosing class-likes, innermost last; `None` for one with no usable name.
    classes: Vec<Option<String>>,
    found: Members,
}

impl Scope<'_, '_> {
    fn enter(&mut self, name: Option<Span>) {
        let class = name
            .and_then(|span| self.names.resolve(&span.start))
            .map(|fqn| lossy(trim_root(fqn)));
        self.classes.push(class);
    }

    fn leave(&mut self) {
        self.classes.pop();
    }

    fn current(&self) -> Option<&str> {
        self.classes.last()?.as_deref()
    }

    fn declare(&mut self, method: &Method<'_>) {
        if let Some(class) = self.current().map(str::to_owned) {
            self.found.methods.push(Member {
                class,
                name: lossy(method.name.value),
                site: site_of(method.name.span),
            });
        }
    }

    fn call(&mut self, class: Option<String>, selector: &ClassLikeMemberSelector<'_>) {
        let (Some(class), ClassLikeMemberSelector::Identifier(method)) = (class, selector) else {
            return;
        };
        self.found.calls.push(Member {
            class,
            name: lossy(method.value),
            site: site_of(method.span),
        });
    }

    /// The class a receiver expression names without inference.
    fn class_of(&self, receiver: &Expression<'_>) -> Option<String> {
        match receiver.unparenthesized() {
            Expression::Self_(_) | Expression::Static(_) => self.current().map(str::to_owned),
            Expression::Identifier(identifier) => self
                .names
                .resolve(&identifier.span().start)
                .map(|fqn| lossy(trim_root(fqn))),
            Expression::Instantiation(instantiation) => match instantiation.class.unparenthesized() {
                Expression::Identifier(_) | Expression::Self_(_) | Expression::Static(_) => {
                    self.class_of(instantiation.class)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The class of the receiver of `->`: `$this` is the enclosing class and `new Foo` is `Foo`; a bare
    /// class name is not an object.
    fn object_class(&self, object: &Expression<'_>) -> Option<String> {
        match object.unparenthesized() {
            Expression::Variable(Variable::Direct(variable)) if is_this(variable.name) => {
                self.current().map(str::to_owned)
            }
            Expression::Instantiation(_) => self.class_of(object),
            _ => None,
        }
    }
}

fn site_of(span: Span) -> Site {
    Site {
        start: span.start.offset,
        end: span.end.offset,
    }
}

fn is_this(name: &[u8]) -> bool {
    name.strip_prefix(b"$").unwrap_or(name) == b"this"
}

struct Scan;

impl<'ast, 'arena, 'n> Walker<'ast, 'arena, Scope<'n, 'arena>> for Scan {
    fn walk_in_class(&self, class: &'ast Class<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.enter(Some(class.name.span));
    }

    fn walk_out_class(&self, _: &'ast Class<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.leave();
    }

    fn walk_in_interface(&self, interface: &'ast Interface<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.enter(Some(interface.name.span));
    }

    fn walk_out_interface(&self, _: &'ast Interface<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.leave();
    }

    fn walk_in_trait(&self, class_trait: &'ast Trait<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.enter(Some(class_trait.name.span));
    }

    fn walk_out_trait(&self, _: &'ast Trait<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.leave();
    }

    fn walk_in_enum(&self, class_enum: &'ast Enum<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.enter(Some(class_enum.name.span));
    }

    fn walk_out_enum(&self, _: &'ast Enum<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.leave();
    }

    fn walk_in_anonymous_class(&self, _: &'ast AnonymousClass<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.enter(None);
    }

    fn walk_out_anonymous_class(&self, _: &'ast AnonymousClass<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.leave();
    }

    fn walk_in_method(&self, method: &'ast Method<'arena>, scope: &mut Scope<'n, 'arena>) {
        scope.declare(method);
    }

    fn walk_in_method_call(&self, call: &'ast MethodCall<'arena>, scope: &mut Scope<'n, 'arena>) {
        let class = scope.object_class(call.object);
        scope.call(class, &call.method);
    }

    fn walk_in_static_method_call(&self, call: &'ast StaticMethodCall<'arena>, scope: &mut Scope<'n, 'arena>) {
        let class = scope.class_of(call.class);
        scope.call(class, &call.method);
    }
}
