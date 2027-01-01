//! The conformance suite's manifest fixtures: every valid one passes, and every invalid one is
//! refused by the check `cases.json` names.

use std::path::{Path, PathBuf};

use oml_proto::manifest::{self, Check, V01_TYPES};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/fixtures/manifests")
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && !p.ends_with("cases.json"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures in {}", dir.display());
    files
}

#[test]
fn valid_fixtures_pass() {
    for path in json_files(&fixtures().join("valid")) {
        let text = std::fs::read(&path).unwrap();
        if let Err(e) = manifest::parse(&text, V01_TYPES) {
            panic!("{}: {e}", path.display());
        }
    }
}

#[test]
fn invalid_fixtures_fail_the_named_check() {
    let dir = fixtures().join("invalid");
    let cases: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("cases.json")).unwrap()).unwrap();
    let files = json_files(&dir);
    assert_eq!(
        files.len(),
        cases.as_object().unwrap().len(),
        "cases.json lists every fixture"
    );
    for path in files {
        let name = path.file_name().unwrap().to_str().unwrap();
        let want = match cases[name]["rule"].as_str() {
            Some("schema") => Check::Schema,
            Some("rule") => Check::Rule,
            Some("i-json") => Check::IJson,
            other => panic!("{name}: unknown rule {other:?}"),
        };
        match manifest::parse(&std::fs::read(&path).unwrap(), V01_TYPES) {
            Ok(_) => panic!("{name} passed"),
            Err(e) => assert_eq!(e.check, want, "{name}: {e}"),
        }
    }
}
