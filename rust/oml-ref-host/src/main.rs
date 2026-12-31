//! `oml-ref-host`: a reference Open Model Link host for the terminal.
//!
//! It pairs with apps, keeps their grants, serves the Core endpoints (spec 07 §7.1) and
//! revokes. It serves no model yet: every capability is listed with the models its owner
//! declared, and chat comes with the next version.

mod screen;
mod state;
#[cfg(feature = "test-binding")]
mod test_mode;

// The loopback test binding lets any program on this computer act as any app (see
// conformance/README.md). It must never be in a build that people run as their host.
#[cfg(all(feature = "test-binding", not(debug_assertions)))]
compile_error!(
    "the `test-binding` feature is for testing only and can't be part of a release build: \
     build without --release, or without the feature"
);

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use oml_host::time::unix_now as now;
use oml_host::{Approval, Host, HostConfig, Limits, PendingView, ServeLimits, Server};
use oml_proto::EndpointId;
use oml_proto::display::clean;
use oml_transport::Role;
use tokio::sync::mpsc::Receiver;

use state::StateFolder;

const USAGE: &str = "\
Usage:
  oml-ref-host run  --listen <ip:port> [--listen <ip:port>] [--state <folder>] [--name <name>]
      Serve the paired apps. --listen names each local address to listen on; the host
      listens nowhere else. While it runs, type a command and press Enter:
        pair              show a new pairing offer
        list              list the paired apps
        revoke <app id>   end an app's grant and close its connections
        quit              stop the host
  oml-ref-host pair --listen <ip:port> [...]
      The same as run, and show a pairing offer at once.
  oml-ref-host list [--state <folder>]
      List the paired apps. For a host that is not running.
  oml-ref-host revoke <app id> [--state <folder>]
      End an app's grant. For a host that is not running.

The state folder (default: .oml-host) holds the host's key, its grants (grants.json) and
the models you declare (models.json, a JSON array; see rust/README.md).";

/// How long a pairing offer is valid. The spec allows at most 10 minutes (01 §1.2).
const OFFER_SECS: u64 = 5 * 60;

/// How often the host looks for a pairing request to show.
const LOOK_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, PartialEq)]
enum Command {
    Run {
        listen: Vec<SocketAddr>,
        state: PathBuf,
        name: String,
        pair_at_once: bool,
    },
    List {
        state: PathBuf,
    },
    Revoke {
        app: EndpointId,
        state: PathBuf,
    },
    #[cfg(feature = "test-binding")]
    TestMode(test_mode::Options),
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    #[cfg(feature = "test-binding")]
    if args.first().map(String::as_str) == Some("test-mode") {
        return test_mode::parse_args(&args[1..]).map(Command::TestMode);
    }
    let mut positional = Vec::new();
    let mut listen = Vec::new();
    let mut state = PathBuf::from(".oml-host");
    let mut name = "Reference host".to_owned();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = |what: &str| rest.next().ok_or(format!("{arg} needs {what}"));
        match arg.as_str() {
            "--listen" => {
                let text = value("an address, such as 192.168.1.20:4433")?;
                let addr = text
                    .parse()
                    .map_err(|_| format!("{text} is not an address and a port"))?;
                listen.push(addr);
            }
            "--state" => state = PathBuf::from(value("a folder")?),
            "--name" => name = value("a name")?.clone(),
            other if other.starts_with("--") => return Err(format!("unknown option {other}")),
            other => positional.push(other),
        }
    }
    match positional.as_slice() {
        [command @ ("run" | "pair")] if !listen.is_empty() => Ok(Command::Run {
            listen,
            state,
            name,
            pair_at_once: *command == "pair",
        }),
        ["run" | "pair"] => Err("say where to listen: --listen <ip:port>".into()),
        ["list"] if listen.is_empty() => Ok(Command::List { state }),
        ["revoke", app] if listen.is_empty() => Ok(Command::Revoke {
            app: app
                .parse()
                .map_err(|_| "an app id is 64 hex digits; `list` shows them".to_owned())?,
            state,
        }),
        _ => Err("expected: run, pair, list, or revoke <app id>".into()),
    }
}

fn host_for(state: &StateFolder, host_id: EndpointId, name: &str) -> Result<Host, String> {
    let config = HostConfig {
        host_id,
        name: name.to_owned(),
        implementation_name: "oml-ref-host".to_owned(),
        implementation_version: env!("CARGO_PKG_VERSION").to_owned(),
        models: state.models()?,
        max_request_bytes: 1024 * 1024,
    };
    Host::new(config, state.saved()?)
}

/// `list` and `revoke` as commands of their own answer no app, so they need no key and
/// make none.
const NO_ENDPOINT: EndpointId = EndpointId::from_bytes([0; 32]);

fn list(state: &Path) -> Result<(), String> {
    let state = StateFolder::open(state)?;
    let host = host_for(&state, NO_ENDPOINT, "")?;
    print!("{}", screen::grants(&host.grants(now())));
    Ok(())
}

fn revoke(app: &EndpointId, state: &Path) -> Result<(), String> {
    let state = StateFolder::open(state)?;
    let host = host_for(&state, NO_ENDPOINT, "")?;
    if !host.revoke(app, now()) {
        return Err(format!("no paired app has the id {app}"));
    }
    state.save(&host.saved())?;
    println!("Revoked. The app must pair again before it can use this host.");
    Ok(())
}

/// The lines typed into the host, from a thread of its own. `None` once input has ended.
fn typed_lines() -> Receiver<Option<String>> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            if tx.blocking_send(Some(line)).is_err() {
                return;
            }
        }
        let _ = tx.blocking_send(None);
    });
    rx
}

fn ask(question: &str) {
    print!("{question} ");
    std::io::stdout().flush().ok();
}

/// Asks the person at the terminal about one pairing request (01 §1.4). `None` is a refusal.
///
/// The last question is the check phrase itself: nothing but typing it approves, so an
/// approval is always for the request whose phrase is on the screen.
async fn decide(view: &PendingView, lines: &mut Receiver<Option<String>>) -> Option<Approval> {
    let mut limits = Limits::default();
    print!("{}", screen::approval(view, &limits));
    let mut capabilities = BTreeMap::new();
    for capability in &view.capabilities {
        let Some(id) = capability.declared["id"].as_str() else {
            continue;
        };
        loop {
            ask(&format!("Approve {:?}? [Y/n]", clean(id)));
            match lines.recv().await??.trim() {
                "" | "y" | "Y" | "yes" => {
                    let models = capability.models.iter().map(|m| m.id.clone()).collect();
                    capabilities.insert(id.to_owned(), models);
                    break;
                }
                "n" | "N" | "no" => break,
                _ => println!("Answer y or n."),
            }
        }
    }
    if capabilities.is_empty() {
        println!("Nothing approved.");
        return None;
    }
    for (question, value) in [
        ("Requests a minute", &mut limits.requests_per_minute),
        ("Requests at once", &mut limits.max_concurrent_requests),
    ] {
        loop {
            ask(&format!("{question} [{value}]:"));
            let line = lines.recv().await??;
            match line.trim() {
                "" => break,
                text => match text.parse::<u64>() {
                    Ok(number) if (1..=100_000).contains(&number) => {
                        *value = number;
                        break;
                    }
                    _ => println!("A number from 1 to 100000, or Enter to keep {value}."),
                },
            }
        }
    }
    ask("Type the check phrase to approve. Anything else refuses:");
    let typed = lines.recv().await??;
    screen::same_phrase(&typed, &view.phrase).then_some(Approval {
        capabilities,
        limits,
        expires_at: None,
    })
}

async fn run(
    listen: &[SocketAddr],
    state: &Path,
    name: &str,
    pair_at_once: bool,
) -> Result<(), String> {
    let state = Arc::new(StateFolder::open(state)?);
    let key = state.key()?;
    // Every expiry is judged by this clock.
    if std::time::SystemTime::now() < std::time::UNIX_EPOCH {
        return Err("this computer's clock is set before 1970; set it and try again".into());
    }
    let host = Arc::new(host_for(&state, oml_transport::id_of_key(&key), name)?);
    let endpoint = oml_transport::bind(Role::Host, &key, listen)
        .await
        .map_err(|e| e.to_string())?;
    let addrs = endpoint.bound_sockets();
    let save = {
        let state = state.clone();
        move |saved| {
            if let Err(problem) = state.save(&saved) {
                eprintln!("oml-ref-host: THE GRANTS COULD NOT BE SAVED: {problem}");
            }
        }
    };
    let server = Server::start(host.clone(), endpoint, ServeLimits::default(), save.clone());

    println!("Host id: {}", oml_transport::id_of_key(&key));
    for addr in &addrs {
        println!("Listening on {addr}");
    }
    println!("No relay, no address published, no port opened on the router (spec 02 §2.5).");
    if host.grants(now()).is_empty() {
        println!("No app is paired. Type: pair");
    }
    let show_offer = || match host.new_offer(now(), OFFER_SECS, addrs.clone()) {
        Some(offer) => match screen::offer(&offer) {
            Ok(text) => print!("{text}"),
            Err(problem) => eprintln!("oml-ref-host: {problem}"),
        },
        None => println!("Too many offers are open. Wait for one to expire."),
    };
    if pair_at_once {
        show_offer();
    }

    let mut lines = typed_lines();
    let mut input_open = true;
    loop {
        if let Some(view) = host.pending(now()).into_iter().next() {
            if !input_open {
                // Nobody can answer: the request is refused, not left to look approved.
                let _ = host.refuse(&view.pending_id, now());
                println!("A pairing request was refused: there is no terminal to ask.");
                continue;
            }
            let decision = decide(&view, &mut lines).await;
            let outcome = match decision {
                Some(approval) => host
                    .approve(&view.pending_id, approval, now())
                    .map(|_| "Approved. The app is paired."),
                None => host
                    .refuse(&view.pending_id, now())
                    .map(|()| "Refused. Nothing was granted."),
            };
            match outcome {
                Ok(done) => println!("{done}"),
                // The text can name what the app declared: clean it like the rest.
                Err(problem) => println!("Not done: {}.", clean(&problem.to_string())),
            }
            save(host.saved());
            continue;
        }
        let line = tokio::select! {
            line = lines.recv(), if input_open => line.flatten(),
            () = tokio::time::sleep(LOOK_EVERY) => continue,
        };
        let Some(line) = line else {
            input_open = false;
            println!("Input has ended: the host goes on serving, and can't pair or revoke.");
            continue;
        };
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] => {}
            ["pair"] => show_offer(),
            ["list"] => print!("{}", screen::grants(&host.grants(now()))),
            ["revoke", app] => match app.parse::<EndpointId>() {
                Ok(app) if host.revoke(&app, now()) => {
                    server.close_app(&app);
                    save(host.saved());
                    println!("Revoked. The app's connections are closed.");
                }
                Ok(_) => println!("No paired app has that id."),
                Err(_) => println!("An app id is 64 hex digits; `list` shows them."),
            },
            ["quit"] => break,
            _ => println!("Commands: pair, list, revoke <app id>, quit"),
        }
    }
    host.cancel_offers();
    server.shutdown().await;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse_args(&args) {
        Ok(command) => command,
        Err(problem) => {
            eprintln!("oml-ref-host: {problem}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("oml-ref-host: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = match &command {
        Command::Run {
            listen,
            state,
            name,
            pair_at_once,
        } => runtime.block_on(run(listen, state, name, *pair_at_once)),
        Command::List { state } => list(state),
        Command::Revoke { app, state } => revoke(app, state),
        #[cfg(feature = "test-binding")]
        Command::TestMode(options) => runtime.block_on(test_mode::run(options)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("oml-ref-host: {}", clean(&problem));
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
    fn a_host_listens_only_where_it_is_told() {
        assert_eq!(
            parse_args(&args(&[
                "pair",
                "--listen",
                "127.0.0.1:4433",
                "--name",
                "Desk"
            ])),
            Ok(Command::Run {
                listen: vec!["127.0.0.1:4433".parse().unwrap()],
                state: ".oml-host".into(),
                name: "Desk".into(),
                pair_at_once: true,
            })
        );
        assert!(
            parse_args(&args(&["run"]))
                .unwrap_err()
                .contains("--listen")
        );
        for bad in [
            &["run", "--listen", "localhost:1"][..],
            &["run", "--listen"],
            &["list", "--listen", "127.0.0.1:1"],
            &["revoke", "abc"],
            &["revoke"],
            &["serve"],
            &["run", "--listen", "127.0.0.1:1", "--relay", "x"],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
        let id = "ab".repeat(32);
        assert_eq!(
            parse_args(&args(&["revoke", &id, "--state", "s"])),
            Ok(Command::Revoke {
                app: id.parse().unwrap(),
                state: "s".into()
            })
        );
    }

    #[cfg(not(feature = "test-binding"))]
    #[test]
    fn test_mode_does_not_exist_in_an_ordinary_build() {
        let asked = parse_args(&args(&[
            "test-mode",
            "--grants",
            "g.json",
            "--port",
            "8765",
        ]));
        assert!(asked.is_err());
        assert!(!USAGE.contains("test-mode"));
    }
}
