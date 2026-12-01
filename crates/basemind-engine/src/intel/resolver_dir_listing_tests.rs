use super::*;

fn listing_of(names: &[&str], dirs: &[&str]) -> (tempfile::TempDir, DirListing) {
    let tmp = tempfile::tempdir().expect("tempdir");
    for name in names {
        fs::write(tmp.path().join(name), "").expect("write");
    }
    for name in dirs {
        fs::create_dir(tmp.path().join(name)).expect("mkdir");
    }
    let listing = DirListing::read(tmp.path()).expect("read");
    (tmp, listing)
}

#[test]
fn files_directories_and_absent_names_are_told_apart() {
    let (_tmp, listing) = listing_of(&["index.ts"], &["lib"]);

    assert_eq!(listing.lookup("index.ts"), Lookup::File);
    assert_eq!(listing.lookup("lib"), Lookup::Dir);
    assert_eq!(listing.lookup("index.tsx"), Lookup::Absent);
}

#[test]
fn a_name_equal_under_case_folding_is_left_to_the_file_system() {
    let (_tmp, listing) = listing_of(&["Index.ts"], &[]);

    assert_eq!(listing.lookup("index.ts"), Lookup::Unknown);
    assert_eq!(listing.lookup("Index.ts"), Lookup::File);
}

#[test]
fn an_absent_name_in_a_directory_with_a_non_ascii_entry_is_left_to_the_file_system() {
    let (_tmp, listing) = listing_of(&["\u{17f}.ts"], &[]);

    assert_eq!(listing.lookup("s.ts"), Lookup::Unknown);
}

#[test]
fn only_windows_treats_a_tilde_name_as_a_possible_short_alias() {
    assert_eq!(may_be_short_alias("LONGFI~1.TS"), cfg!(windows));
    assert!(!may_be_short_alias("longfile.ts"));
}

#[test]
fn a_non_ascii_name_is_left_to_the_file_system() {
    let (_tmp, listing) = listing_of(&[], &[]);

    assert_eq!(listing.lookup("caf\u{e9}.ts"), Lookup::Unknown);
}

#[cfg(unix)]
#[test]
fn a_symlink_is_left_to_the_file_system() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::os::unix::fs::symlink("target", tmp.path().join("link.ts")).expect("symlink");
    let listing = DirListing::read(tmp.path()).expect("read");

    assert_eq!(listing.lookup("link.ts"), Lookup::Unknown);
}

#[test]
fn a_directory_over_the_bound_answers_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for i in 0..=MAX_LISTED {
        fs::write(tmp.path().join(format!("f{i}.ts")), "").expect("write");
    }
    let listing = DirListing::read(tmp.path()).expect("read");

    assert_eq!(listing.lookup("f0.ts"), Lookup::Unknown);
    assert_eq!(listing.lookup("missing.ts"), Lookup::Unknown);
}

#[test]
fn a_missing_directory_is_an_error() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let error = DirListing::read(&tmp.path().join("absent")).expect_err("missing");

    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}
