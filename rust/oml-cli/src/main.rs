//! `oml`: an example Open Model Link client for the terminal.
//!
//! It keeps one app key and the host it paired with in a state folder. The key file is as
//! private as the folder's file permissions make it: this is an example, not a key store.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oml_client::{Client, PairingState, needs_pairing_again};
use oml_proto::EndpointId;
use oml_proto::display::clean;
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::Offer;
use serde_json::{Value, json};

const USAGE: &str = "\
Usage:
  oml pair <offer> --manifest <file> [--state <folder>]
      Pair with the host an offer names. <offer> is the oml:pair?... text the host shows.
  oml get <path> [--state <folder>]
      Send GET <path> to the paired host and print the answer, for example /oml/v0/grant.

The state folder (default: .oml) holds this app's key and the paired host.";

#[derive(Debug, PartialEq)]
enum Command {
    Pair {
        offer: String,
        manifest: PathBuf,
        state: PathBuf,
    },
    Get {
        path: String,
        state: PathBuf,
    },
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut positional = Vec::new();
    let mut manifest = None;
    let mut state = PathBuf::from(".oml");
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--manifest" => {
                manifest = Some(PathBuf::from(rest.next().ok_or("--manifest needs a file")?))
            }
            "--state" => state = PathBuf::from(rest.next().ok_or("--state needs a folder")?),
            other if other.starts_with("--") => return Err(format!("unknown option {other}")),
            other => positional.push(other),
        }
    }
    match positional.as_slice() {
        ["pair", offer] => Ok(Command::Pair {
            offer: (*offer).to_owned(),
            manifest: manifest.ok_or("pair needs --manifest <file>")?,
            state,
        }),
        ["get", path] if manifest.is_none() => Ok(Command::Get {
            path: (*path).to_owned(),
            state,
        }),
        _ => Err("expected: pair <offer>, or get <path>".into()),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Reads the app key, or makes one on first use. On Unix the file is readable by its owner
/// only.
fn load_or_create_key(state: &Path) -> Result<[u8; 32], String> {
    let path = state.join("key");
    if path.exists() {
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let id: EndpointId = text
            .trim()
            .parse()
            .map_err(|_| format!("{} is not a key file", path.display()))?;
        return Ok(*id.as_bytes());
    }
    std::fs::create_dir_all(state).map_err(|e| format!("{}: {e}", state.display()))?;
    let key = oml_client::generate_key();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // The same 64 hex digits an id is written with; the type is reused for its hex only.
    writeln!(file, "{}", EndpointId::from_bytes(key))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(key)
}

async fn pair(offer: &str, manifest: &Path, state: &Path) -> Result<(), String> {
    let offer = Offer::parse(offer).map_err(|e| format!("the offer can't be used: {e}"))?;
    let text = std::fs::read(manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let manifest = manifest::parse(&text, V01_TYPES)
        .map_err(|e| format!("the manifest is not valid: {e:?}"))?;

    // §1.2: the user confirms the host by name before anything is sent.
    let name = offer.name.as_deref().map(clean).unwrap_or_default();
    println!(
        "Host: {}",
        if name.is_empty() { "(no name)" } else { &name }
    );
    println!("Id:   {}", offer.host_id);
    print!("Pair with this host? [y/N] ");
    std::io::stdout().flush().ok();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        return Err("not paired".into());
    }

    let client = Client::new(&load_or_create_key(state)?)
        .await
        .map_err(|e| e.to_string())?;
    let connection = client
        .connect_to_offer(&offer, now())
        .await
        .map_err(|e| e.to_string())?;
    let pending = connection
        .pair(&offer, &manifest)
        .await
        .map_err(|e| e.to_string())?;
    println!("\nCheck phrase: {}", pending.phrase);
    println!("Approve on the host only if it shows the same phrase. Waiting…");
    let grant = loop {
        match connection
            .pairing_state(&pending.pending_id)
            .await
            .map_err(|e| e.to_string())?
        {
            PairingState::Pending => tokio::time::sleep(Duration::from_secs(1)).await,
            PairingState::Approved(grant) => break grant,
            PairingState::Refused => return Err("the host refused the pairing".into()),
            PairingState::Expired => return Err("the pairing request expired".into()),
        }
    };
    client.close().await;

    let host =
        json!({ "host_id": offer.host_id.to_string(), "addrs": offer.addrs, "grant": grant });
    let path = state.join("host.json");
    std::fs::write(&path, format!("{host:#}\n")).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("Paired. Saved to {}.", path.display());
    Ok(())
}

async fn get(path: &str, state: &Path) -> Result<(), String> {
    let host_file = state.join("host.json");
    let text = std::fs::read_to_string(&host_file)
        .map_err(|_| "not paired yet: run `oml pair` first".to_owned())?;
    let host: Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", host_file.display()))?;
    let broken = || format!("{} is not a saved host", host_file.display());
    let host_id: EndpointId = host["host_id"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(broken)?;
    let addrs: Vec<std::net::SocketAddr> =
        serde_json::from_value(host["addrs"].clone()).map_err(|_| broken())?;

    let client = Client::new(&load_or_create_key(state)?)
        .await
        .map_err(|e| e.to_string())?;
    let connection = client
        .connect(&host_id, &addrs)
        .await
        .map_err(|e| e.to_string())?;
    let reply = connection
        .call(http::Method::GET, path, None)
        .await
        .map_err(|e| {
            if needs_pairing_again(&e) {
                format!("{e}. This app is no longer paired; pair again.")
            } else {
                e.to_string()
            }
        })?;
    client.close().await;
    println!("{:#}", reply.json);
    let t = reply.timings;
    eprintln!(
        "connect {:?}, first byte {:?}, total {:?}",
        t.connect, t.first_byte, t.total
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse_args(&args) {
        Ok(command) => command,
        Err(problem) => {
            eprintln!("oml: {problem}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("oml: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        match &command {
            Command::Pair {
                offer,
                manifest,
                state,
            } => pair(offer, manifest, state).await,
            Command::Get { path, state } => get(path, state).await,
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            // The text may come from the host: strip what could steer the terminal.
            eprintln!("oml: {}", clean(&problem));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn the_two_commands_parse() {
        assert_eq!(
            parse_args(&args(&["pair", "oml:pair?x", "--manifest", "m.json"])),
            Ok(Command::Pair {
                offer: "oml:pair?x".into(),
                manifest: "m.json".into(),
                state: ".oml".into()
            })
        );
        assert_eq!(
            parse_args(&args(&["--state", "s", "get", "/oml/v0/grant"])),
            Ok(Command::Get {
                path: "/oml/v0/grant".into(),
                state: "s".into()
            })
        );
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            &["pair", "oml:pair?x"][..],
            &["pair", "--manifest", "m.json"],
            &["get"],
            &["get", "/a", "/b"],
            &["get", "/a", "--manifest", "m.json"],
            &["get", "/a", "--verbose"],
            &["chat", "hi"],
            &["get", "/a", "--state"],
            &[],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_key_is_made_once_and_read_back() {
        let state = std::env::temp_dir().join(format!("oml-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let first = load_or_create_key(&state).unwrap();
        assert_eq!(load_or_create_key(&state).unwrap(), first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(state.join("key"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        std::fs::write(state.join("key"), "not a key").unwrap();
        assert!(load_or_create_key(&state).is_err());
        std::fs::remove_dir_all(&state).unwrap();
    }
}
