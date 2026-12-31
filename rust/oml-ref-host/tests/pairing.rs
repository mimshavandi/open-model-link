//! The `oml-ref-host` program itself, driven through its terminal, with the client crate as
//! the app: an offer, a refusal, an approval bound to the check phrase, the grant, the list,
//! a revocation, and what is left on disk.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::Method;
use oml_client::{Client, PairingState, needs_pairing_again};
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::Offer;
use serde_json::{Value, json};

const MANIFEST: &str = r#"{"oml":"0.1","app":{"name":"Test App","developer":"Tests"},
    "purpose":"Tests.","capabilities":[
    {"id":"writer","type":"chat","purpose":"Writes.","required":true},
    {"id":"extra","type":"chat","purpose":"More."}]}"#;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The running host: what it has printed so far, and its input.
struct Terminal {
    child: Child,
    input: ChildStdin,
    shown: Arc<Mutex<String>>,
    read_to: usize,
}

impl Terminal {
    fn start(state: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_oml-ref-host"))
            .args([
                "pair",
                "--listen",
                "127.0.0.1:0",
                "--name",
                "Test Host",
                "--state",
            ])
            .arg(state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let shown = Arc::new(Mutex::new(String::new()));
        let (sink, mut output) = (shown.clone(), child.stdout.take().unwrap());
        std::thread::spawn(move || {
            let mut piece = [0u8; 4096];
            while let Ok(n @ 1..) = output.read(&mut piece) {
                sink.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&piece[..n]));
            }
        });
        Self {
            input: child.stdin.take().unwrap(),
            child,
            shown,
            read_to: 0,
        }
    }

    /// Waits until the host has printed `text` after everything read so far, and returns
    /// what came up to its end.
    async fn wait_for(&mut self, text: &str) -> String {
        for _ in 0..1000 {
            let shown = self.shown.lock().unwrap().clone();
            if let Some(at) = shown[self.read_to..].find(text) {
                let end = self.read_to + at + text.len();
                let passed = shown[self.read_to..end].to_owned();
                self.read_to = end;
                return passed;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "the host never printed {text:?}; it printed:\n{}",
            self.shown.lock().unwrap()
        );
    }

    fn type_line(&mut self, line: &str) {
        writeln!(self.input, "{line}").unwrap();
        self.input.flush().unwrap();
    }

    /// The next offer the host shows, as the text under its code.
    async fn offer(&mut self) -> Offer {
        self.wait_for("copy this text into it:\n").await;
        let rest = self.wait_for("\nIt works once").await;
        Offer::parse(rest.lines().next().unwrap()).unwrap()
    }
}

fn scratch() -> PathBuf {
    let folder = std::env::temp_dir().join(format!("oml-ref-host-pairing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&folder).unwrap();
    std::fs::write(
        folder.join("models.json"),
        r#"[{"id":"small","name":"Small","type":"chat"}]"#,
    )
    .unwrap();
    folder
}

fn offline(state: &Path, command: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_oml-ref-host"))
        .args(command)
        .arg("--state")
        .arg(state)
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), said)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_pairs_with_the_reference_host_and_is_revoked() {
    let state = scratch();
    let mut host = Terminal::start(&state);
    let app_manifest = manifest::parse(MANIFEST.as_bytes(), V01_TYPES).unwrap();
    let client = Client::new(&oml_client::generate_key()).await.unwrap();
    let app_id = client.id().to_string();

    // While the host runs, another program can't work on its folder.
    host.wait_for("Listening on 127.0.0.1:").await;
    let (ok, said) = offline(&state, &["list"]);
    assert!(!ok && said.contains("a host is running"), "{said}");

    // First try: the person types something that is not the check phrase. Refused.
    let offer = host.offer().await;
    assert_eq!(offer.name.as_deref(), Some("Test Host"));
    let connection = client.connect_to_offer(&offer, now()).await.unwrap();
    let pending = connection.pair(&offer, &app_manifest, now()).await.unwrap();
    let screen = host.wait_for("Approve \"writer\"? [Y/n]").await;
    for expected in [
        "Declared by the app, not verified:",
        "Name:      Test App",
        &format!("App id: {app_id}"),
        &format!("Check phrase: {}", pending.phrase),
        "Model: small (runs on this computer",
    ] {
        assert!(
            screen.contains(expected),
            "missing {expected:?} in:\n{screen}"
        );
    }
    host.type_line("");
    host.wait_for("Approve \"extra\"? [Y/n]").await;
    host.type_line("n");
    host.wait_for("Requests a minute [60]:").await;
    host.type_line("");
    host.wait_for("Requests at once [2]:").await;
    host.type_line("");
    host.wait_for("Type the check phrase to approve.").await;
    host.type_line("y");
    host.wait_for("Refused. Nothing was granted.").await;
    let state_now = connection
        .wait_for_pairing(&pending, Duration::from_millis(20))
        .await
        .unwrap();
    assert!(matches!(state_now, PairingState::Refused), "{state_now:?}");

    // Second try, with a new offer: the phrase is typed, with other limits.
    host.type_line("pair");
    let offer = host.offer().await;
    let connection = client.connect_to_offer(&offer, now()).await.unwrap();
    let pending = connection.pair(&offer, &app_manifest, now()).await.unwrap();
    host.wait_for("Approve \"writer\"? [Y/n]").await;
    host.type_line("y");
    host.wait_for("Approve \"extra\"? [Y/n]").await;
    host.type_line("maybe");
    host.wait_for("Answer y or n.").await;
    host.type_line("n");
    host.wait_for("Requests a minute [60]:").await;
    host.type_line("none");
    host.wait_for("A number from 1 to 100000").await;
    host.type_line("30");
    host.wait_for("Requests at once [2]:").await;
    host.type_line("");
    host.wait_for("Type the check phrase to approve.").await;
    host.type_line(&pending.phrase.to_string());
    host.wait_for("Approved. The app is paired.").await;
    let state_now = connection
        .wait_for_pairing(&pending, Duration::from_millis(20))
        .await
        .unwrap();
    assert!(
        matches!(state_now, PairingState::Approved(_)),
        "{state_now:?}"
    );

    // The grant is what was approved: one capability with the matching model, the new limit.
    let grant = connection
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap()
        .json;
    assert_eq!(
        grant["capabilities"],
        json!([{"id": "writer", "type": "chat", "models": ["small"]}])
    );
    assert_eq!(grant["limits"]["requests_per_minute"], 30);
    let info = connection
        .call(Method::GET, "/oml/v0/host", None)
        .await
        .unwrap()
        .json;
    assert_eq!(info["name"], "Test Host");
    assert_eq!(info["implementation"]["name"], "oml-ref-host");

    // It is on disk, and the list shows it.
    let saved: Value =
        serde_json::from_slice(&std::fs::read(state.join("grants.json")).unwrap()).unwrap();
    assert_eq!(saved["grants"][0]["app_id"], app_id);
    host.type_line("list");
    host.wait_for(&format!("App id: {app_id}")).await;
    host.wait_for("- writer (chat): small").await;

    // Revoked at the terminal: the app is cut off at once and told to pair again.
    host.type_line(&format!("revoke {app_id}"));
    host.wait_for("Revoked. The app's connections are closed.")
        .await;
    let error = connection
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap_err();
    assert!(needs_pairing_again(&error), "{error:?}");
    client.close().await;

    host.type_line("quit");
    assert!(host.child.wait().unwrap().success());

    // What stays: no grant, and that this app's grant ended.
    let saved: Value =
        serde_json::from_slice(&std::fs::read(state.join("grants.json")).unwrap()).unwrap();
    assert_eq!(saved["grants"], json!([]));
    assert_eq!(saved["ended"][0][0], app_id);
    let (ok, said) = offline(&state, &["list"]);
    assert!(ok && said.contains("No app is paired."), "{said}");
    let (ok, said) = offline(&state, &["revoke", &app_id]);
    assert!(!ok && said.contains("no paired app"), "{said}");
    std::fs::remove_dir_all(&state).unwrap();
}
