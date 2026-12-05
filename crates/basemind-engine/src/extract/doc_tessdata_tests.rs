use std::path::Path;

use sha2::{Digest, Sha256};

use super::{Mismatch, Pin, Tessdata, mark_digest_for, mismatches};

fn language() -> String {
    xberg::core::config::OcrConfig::default().language.remove(0)
}

#[test]
fn no_directory_leaves_the_lookup_to_xberg() {
    let tessdata = Tessdata::resolve(None);
    assert!(matches!(tessdata, Tessdata::Unset));
    assert!(!tessdata.disables_ocr());
    assert!(tessdata.into_ocr().is_none());
}

#[test]
fn a_populated_directory_is_the_only_place_ocr_reads() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(format!("{}.traineddata", language())), b"model").expect("write");
    let tessdata = Tessdata::resolve(Some(dir.path()));
    assert!(!tessdata.disables_ocr());
    let ocr = tessdata.into_ocr().expect("a usable directory yields an OCR block");
    assert_eq!(ocr.tessdata_path.as_deref(), Some(dir.path()));
}

#[test]
fn a_file_that_is_not_the_pin_is_reported_and_still_used() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join(format!("{}.traineddata", language())),
        b"operator model",
    )
    .expect("write");

    let tessdata = Tessdata::resolve(Some(dir.path()));

    assert!(
        !tessdata.disables_ocr(),
        "the operator chose the directory, so a non-pinned file is used rather than refused"
    );
    let ocr = tessdata.into_ocr().expect("a populated directory yields an OCR block");
    assert_eq!(ocr.tessdata_path.as_deref(), Some(dir.path()));
}

#[test]
fn an_empty_directory_names_the_missing_file_and_turns_ocr_off() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tessdata = Tessdata::resolve(Some(dir.path()));
    let expected = dir.path().join(format!("{}.traineddata", language()));
    assert!(matches!(&tessdata, Tessdata::Missing(file) if *file == expected));
    assert!(tessdata.disables_ocr());
    assert!(tessdata.into_ocr().is_none());
}

#[test]
fn a_directory_that_does_not_exist_is_missing_the_file_too() {
    let tessdata = Tessdata::resolve(Some(Path::new("/nonexistent/basemind-tessdata")));
    assert!(matches!(tessdata, Tessdata::Missing(_)));
}

#[test]
fn a_missing_trained_data_file_changes_the_digest_until_it_is_installed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marked = mark_digest_for("d".to_string(), true, Some(dir.path()));
    assert_ne!(
        marked, "d",
        "a document extracted without OCR must not be reused once OCR can run"
    );

    std::fs::write(dir.path().join(format!("{}.traineddata", language())), b"model").expect("write");
    assert_eq!(mark_digest_for("d".to_string(), true, Some(dir.path())), "d");
}

#[test]
fn the_digest_is_unmarked_without_a_directory_or_an_ocr_build() {
    let empty = tempfile::tempdir().expect("tempdir");
    assert_eq!(mark_digest_for("d".to_string(), true, None), "d");
    assert_eq!(mark_digest_for("d".to_string(), false, Some(empty.path())), "d");
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn pin_with<'a>(language: &'a str, sha256: &'a str) -> Pin<'a> {
    Pin {
        language,
        sha256,
        size: 0,
    }
}

#[test]
fn a_file_with_the_pinned_hash_is_not_reported() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("eng.traineddata"), b"pinned model").expect("write");
    let expected = sha256_hex(b"pinned model");
    let pins = [pin_with("eng", expected.as_str())];
    assert_eq!(mismatches(dir.path(), &["eng".to_string()], &pins), Vec::new());
}

#[test]
fn a_modified_file_is_reported_with_both_hashes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("eng.traineddata");
    std::fs::write(&file, b"modified model").expect("write");
    let expected = sha256_hex(b"pinned model");
    let found = mismatches(dir.path(), &["eng".to_string()], &[pin_with("eng", expected.as_str())]);
    assert_eq!(
        found,
        vec![Mismatch {
            file,
            expected,
            actual: sha256_hex(b"modified model"),
        }]
    );
}

#[test]
fn a_file_replaced_after_it_was_hashed_is_hashed_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("eng.traineddata");
    let expected = sha256_hex(b"first");
    std::fs::write(&file, b"first").expect("write");
    let pins = [pin_with("eng", expected.as_str())];
    assert!(mismatches(dir.path(), &["eng".to_string()], &pins).is_empty());
    std::fs::write(&file, b"second, longer").expect("write");
    assert_eq!(mismatches(dir.path(), &["eng".to_string()], &pins).len(), 1);
}

#[test]
fn a_language_without_a_pin_or_a_file_is_not_reported() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("deu.traineddata"), b"anything").expect("write");
    let languages = ["deu".to_string(), "eng".to_string()];
    assert!(mismatches(dir.path(), &languages, &[pin_with("eng", "00")]).is_empty());
}

#[test]
fn the_pin_table_holds_the_data_the_attributions_list() {
    let attributions = include_str!("../../../../ATTRIBUTIONS.md");
    #[cfg(feature = "documents-ocr")]
    assert!(
        attributions.contains(super::TESSDATA_FAST_REVISION),
        "ATTRIBUTIONS.md must name the pinned tessdata_fast revision"
    );
    for pin in super::PINNED {
        assert!(
            attributions.contains(&format!("Tesseract `{}.traineddata`", pin.language)),
            "{} is pinned but ATTRIBUTIONS.md does not list it",
            pin.language
        );
        assert!(
            attributions.contains(pin.sha256),
            "{} is pinned to {}, which ATTRIBUTIONS.md does not list",
            pin.language,
            pin.sha256
        );
        assert!(
            attributions.contains(&format!("({} bytes)", format_thousands(pin.size))),
            "{} is pinned to {} bytes, which ATTRIBUTIONS.md does not list",
            pin.language,
            pin.size
        );
    }
}

/// `4113088` as `4,113,088`, the way `ATTRIBUTIONS.md` writes the size.
fn format_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
