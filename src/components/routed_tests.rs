use std::sync::Mutex;

use basemind_engine::intel::model::ImportEdge;

use super::*;

/// A child that records what it was asked and answers a fixed target.
struct Child {
    name: &'static str,
    required: bool,
    failure: Option<&'static str>,
    log: Mutex<Vec<String>>,
}

impl Child {
    fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            required: false,
            failure: None,
            log: Mutex::default(),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl ModuleResolver for Child {
    fn resolve(&self, _importer: &str, _import: &ImportEdge) -> ModuleAnswer {
        self.log.lock().unwrap().push("resolve".to_owned());
        ModuleAnswer::hit(RelPath::new(format!("{}.target", self.name)), Vec::new())
    }

    fn resolve_submodule(&self, _importer: &str, _package: Option<&RelPath>, _import: &ImportEdge) -> ModuleAnswer {
        self.log.lock().unwrap().push("submodule".to_owned());
        ModuleAnswer::none()
    }

    fn wants_corpus(&self) -> bool {
        true
    }

    fn prime(&self, files: &[String]) {
        self.log.lock().unwrap().push(format!("prime {}", files.len()));
    }

    fn begin_pass(&self) {
        self.log.lock().unwrap().push("begin".to_owned());
    }

    fn required(&self) -> bool {
        self.required
    }

    fn failure(&self) -> Option<String> {
        self.failure.map(str::to_owned)
    }
}

fn import() -> ImportEdge {
    ImportEdge {
        local: String::new(),
        specifier: "pkg.mod".to_owned(),
        imported: None,
        is_type: false,
        local_start: 0,
        module_only: false,
    }
}

#[test]
fn should_answer_the_seams_own_methods_from_the_python_child() {
    let (python, rust) = (Child::new("python"), Child::new("rust"));
    let routed = RoutedResolver::new(Some(python.clone()), rust.clone());
    let answer = routed.resolve("app.py", &import());
    assert_eq!(answer.target.as_ref().and_then(RelPath::as_str), Some("python.target"));
    routed.resolve_submodule("app.py", None, &import());
    assert_eq!(python.calls(), ["resolve", "submodule"]);
    assert!(rust.calls().is_empty(), "the Rust child is reached by language only");
}

#[test]
fn should_miss_a_python_lookup_when_no_python_component_is_installed() {
    let routed = RoutedResolver::new(None, Child::new("rust"));
    assert!(routed.resolve("app.py", &import()).target.is_none());
    assert!(routed.resolve_submodule("app.py", None, &import()).target.is_none());
}

#[test]
fn should_route_only_rust_to_the_rust_child() {
    let rust = Child::new("rust");
    let routed = RoutedResolver::new(None, rust.clone());
    let helper = routed.for_language("rust").expect("the Rust child");
    let answer = helper.resolve("lib.rs", &import());
    assert_eq!(answer.target.as_ref().and_then(RelPath::as_str), Some("rust.target"));
    assert!(routed.for_language("python").is_none());
    assert!(routed.for_language("go").is_none());
}

#[test]
fn should_fan_the_pass_bookkeeping_out_to_every_child() {
    let (python, rust) = (Child::new("python"), Child::new("rust"));
    let routed = RoutedResolver::new(Some(python.clone()), rust.clone());
    assert!(routed.wants_corpus());
    routed.begin_pass();
    routed.prime(&["a.py".to_owned(), "b.rs".to_owned()]);
    assert_eq!(python.calls(), ["begin", "prime 2"]);
    assert_eq!(rust.calls(), ["begin", "prime 2"]);
}

#[test]
fn should_report_every_failure_and_require_when_any_child_does() {
    let python = Arc::new(Child {
        name: "python",
        required: false,
        failure: Some("python gone"),
        log: Mutex::default(),
    });
    let rust = Arc::new(Child {
        name: "rust",
        required: true,
        failure: Some("rust gone"),
        log: Mutex::default(),
    });
    let routed = RoutedResolver::new(Some(python), rust);
    assert!(routed.required());
    assert_eq!(routed.failure().as_deref(), Some("python gone; rust gone"));
    let quiet = RoutedResolver::new(None, Child::new("rust"));
    assert!(!quiet.required());
    assert_eq!(quiet.failure(), None);
}
