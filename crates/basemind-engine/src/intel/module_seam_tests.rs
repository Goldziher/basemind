//! The module seam, and the Python arm that consults an installed component before the engine.

use crate::path::RelPath;

use super::ModuleAnswer;

/// The seam itself: a hit carries its target and the reads behind it.
#[test]
fn an_answer_carries_a_target_or_a_miss() {
    let hit = ModuleAnswer::hit(RelPath::new("pkg/mod.py"), vec!["pkg".to_string()]);
    assert_eq!(hit.target.as_ref().and_then(RelPath::as_str), Some("pkg/mod.py"));
    assert_eq!(hit.reads, vec!["pkg".to_string()]);

    let miss = ModuleAnswer::none();
    assert!(miss.target.is_none());
    assert!(miss.reads.is_empty());
}

#[cfg(feature = "code-intel-stack")]
mod python {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::intel::model::ImportEdge;
    use crate::intel::resolver::ProbeSet;
    use crate::intel::resolver::python::PythonResolver;
    use crate::path::RelPath;

    use super::super::{ModuleAnswer, ModuleResolver};

    /// A resolver that answers from fields and remembers what it was asked.
    #[derive(Default)]
    struct Fake {
        calls: AtomicUsize,
        target: Option<&'static str>,
        reads: Vec<String>,
        package: Mutex<Option<String>>,
    }

    impl Fake {
        fn hitting(target: &'static str, reads: &[&str]) -> Self {
            Self {
                target: Some(target),
                reads: reads.iter().map(|path| (*path).to_string()).collect(),
                ..Self::default()
            }
        }

        fn missing(reads: &[&str]) -> Self {
            Self {
                reads: reads.iter().map(|path| (*path).to_string()).collect(),
                ..Self::default()
            }
        }

        fn answer(&self) -> ModuleAnswer {
            self.calls.fetch_add(1, Ordering::Relaxed);
            match self.target {
                Some(target) => ModuleAnswer::hit(RelPath::new(target), self.reads.clone()),
                None => ModuleAnswer::missed(self.reads.clone()),
            }
        }
    }

    impl ModuleResolver for Fake {
        fn resolve(&self, _importer: &str, _import: &ImportEdge) -> ModuleAnswer {
            self.answer()
        }

        fn resolve_submodule(&self, _importer: &str, package: Option<&RelPath>, _import: &ImportEdge) -> ModuleAnswer {
            *self.package.lock().expect("the fake's package lock") =
                package.and_then(RelPath::as_str).map(str::to_string);
            self.answer()
        }
    }

    fn import(specifier: &str, imported: Option<&str>) -> ImportEdge {
        ImportEdge {
            local: imported.unwrap_or_default().to_string(),
            specifier: specifier.to_string(),
            imported: imported.map(str::to_string),
            is_type: false,
            local_start: 0,
            module_only: false,
        }
    }

    /// The component is asked first, and every path it read reaches the stitch's probe set.
    #[test]
    fn should_ask_the_installed_component_first() {
        let fake = Arc::new(Fake::hitting("pkg/views.py", &["pkg", "pkg/views.py"]));
        let helper: Arc<dyn ModuleResolver> = fake.clone();
        let resolver = PythonResolver::default().with_helper(Some(helper));
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(Path::new("/repo"), "app.py", &import("pkg.views", None), &mut probes);
        assert_eq!(hit.as_ref().and_then(RelPath::as_str), Some("pkg/views.py"));
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);
        assert!(probes.contains("pkg"), "a directory listing is a read");
        assert!(probes.contains("pkg/views.py"), "the target is a read");
    }

    /// A miss is not an error: the reads are still recorded, and the built-in path arithmetic
    /// answers the lookup the component could not.
    #[test]
    fn should_record_the_reads_of_a_miss_and_fall_through() {
        let tmp = tempfile::TempDir::new().expect("a temp repository");
        std::fs::create_dir(tmp.path().join("pkg")).expect("pkg");
        std::fs::write(tmp.path().join("pkg/views.py"), "value = 1\n").expect("views.py");
        let fake = Arc::new(Fake::missing(&["pkg", "pkg/views.py"]));
        let helper: Arc<dyn ModuleResolver> = fake.clone();
        let resolver = PythonResolver::default().with_helper(Some(helper));
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(tmp.path(), "app.py", &import("pkg.views", None), &mut probes);
        assert_eq!(
            hit.as_ref().and_then(RelPath::as_str),
            Some("pkg/views.py"),
            "the built-in path arithmetic answers the miss"
        );
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);
        assert!(probes.contains("pkg"), "the read reaches the probe set");
        assert!(probes.contains("pkg/views.py"));
    }

    /// A target is a probe even when the component did not repeat it: deleting or replacing that
    /// file must re-stitch the importer.
    #[test]
    fn should_record_the_target_the_component_answered() {
        let fake = Arc::new(Fake::hitting("pkg/mod.py", &["pkg"]));
        let helper: Arc<dyn ModuleResolver> = fake.clone();
        let resolver = PythonResolver::default().with_helper(Some(helper));
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(Path::new("/repo"), "app.py", &import("pkg.mod", None), &mut probes);
        assert_eq!(hit.as_ref().and_then(RelPath::as_str), Some("pkg/mod.py"));
        assert!(probes.contains("pkg/mod.py"), "the answered target is a probe");
    }

    /// The submodule shape carries the package file the host already resolved.
    #[test]
    fn should_ask_the_component_for_a_submodule_with_its_package() {
        let fake = Arc::new(Fake::hitting("pkg/views.py", &["pkg/__init__.py"]));
        let helper: Arc<dyn ModuleResolver> = fake.clone();
        let resolver = PythonResolver::default().with_helper(Some(helper));
        let package = RelPath::new("pkg/__init__.py");
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve_submodule(
            Path::new("/repo"),
            "pkg/app.py",
            Some(&package),
            &import(".", Some("views")),
            &mut probes,
        );
        assert_eq!(hit.as_ref().and_then(RelPath::as_str), Some("pkg/views.py"));
        assert_eq!(
            fake.package.lock().expect("the fake's package lock").as_deref(),
            Some("pkg/__init__.py")
        );
        assert!(probes.contains("pkg/__init__.py"));
    }

    /// The component answers before ty: with both present the component's target wins, so a later
    /// reordering cannot silently put the core's engine back in front.
    #[cfg(feature = "code-intel-python")]
    #[test]
    fn should_answer_before_ty_when_both_are_present() {
        let fake = Arc::new(Fake::hitting("pkg/other.py", &[]));
        let helper: Arc<dyn ModuleResolver> = fake.clone();
        // ty anchors an import on the importer, so `app.py` must be indexed for ty to answer at
        // all; with it indexed, any reordering that puts ty first fails the assertion below.
        let resolver = PythonResolver::with_ty(["app.py", "pkg/mod.py"]).with_helper(Some(helper));
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(Path::new("/repo"), "app.py", &import("pkg.mod", None), &mut probes);
        assert_eq!(hit.as_ref().and_then(RelPath::as_str), Some("pkg/other.py"));
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);
    }

    /// The stitch's own resolver takes the component from the store, which is the only wiring a
    /// host needs.
    #[test]
    fn the_stitch_resolver_takes_the_store_component() {
        let tmp = tempfile::TempDir::new().expect("a temp store");
        let fake = Arc::new(Fake::hitting("pkg/mod.py", &["pkg"]));
        let helper: Arc<dyn ModuleResolver> = fake.clone();
        let store = crate::store::Store::open(tmp.path(), "working")
            .expect("store")
            .with_module_resolver(helper);
        let resolver = crate::intel::resolver::SpecifierResolver::for_stitch(
            "python",
            &store,
            &Arc::new(crate::intel::resolver::FsProbeCache::default()),
        )
        .expect("a python resolver");
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(tmp.path(), "app.py", &import("pkg.mod", None), &mut probes);
        assert_eq!(hit.as_ref().and_then(RelPath::as_str), Some("pkg/mod.py"));
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);
    }

    /// Without a component the arm is exactly what it was: path arithmetic decides and answers no
    /// target for a repository that holds no such package.
    #[test]
    fn should_not_ask_anything_without_a_component() {
        let resolver = PythonResolver::default();
        let mut probes = ProbeSet::default();
        let hit = resolver.resolve(Path::new("/repo"), "app.py", &import("pkg.views", None), &mut probes);
        assert!(hit.is_none());
    }
}
