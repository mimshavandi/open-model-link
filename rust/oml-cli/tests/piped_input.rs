//! The `oml` program itself, with standard input from a pipe.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const MANIFEST: &str = r#"{"oml":"0.1","app":{"name":"Test App"},"purpose":"Tests.",
    "capabilities":[{"id":"writer","type":"chat","purpose":"Writes."}]}"#;

fn scratch(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("oml-cli-piped-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("manifest.json"), MANIFEST).unwrap();
    folder
}

fn pair(folder: &std::path::Path, more: &[&str], piped: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oml"))
        .arg("pair")
        .arg("--manifest")
        .arg(folder.join("manifest.json"))
        .arg("--state")
        .arg(folder.join("state"))
        .args(more)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The program may stop before it reads: a closed pipe is then not a failure of the test.
    let _ = child.stdin.take().unwrap().write_all(piped.as_bytes());
    child.wait_with_output().unwrap()
}

/// An offer that expired long ago: the program reads and checks it, and connects nowhere.
fn expired_offer() -> String {
    format!(
        "oml:pair?v=0.1&h={}&s=AAECAwQFBgcICQoLDA0ODw&e=1000&n=Old",
        "ab".repeat(32)
    )
}

#[test]
fn a_pipe_cannot_answer_for_the_user() {
    let folder = scratch("refused");
    let out = pair(&folder, &[], &format!("{}\ny\n", expired_offer()));
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("not a terminal"), "{said}");
    // Nothing was read or shown, and no key was made.
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!folder.join("state").exists());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_scripted_run_reads_the_offer_from_the_pipe() {
    let folder = scratch("scripted");
    let out = pair(
        &folder,
        &["--assume-yes"],
        &format!("{}\n", expired_offer()),
    );
    assert!(!out.status.success());
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(shown.contains("Host name (not verified): Old"), "{shown}");
    assert!(shown.contains("--assume-yes"), "{shown}");
    assert!(!shown.contains("Pair with this host?"), "{shown}");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("expired"), "{said}");
    std::fs::remove_dir_all(&folder).unwrap();
}
