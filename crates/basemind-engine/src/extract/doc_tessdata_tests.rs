use std::path::Path;

use super::Tessdata;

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
