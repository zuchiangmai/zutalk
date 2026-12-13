use std::fs;
use zutalk::diagnostics::save_as;

#[test]
fn save_preserves_the_file_and_only_replaces_the_selected_zip() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.zip");
    let target = dir.path().join("diagnostic report.zip");
    fs::write(&source, b"PK\x03\x04\x80").unwrap();
    save_as(&source, &target.with_extension("")).unwrap();
    assert_eq!(fs::read(&target).unwrap(), fs::read(&source).unwrap());
    fs::write(&target, b"previous").unwrap();
    assert!(save_as(&source, &target.with_extension("")).is_err());
    assert!(save_as(&dir.path().join("missing"), &target).is_err());
    assert!(save_as(&source, &target.with_extension("txt")).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"previous");
    save_as(&source, &target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), fs::read(&source).unwrap());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}
