//! The cross-file bindings of PHP, read back from a scanned index: a `use` of a PSR-4 class binds to
//! the declaration in the file that holds it, and follows an edit of that file.

use crate::config::ConfigV1;
use crate::path::RelPath;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

const COMPOSER: &str = r#"{"autoload":{"psr-4":{"App\\":"src/"}}}"#;
const USER: &str = "<?php\nnamespace App\\Models;\n\nclass User {}\n";
const USER_MOVED: &str = "<?php\nnamespace App\\Models;\n\n\n\nclass User {}\n";
const USER_RENAMED: &str = "<?php\nnamespace App\\Models;\n\nclass Account {}\n";
const SERVICE: &str = "<?php\nnamespace App;\n\nuse App\\Models\\User;\n\nclass Service {\n    public function make() {\n        return new User();\n    }\n}\n";

fn write(root: &std::path::Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn scan_repo(root: &std::path::Path, store: &mut Store) {
    let mut config = ConfigV1::with_defaults();
    config.code_intel.precise_resolution = true;
    scan(
        root,
        store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
}

fn offset(text: &str, anchor: &str, needle: &str) -> u32 {
    let at = text.find(anchor).expect("anchor");
    u32::try_from(at + text[at..].find(needle).expect("needle")).expect("offset fits")
}

fn definition(store: &Store, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
    let db = store.index_db.clone().expect("index");
    db.view()
        .definition_of(&RelPath::from(use_rel), use_start)
        .map(|(def, at)| (def.to_string(), at))
}

#[test]
fn a_php_use_binds_to_its_psr4_class_and_follows_an_edit_of_the_file_that_declares_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "composer.json", COMPOSER);
    write(dir.path(), "src/Models/User.php", USER);
    write(dir.path(), "src/Service.php", SERVICE);
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open store");
    scan_repo(dir.path(), &mut store);

    let use_site = offset(SERVICE, "new User()", "User");
    let class = |text: &str| Some(("src/Models/User.php".to_string(), offset(text, "class User", "User")));
    assert_eq!(definition(&store, "src/Service.php", use_site), class(USER), "the instantiation");
    assert_eq!(
        definition(&store, "src/Service.php", offset(SERVICE, "use App\\Models\\User", "User")),
        class(USER),
        "the name the `use` binds"
    );

    write(dir.path(), "src/Models/User.php", USER_MOVED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/Service.php", use_site),
        class(USER_MOVED),
        "the class moved, and the unchanged importer is re-stitched"
    );

    write(dir.path(), "src/Models/User.php", USER_RENAMED);
    scan_repo(dir.path(), &mut store);
    assert_eq!(
        definition(&store, "src/Service.php", use_site),
        None,
        "the file no longer declares the class"
    );
}
