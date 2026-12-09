//! The component over the protocol methods: index, resolve, submodule and describe.

use basemind_component_protocol::{
    BasemindComponent, BatchFile, ModuleBatch, ModuleIndex, ModuleItem, PROTOCOL_VERSION, Request, Response,
    decode_describe, decode_response, encode_request,
};

use super::{ENGINE, ENGINE_VERSION, PythonComponent};

fn call(component: &PythonComponent, request: Request) -> Response {
    let header = encode_request(&request).expect("encode request");
    let bytes = component.call(&header, &[]).expect("answer");
    decode_response(&bytes).expect("decode response")
}

fn index(component: &PythonComponent, files: &[&str]) {
    let files = files.iter().map(|file| (*file).to_string()).collect();
    assert!(matches!(
        call(component, Request::Index(ModuleIndex { files })),
        Response::Indexed
    ));
}

fn lookup(importer: &str, specifier: &str) -> ModuleItem {
    ModuleItem {
        importer: importer.to_string(),
        specifier: specifier.to_string(),
        imported: None,
        submodule: false,
        package: None,
    }
}

fn batch(lookups: Vec<ModuleItem>) -> ModuleBatch {
    ModuleBatch {
        config_id: 0,
        engine: "ty".to_string(),
        lookups,
    }
}

fn targets(component: &PythonComponent, lookups: Vec<ModuleItem>) -> (Vec<Option<String>>, Vec<String>) {
    let Response::Modules(result) = call(component, Request::ResolveModule(batch(lookups))) else {
        panic!("a module answer");
    };
    (result.targets, result.reads)
}

/// The component names itself and the capability the host routes on.
#[test]
fn should_describe_the_ty_module_resolver() {
    let describe = decode_describe(&PythonComponent::new().describe().expect("describe")).expect("decode");
    assert_eq!(describe.component, super::COMPONENT);
    assert_eq!(describe.protocol, PROTOCOL_VERSION);
    let capability = &describe.capabilities[0];
    assert_eq!(capability.capability, "resolve.module");
    assert_eq!(capability.languages, ["python"]);
    assert_eq!(capability.engine, ENGINE);
    assert_eq!(capability.engine_version, ENGINE_VERSION);
}

/// A dotted import resolves to the indexed file, and the answer reports the paths it depended on.
#[test]
fn should_resolve_a_dotted_import_over_the_index() {
    let component = PythonComponent::new();
    index(&component, &["app.py", "pkg/__init__.py", "pkg/mod.py"]);
    let (targets, reads) = targets(&component, vec![lookup("app.py", "pkg.mod")]);
    assert_eq!(targets, [Some("pkg/mod.py".to_string())]);
    assert!(reads.contains(&"pkg/mod.py".to_string()), "{reads:?}");
    assert!(reads.contains(&"pkg/__init__.py".to_string()), "{reads:?}");
}

/// A `from . import views` resolves the submodule through the package file the host sent.
#[test]
fn should_resolve_a_submodule_of_a_package() {
    let component = PythonComponent::new();
    index(&component, &["pkg/__init__.py", "pkg/views.py"]);
    let submodule = ModuleItem {
        importer: "pkg/__init__.py".to_string(),
        specifier: ".".to_string(),
        imported: Some("views".to_string()),
        submodule: true,
        package: Some("pkg/__init__.py".to_string()),
    };
    let (targets, _) = targets(&component, vec![submodule]);
    assert_eq!(targets, [Some("pkg/views.py".to_string())]);
}

/// A miss is `None`, and it still reports what it tried, so the host can re-stitch when the file
/// appears.
#[test]
fn should_answer_a_miss_with_the_paths_it_tried() {
    let component = PythonComponent::new();
    index(&component, &["app.py"]);
    let (targets, reads) = targets(&component, vec![lookup("app.py", "pkg.mod")]);
    assert_eq!(targets, [None]);
    // `pkg` is not a directory in the corpus, so the resolver records the directory it would have
    // looked under: any file appearing there re-resolves the import.
    assert!(reads.iter().any(|read| read == "pkg"), "{reads:?}");
}

/// A batch keeps its order, one target per lookup.
#[test]
fn should_answer_one_target_per_lookup_in_order() {
    let component = PythonComponent::new();
    index(&component, &["app.py", "a.py", "b.py"]);
    let (targets, _) = targets(
        &component,
        vec![
            lookup("app.py", "b"),
            lookup("app.py", "missing"),
            lookup("app.py", "a"),
        ],
    );
    assert_eq!(targets, [Some("b.py".to_string()), None, Some("a.py".to_string())]);
}

/// Before the corpus arrives the component answers misses rather than failing a call.
#[test]
fn should_answer_a_miss_before_the_index_arrives() {
    let (targets, reads) = targets(&PythonComponent::new(), vec![lookup("app.py", "pkg.mod")]);
    assert_eq!(targets, [None]);
    assert!(reads.is_empty());
}

/// A second index replaces the corpus: a file the new corpus drops no longer resolves.
#[test]
fn should_replace_the_corpus_on_a_second_index() {
    let component = PythonComponent::new();
    index(&component, &["app.py", "pkg/__init__.py", "pkg/mod.py"]);
    assert_eq!(
        targets(&component, vec![lookup("app.py", "pkg.mod")]).0,
        [Some("pkg/mod.py".to_string())]
    );
    index(&component, &["app.py", "other/__init__.py"]);
    assert_eq!(targets(&component, vec![lookup("app.py", "pkg.mod")]).0, [None]);
}

/// The typeshed never answers: a standard-library import is a miss, not a bundled file.
#[test]
fn should_not_resolve_a_standard_library_import() {
    let component = PythonComponent::new();
    index(&component, &["app.py"]);
    let (targets, _) = targets(&component, vec![lookup("app.py", "os.path")]);
    assert_eq!(targets, [None]);
}

/// A call the component does not serve is an error, not a panic or a silent miss.
#[test]
fn should_refuse_a_request_it_does_not_serve() {
    let component = PythonComponent::new();
    let header = encode_request(&Request::Resolve(basemind_component_protocol::ResolveBatch {
        config_id: 0,
        engine: "ty".to_string(),
        threads: 0,
        files: vec![BatchFile {
            path: "a.py".to_string(),
            language: "python".to_string(),
            digest: String::new(),
            start: 0,
            len: 0,
        }],
    }))
    .expect("encode");
    assert!(component.call(&header, &[]).is_err());
}

/// A shutdown is answered in the encoding the host decodes.
#[test]
fn should_answer_a_shutdown() {
    let component = PythonComponent::new();
    assert!(matches!(call(&component, Request::Shutdown), Response::ShuttingDown));
}
