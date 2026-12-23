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

/// Every file under `src/` with translatable strings, relative to the root of the repo.
fn translatable_files() -> Vec<String> {
    let mut files = Vec::new();
    source_files(&root().join("src"), &mut files);

    let mut files: Vec<_> = files
        .iter()
        .filter(|path| {
            let source = fs::read_to_string(path).unwrap();
            source.contains("_(\"") || source.contains("gettext(\"")
        })
        .map(|path| path.strip_prefix(root()).unwrap().to_str().unwrap().to_owned())
        .collect();
    files.sort();
    files
}

#[test]
fn potfiles_lists_every_file_with_translatable_strings() {
    let potfiles = entries("po/POTFILES");
    let mut missing = translatable_files();
    missing.retain(|path| !potfiles.contains(path));

    assert!(missing.is_empty(), "missing from po/POTFILES: {missing:#?}");
}

/// German is complete, so a page can't fall back to English after choosing Deutsch.
#[test]
fn german_covers_every_string() {
    assert!(entries("po/LINGUAS").contains(&"de".to_owned()));

    let template = Path::new(env!("CARGO_TARGET_TMPDIR")).join("gnome-setup.pot");
    let output = Command::new("xgettext")
        .current_dir(root())
        .args([
            "--from-code=UTF-8",
            "--keyword=_",
            "--keyword=gettext",
            "--force-po",
        ])
        .arg("--output")
        .arg(&template)
        .args(translatable_files())
        .output()
        .expect("xgettext (gettext) is needed to extract the strings");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Strings that are only in the catalog are fine: it also has those of the `bluefin` branch
    let output = Command::new("msgcmp")
        .arg(root().join("po/de.po"))
        .arg(&template)
        .output()
        .expect("msgcmp (gettext) is needed to compare the catalog");
    assert!(
        output.status.success(),
        "po/de.po is incomplete:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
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
