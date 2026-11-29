use super::*;
use std::fs;

const SMALL: Thresholds = Thresholds {
    data_min_bytes: 1000,
    data_min_percent: 95,
    floor_auto_min_files: 3,
};

fn scope() -> DocumentScope {
    DocumentScope::new(&[]).expect("scope")
}

fn touch(root: &Path, rel: &str, bytes: usize) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; bytes]).unwrap();
}

fn monorepo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".gitignore"), "node_modules/\n").unwrap();
    touch(root, "WORKSPACE", 10);
    touch(root, "app/BUILD", 10);
    touch(root, "app/main.py", 10);
    touch(root, "infra/main.tf", 10);
    touch(root, "infra/prod/terraform.tfstate", 10);
    touch(root, "node_modules/pkg/index.js", 10);
    for i in 0..3 {
        touch(root, &format!("build/scripts/s{i}.sh"), 10);
    }
    touch(root, "vendor/lib/a.go", 10);
    for i in 0..4 {
        touch(root, &format!("demo/data/rows{i}.csv"), 400);
    }
    touch(root, "demo/README.md", 10);
    touch(root, "docs/guide.md", 10);
    tmp
}

fn with_kept(report: &MonorepoReport, kept_documents: usize) -> MonorepoReport {
    MonorepoReport {
        kept_documents,
        ..report.clone()
    }
}

fn apply_all(report: &MonorepoReport, kept_docs: usize) -> Preset {
    resolve(
        propose(&with_kept(report, kept_docs), &SMALL),
        Mode::Yes,
        &mut std::io::empty(),
        &mut Vec::new(),
    )
    .expect("resolve")
}

#[test]
fn detect_finds_bazel_terraform_data_and_floor_directories() {
    let tmp = monorepo();
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    assert!(report.bazel);
    assert_eq!(report.terraform_files, 1);
    assert_eq!(
        report.floor_dirs,
        [
            FloorDir {
                name: "build".into(),
                files: 3,
                bytes: 30
            },
            FloorDir {
                name: "vendor".into(),
                files: 1,
                bytes: 10
            },
        ],
        "node_modules is gitignored and not a suggested directory"
    );
    assert_eq!(
        report.data_dirs,
        [DataDir {
            dir: "demo/data".into(),
            files: 4,
            docs: 4,
            kept_docs: 0,
            bytes: 1600
        }],
        "demo is only 80% data (its README), demo/data qualifies"
    );
    assert_eq!(
        report.state_hits,
        [StateHit {
            glob: "**/*.tfstate",
            what: "Terraform state",
            files: 1,
            docs: 0,
            kept_docs: 0,
            bytes: 10
        }]
    );
    assert_eq!(report.scan_files, 12, "floor and ignored files are not counted");
    assert_eq!(report.document_files, 2 + 4);
    assert_eq!(report.kept_documents, 2, "the csv files are document-like but not kept");
}

#[test]
fn documents_under_floor_directories_do_not_count_as_kept() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join(".git")).unwrap();
    touch(tmp.path(), "src/main.rs", 10);
    touch(tmp.path(), "guides/a.md", 10);
    for i in 0..5 {
        touch(tmp.path(), &format!(".venv/lib/pkg/d{i}.md"), 10);
    }
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    assert_eq!(report.scan_files, 2);
    assert_eq!(report.document_files, 1);
    assert_eq!(report.kept_documents, 1, "the .venv documents are outside the scan");
    let preset = apply_all(&report, report.kept_documents);
    assert_eq!(expected_files(&report, &preset), 2);
}

#[test]
fn the_bazel_lockfile_is_not_proposed_for_exclusion() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join(".git")).unwrap();
    touch(tmp.path(), "MODULE.bazel", 10);
    touch(tmp.path(), "MODULE.bazel.lock", 10);
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    assert!(report.state_hits.is_empty(), "{:?}", report.state_hits);
    assert!(propose(&report, &SMALL).is_empty());
}

#[test]
fn nothing_is_proposed_for_an_ordinary_repository() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join(".git")).unwrap();
    touch(tmp.path(), "src/main.rs", 10);
    touch(tmp.path(), "README.md", 10);
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    assert!(!report.bazel);
    assert!(propose(&with_kept(&report, 1), &SMALL).is_empty());
    let preset = apply_all(&report, 1);
    assert_eq!(
        apply_to_scaffold(crate::cli::init::INIT_SCAFFOLD_TOML, &preset),
        crate::cli::init::INIT_SCAFFOLD_TOML
    );
}

#[test]
fn yes_applies_confident_proposals_and_comments_the_rest() {
    let tmp = monorepo();
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    let preset = apply_all(&report, 2);
    let applied: Vec<(Setting, &str)> = preset.applied.iter().map(|p| (p.setting, p.entry.as_str())).collect();
    assert_eq!(
        applied,
        [
            (Setting::FloorAllow, "build"),
            (Setting::ScanExclude, "demo/data/**"),
            (Setting::ScanExclude, "**/*.tfstate"),
        ]
    );
    assert_eq!(preset.commented.len(), 1);
    assert!(
        preset.commented[0].starts_with("vendor  # vendor/ is in the repository"),
        "{:?}",
        preset.commented
    );
}

#[test]
fn preview_applies_nothing_and_interactive_follows_the_answers() {
    let tmp = monorepo();
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    let proposals = propose(&with_kept(&report, 2), &SMALL);
    let total = proposals.len();
    let preview = resolve(proposals.clone(), Mode::Preview, &mut std::io::empty(), &mut Vec::new()).unwrap();
    assert!(preview.applied.is_empty());
    assert_eq!(preview.commented.len(), total);

    let mut answers = std::io::Cursor::new(b"a\n\nx\napply\n".to_vec());
    let mut prompts = Vec::new();
    let preset = resolve(proposals, Mode::Interactive, &mut answers, &mut prompts).unwrap();
    let entries: Vec<&str> = preset.applied.iter().map(|p| p.entry.as_str()).collect();
    assert_eq!(entries, ["build", "**/*.tfstate"]);
    assert!(
        String::from_utf8(prompts)
            .unwrap()
            .contains("vendor: vendor/ is in the repository")
    );
}

#[test]
fn embed_is_turned_off_only_when_documents_dominate() {
    let report = MonorepoReport {
        scan_files: 10_000,
        ..MonorepoReport::default()
    };
    for (kept, off) in [(0, false), (499, false), (2000, true)] {
        assert_eq!(
            propose(&with_kept(&report, kept), &SMALL).is_empty(),
            !off,
            "{kept} documents"
        );
    }
    let docs_heavy = MonorepoReport {
        scan_files: 900,
        ..MonorepoReport::default()
    };
    assert_eq!(
        propose(&with_kept(&docs_heavy, 500), &SMALL).len(),
        1,
        "more than half of the tree"
    );
    assert!(propose(&with_kept(&docs_heavy, 400), &SMALL).is_empty());
}

#[test]
fn document_share_is_measured_against_the_scope_after_data_exclusions() {
    let report = MonorepoReport {
        scan_files: 3000,
        data_dirs: vec![DataDir {
            dir: "data".into(),
            files: 2400,
            docs: 0,
            kept_docs: 0,
            bytes: 1,
        }],
        ..MonorepoReport::default()
    };
    let proposals = propose(&with_kept(&report, 600), &SMALL);
    assert!(
        proposals.iter().any(|p| p.setting == Setting::EmbedOff),
        "{proposals:?}"
    );
}

#[test]
fn rejected_document_like_files_do_not_dilute_the_embedding_share() {
    let report = MonorepoReport {
        scan_files: 3000,
        document_files: 3000,
        ..MonorepoReport::default()
    };
    let proposals = propose(&with_kept(&report, 600), &SMALL);
    assert!(
        proposals.iter().any(|p| p.setting == Setting::EmbedOff),
        "{proposals:?}"
    );
}

#[test]
fn documents_in_excluded_data_directories_do_not_count_toward_embedding() {
    let report = MonorepoReport {
        scan_files: 1000,
        document_files: 600,
        data_dirs: vec![DataDir {
            dir: "data".into(),
            files: 700,
            docs: 550,
            kept_docs: 550,
            bytes: 1,
        }],
        ..MonorepoReport::default()
    };
    assert!(
        propose(&with_kept(&report, 600), &SMALL)
            .iter()
            .all(|p| p.setting != Setting::EmbedOff)
    );
    let preset = apply_all(&report, 600);
    assert_eq!(expected_files(&with_kept(&report, 600), &preset), 300);
}

#[test]
fn excluded_csv_files_do_not_remove_kept_documents_from_the_scope() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join(".git")).unwrap();
    for i in 0..40 {
        touch(tmp.path(), &format!("data/rows{i}.csv"), 400);
    }
    for i in 0..5 {
        touch(tmp.path(), &format!("guides/g{i}.md"), 10);
    }
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    assert_eq!(report.data_dirs.len(), 1);
    assert_eq!(report.data_dirs[0].docs, 40, "csv files are document-like");
    assert_eq!(
        report.data_dirs[0].kept_docs, 0,
        "csv is not in the document include list"
    );
    assert_eq!(report.document_files, 45);
    let kept_docs = 5;
    let preset = apply_all(&report, kept_docs);
    assert_eq!(expected_files(&with_kept(&report, kept_docs), &preset), 5);
}

#[test]
fn documents_in_a_dropped_scratch_directory_are_not_removed_twice() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join(".git")).unwrap();
    for i in 0..150 {
        touch(tmp.path(), &format!("data/rows{i}.csv"), 400);
    }
    for i in 0..3 {
        touch(tmp.path(), &format!("data/legacy/n{i}.md"), 10);
        touch(tmp.path(), &format!("data/live/n{i}.md"), 10);
    }
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    assert_eq!(report.data_dirs[0].kept_docs, 6);
    let scratch = DocumentScope::new(&["data/legacy/**".to_string()]).unwrap();
    let report = detect_with(tmp.path(), &SMALL, &scratch).expect("detect");
    assert_eq!(
        report.data_dirs[0].docs, 156,
        "the broad count still includes every document-like file"
    );
    assert_eq!(
        report.data_dirs[0].kept_docs, 3,
        "legacy documents were already dropped by the scratch glob"
    );
}

#[test]
fn a_state_file_inside_a_data_directory_is_counted_once() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join(".git")).unwrap();
    for i in 0..40 {
        touch(tmp.path(), &format!("data/rows{i}.csv"), 400);
    }
    touch(tmp.path(), "data/terraform.tfstate", 10);
    touch(tmp.path(), "infra/terraform.tfstate", 10);
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    assert_eq!(report.data_dirs.len(), 1);
    assert_eq!(report.data_dirs[0].files, 41);
    assert_eq!(report.state_hits.len(), 1);
    assert_eq!(report.state_hits[0].files, 1, "only the file outside data/");
}

#[test]
fn a_multi_line_suggestion_is_commented_on_every_line() {
    let preset = Preset {
        commented: vec!["data\nmax_file_bytes = 1\n#  # note".to_string()],
        ..Preset::default()
    };
    let scaffold = apply_to_scaffold(crate::cli::init::INIT_SCAFFOLD_TOML, &preset);
    crate::config::parse_str(&scaffold).expect("every physical line stays a comment");
    assert!(scaffold.contains("#   max_file_bytes = 1\n"), "{scaffold}");
}

#[test]
fn applied_preset_parses_into_the_expected_config() {
    let tmp = monorepo();
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    let preset = apply_all(&report, 2500);
    let scaffold = apply_to_scaffold(crate::cli::init::INIT_SCAFFOLD_TOML, &preset);
    let cfg = crate::config::parse_str(&scaffold).expect("scaffold with the preset parses and validates");
    assert_eq!(cfg.scan.floor_allow, ["build"]);
    let mut expected = crate::config::Config::with_defaults().scan.exclude;
    expected.extend(["demo/data/**".to_string(), "**/*.tfstate".to_string()]);
    assert_eq!(cfg.scan.exclude, expected);
    assert!(!cfg.documents.embed);
    assert!(
        scaffold.contains("#   vendor  # vendor/ is in the repository"),
        "{scaffold}"
    );
}

#[test]
fn expected_files_account_for_each_applied_change() {
    let tmp = monorepo();
    let report = detect_with(tmp.path(), &SMALL, &scope()).expect("detect");
    let preset = apply_all(&report, 2);
    // 12 walked + 3 build files - 4 data files - 1 state file = 10; its 2 documents are all kept
    assert_eq!(expected_files(&with_kept(&report, 2), &preset), 10);
    let summary = render_summary(&with_kept(&report, 2), &preset);
    assert!(
        summary.contains("monorepo layout: Bazel, Terraform (1 .tf files)"),
        "{summary}"
    );
    assert!(summary.contains("about 10 files, first scan roughly 1 s"), "{summary}");
    assert!(summary.contains("applied: build"), "{summary}");
}

#[test]
fn estimate_switches_from_seconds_to_minutes() {
    for (files, text) in [
        (0, "1 s"),
        (300, "1 s"),
        (26_699, "88 s"),
        (27_000, "2 min"),
        (99_000, "6 min"),
    ] {
        assert_eq!(estimate(files), text, "{files} files");
    }
}
