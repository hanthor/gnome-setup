/* SPDX-License-Identifier: GPL-3.0-or-later */

//! Checks that the strings of every page reach the translation catalogs in `po/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn entries(file: &str) -> Vec<String> {
    fs::read_to_string(root().join(file))
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

fn source_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            source_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs" || ext == "blp") {
            files.push(path);
        }
    }
}

#[test]
fn potfiles_lists_every_file_with_translatable_strings() {
    let potfiles = entries("po/POTFILES");
    let mut files = Vec::new();
    source_files(&root().join("src"), &mut files);

    let mut missing: Vec<_> = files
        .iter()
        .filter(|path| {
            let source = fs::read_to_string(path).unwrap();
            source.contains("_(\"") || source.contains("gettext(\"")
        })
        .map(|path| path.strip_prefix(root()).unwrap().to_str().unwrap().to_owned())
        .filter(|path| !potfiles.contains(path))
        .collect();
    missing.sort();

    assert!(missing.is_empty(), "missing from po/POTFILES: {missing:#?}");
}

#[test]
fn german_is_translated() {
    assert!(entries("po/LINGUAS").contains(&"de".to_owned()));
}

#[test]
fn catalogs_are_valid() {
    for lang in entries("po/LINGUAS") {
        let status = Command::new("msgfmt")
            .args(["--check", "--output-file=/dev/null"])
            .arg(root().join(format!("po/{lang}.po")))
            .status()
            .expect("msgfmt (gettext) is needed to check the catalogs");
        assert!(status.success(), "po/{lang}.po is invalid");
    }
}
