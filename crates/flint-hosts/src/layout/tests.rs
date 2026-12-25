use super::*;
use std::io::Read;

fn layout() -> Layout {
    Layout::default()
        .file("b/source.txt", b"source")
        .unwrap()
        .file("a/core", b"core")
        .unwrap()
}

fn zip_entries(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|index| {
            let mut entry = archive.by_index(index).unwrap();
            let mut bytes = vec![];
            entry.read_to_end(&mut bytes).unwrap();
            (entry.name().unwrap().into_owned(), bytes)
        })
        .collect()
}

#[test]
fn archives_are_reproducible_and_hold_the_sorted_files() {
    let directory = tempfile::tempdir().unwrap();
    let expected = vec![
        ("a/core".to_owned(), b"core".to_vec()),
        ("b/source.txt".to_owned(), b"source".to_vec()),
    ];
    let first = directory.path().join("first.zip");
    let second = directory.path().join("second.zip");
    write_archive(&layout(), Format::Zip, &first).unwrap();
    write_archive(&layout(), Format::Zip, &second).unwrap();
    assert_eq!(std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap());
    assert_eq!(zip_entries(&first), expected);
}

#[test]
fn staging_reuses_the_directory_for_identical_content() {
    let root = tempfile::tempdir().unwrap();
    let staged = stage(root.path(), &layout()).unwrap();
    assert_eq!(std::fs::read(staged.join("a/core")).unwrap(), b"core");
    assert_eq!(stage(root.path(), &layout()).unwrap(), staged);
    let changed = layout().file("c/extra.txt", b"extra").unwrap();
    assert_ne!(stage(root.path(), &changed).unwrap(), staged);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
}

#[test]
fn rejects_duplicate_and_escaping_layout_paths() {
    assert!(Layout::default().file("../escape.txt", b"x").is_err());
    assert!(Layout::default().file("/abs.txt", b"x").is_err());
    assert!(Layout::default().file("a\\b.txt", b"x").is_err());
    assert!(
        Layout::default()
            .file("a/one.txt", b"1")
            .unwrap()
            .file("a/one.txt", b"2")
            .is_err()
    );
}
