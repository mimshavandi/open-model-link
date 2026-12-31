//! `oml-ref-host`: a reference Open Model Link host for the terminal.
//!
//! It pairs with apps, keeps their grants, serves the Core endpoints (spec 07 §7.1) and
//! revokes. With `--upstream` it also serves chat (04 §4.5), through a model server on this
//! computer that the person who runs the host starts: the host runs no model itself.

mod screen;
mod state;
#[cfg(feature = "test-binding")]
mod test_mode;
mod upstream;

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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oml_host::time::unix_now as now;
use oml_host::{Approval, Backend, Host, HostConfig, Limits, PendingView, ServeLimits, Server};
use oml_proto::EndpointId;
use oml_proto::display::clean;
use oml_transport::Role;
use tokio::sync::mpsc::Receiver;

use state::StateFolder;
use upstream::Upstream;

const USAGE: &str = "\
Usage:
  oml-ref-host run  --listen <ip:port> [--listen <ip:port>] [--state <folder>] [--name <name>]
                    [--upstream http://127.0.0.1:<port> [--show-model-server-errors]]
      Serve the paired apps. --listen names each local address to listen on; the host
      listens nowhere else. --upstream names a model server on this computer with an
      OpenAI-compatible /v1/chat/completions; with it the host serves chat, one request
      at a time. When the model server answers with an error, the host prints its
      status only. --show-model-server-errors also prints what the server said, which
      may show text of an app's request: use it to find a fault, not all the time.
      While it runs, type a command and press Enter:
        pair              show a new pairing offer
        list              list the paired apps
        revoke <app id>   end an app's grant and close its connections
        save              write the grants file again, after a save that failed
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
        upstream: Option<Upstream>,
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
    let mut upstream = None;
    let mut show_errors = false;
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
            "--upstream" => {
                upstream = Some(Upstream::parse(value("a model server address")?)?);
            }
            "--show-model-server-errors" => show_errors = true,
            other if other.starts_with("--") => return Err(format!("unknown option {other}")),
            other => positional.push(other),
        }
    }
    if show_errors && upstream.is_none() {
        return Err("--show-model-server-errors goes with --upstream".into());
    }
    let upstream = upstream.map(|upstream: Upstream| upstream.showing_errors(show_errors));
    match positional.as_slice() {
        [command @ ("run" | "pair")] if !listen.is_empty() => Ok(Command::Run {
            listen,
            state,
            name,
            pair_at_once: *command == "pair",
            upstream,
        }),
        ["run" | "pair"] => Err("say where to listen: --listen <ip:port>".into()),
        ["list" | "revoke", ..] if upstream.is_some() => {
            Err("--upstream is for run and pair".into())
        }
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

fn host_for(
    state: &StateFolder,
    host_id: EndpointId,
    name: &str,
    serves_chat: bool,
) -> Result<Host, String> {
    let config = HostConfig {
        host_id,
        name: name.to_owned(),
        implementation_name: "oml-ref-host".to_owned(),
        implementation_version: env!("CARGO_PKG_VERSION").to_owned(),
        models: state.models()?,
        max_request_bytes: 1024 * 1024,
        serves_chat,
        chat_slots: 1,
    };
    Host::new(config, state.saved()?)
}

/// `list` and `revoke` as commands of their own answer no app, so they need no key and
/// make none.
const NO_ENDPOINT: EndpointId = EndpointId::from_bytes([0; 32]);

fn list(state: &Path) -> Result<(), String> {
    let state = StateFolder::open(state)?;
    let host = host_for(&state, NO_ENDPOINT, "", false)?;
    print!("{}", screen::grants(&host.grants(now())));
    Ok(())
}

fn revoke(app: &EndpointId, state: &Path) -> Result<(), String> {
    let state = StateFolder::open(state)?;
    let host = host_for(&state, NO_ENDPOINT, "", false)?;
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
/// approval is always for the request whose phrase is on the screen. The host's own lines
/// (the label, the app id, the phrase) are printed again right above that question, where
/// nothing the app declared can push them out of sight.
async fn decide(view: &PendingView, lines: &mut Receiver<Option<String>>) -> Option<Approval> {
    let mut limits = Limits::default();
    print!("{}", screen::approval(view, &limits));
    let mut capabilities = BTreeMap::new();
    for capability in screen::shown(view) {
        let Some(id) = capability.declared["id"].as_str() else {
            continue;
        };
        loop {
            ask(&format!("Approve {:?}? [Y/n]", screen::short_id(id)));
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
    print!(
        "{}",
        screen::before_the_phrase(view, capabilities.len(), &limits)
    );
    ask("Type the check phrase to approve. Anything else refuses:");
    let typed = lines.recv().await??;
    screen::same_phrase(&typed, &view.phrase).then_some(Approval {
        capabilities,
        limits,
        expires_at: None,
    })
}

/// [`decide`], for at most `within`. A request nobody answers in time is refused, so it
/// can't hold the terminal for ever.
async fn decide_within(
    view: &PendingView,
    lines: &mut Receiver<Option<String>>,
    within: Duration,
) -> Option<Approval> {
    match tokio::time::timeout(within, decide(view, lines)).await {
        Ok(decision) => decision,
        Err(_) => {
            println!("\nNo answer in time.");
            None
        }
    }
}

/// The one writer of the grants file. Every save takes the host's state and writes it under
/// one lock, so an older state never lands after a newer one.
struct Store {
    state: StateFolder,
    host: Arc<Host>,
    turn: Mutex<()>,
    /// The last save failed: the file is older than the host's state.
    behind: AtomicBool,
}

impl Store {
    fn save(&self) -> Result<(), String> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = self.state.save(&self.host.saved());
        self.behind.store(saved.is_err(), Ordering::Relaxed);
        saved
    }

    /// [`Store::save`] from async code: the write and its sync to disk run on a thread
    /// where blocking is allowed.
    async fn save_from_async(self: &Arc<Self>) -> Result<(), String> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.save())
            .await
            .map_err(|e| e.to_string())?
    }
}

/// What to tell the person when a change is in the host's memory and not in the file.
fn not_saved(what_happened: &str, after_restart: &str, problem: &str) -> String {
    format!(
        "{what_happened} BUT IT IS NOT SAVED: {}\n\
         If the host stops now, {after_restart}. Fix the problem, then type: save",
        clean(problem)
    )
}

async fn run(
    listen: &[SocketAddr],
    state: &Path,
    name: &str,
    pair_at_once: bool,
    upstream: Option<Upstream>,
) -> Result<(), String> {
    let state = StateFolder::open(state)?;
    let key = state.key()?;
    // Every expiry is judged by this clock.
    if std::time::SystemTime::now() < std::time::UNIX_EPOCH {
        return Err("this computer's clock is set before 1970; set it and try again".into());
    }
    let host = Arc::new(host_for(
        &state,
        oml_transport::id_of_key(&key),
        name,
        upstream.is_some(),
    )?);
    let endpoint = oml_transport::bind(Role::Host, &key, listen)
        .await
        .map_err(|e| e.to_string())?;
    let addrs = endpoint.bound_sockets();
    let store = Arc::new(Store {
        state,
        host: host.clone(),
        turn: Mutex::default(),
        behind: AtomicBool::new(false),
    });
    // The server's own changes: an app ended its grant, or a grant ran out. Nobody typed
    // anything, so a failure is said on the error stream at once, and again at the prompt.
    let on_change = {
        let store = store.clone();
        move || {
            if let Err(problem) = store.save() {
                eprintln!(
                    "oml-ref-host: A CHANGE OF THE GRANTS IS NOT SAVED: {}",
                    clean(&problem)
                );
            }
        }
    };
    let server = Server::start(
        host.clone(),
        endpoint,
        ServeLimits::default(),
        upstream.map(|upstream| Arc::new(upstream) as Arc<dyn Backend>),
        on_change,
    );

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
            // The request itself runs out then; no answer is of use after it.
            let within = Duration::from_secs(view.expires_at.saturating_sub(now()));
            let Some(approval) = decide_within(&view, &mut lines, within).await else {
                match host.refuse(&view.pending_id, now()) {
                    Ok(()) => println!("Refused. Nothing was granted."),
                    Err(problem) => println!("Nothing was granted: {problem}."),
                }
                continue;
            };
            match host.approve(&view.pending_id, approval, now()) {
                // The text can name what the app declared: clean it like the rest.
                Err(problem) => println!("Not approved: {}.", clean(&problem.to_string())),
                Ok(_) => match store.save_from_async().await {
                    Ok(()) => println!("Approved. The app is paired."),
                    Err(problem) => println!(
                        "{}",
                        not_saved(
                            "Approved: the app is paired while this host runs.",
                            "the app is not paired after a restart",
                            &problem
                        )
                    ),
                },
            }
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
                    match store.save_from_async().await {
                        Ok(()) => println!("Revoked. The app's connections are closed."),
                        Err(problem) => println!(
                            "{}",
                            not_saved(
                                "Revoked while this host runs: the app's connections are closed.",
                                "THE APP IS PAIRED AGAIN after a restart",
                                &problem
                            )
                        ),
                    }
                }
                Ok(_) => println!("No paired app has that id."),
                Err(_) => println!("An app id is 64 hex digits; `list` shows them."),
            },
            ["save"] => match store.save_from_async().await {
                Ok(()) => println!("Saved."),
                Err(problem) => println!("Not saved: {}", clean(&problem)),
            },
            ["quit"] => break,
            _ => println!("Commands: pair, list, revoke <app id>, save, quit"),
        }
        if store.behind.load(Ordering::Relaxed) {
            println!("The grants file is behind what this host holds. Type: save");
        }
    }
    host.cancel_offers();
    server.shutdown().await;
    // A last try, and the truth in the exit status.
    if store.behind.load(Ordering::Relaxed) {
        store.save_from_async().await.map_err(|problem| {
            format!("stopped with changes of the grants not saved: {problem}")
        })?;
    }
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
            upstream,
        } => runtime.block_on(run(listen, state, name, *pair_at_once, *upstream)),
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
                upstream: None,
            })
        );
        let upstream = Upstream::parse("http://127.0.0.1:8080").unwrap();
        for (flag, shown) in [
            (&[][..], false),
            (&["--show-model-server-errors"][..], true),
        ] {
            let line = [
                &[
                    "run",
                    "--listen",
                    "127.0.0.1:1",
                    "--upstream",
                    "http://127.0.0.1:8080",
                ][..],
                flag,
            ]
            .concat();
            let Ok(Command::Run { upstream: got, .. }) = parse_args(&args(&line)) else {
                panic!("{line:?}");
            };
            assert_eq!(got, Some(upstream.showing_errors(shown)));
        }
        let with_model = &["run", "--listen", "127.0.0.1:1", "--upstream"];
        assert!(matches!(
            parse_args(&args(
                &[with_model, &["http://127.0.0.1:8080"][..]].concat()
            )),
            Ok(Command::Run {
                upstream: Some(_),
                ..
            })
        ));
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
            &[
                "run",
                "--listen",
                "127.0.0.1:1",
                "--upstream",
                "http://192.168.1.9:8080",
            ],
            &["list", "--upstream", "http://127.0.0.1:8080"],
            &[
                "run",
                "--listen",
                "127.0.0.1:1",
                "--show-model-server-errors",
            ],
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

    fn view() -> PendingView {
        let host = EndpointId::from_bytes([1; 32]);
        let app = EndpointId::from_bytes([2; 32]);
        PendingView {
            pending_id: "p".into(),
            app_id: app,
            phrase: oml_proto::pairing::CheckPhrase::new(&host, &app, &[7; 16]),
            manifest: serde_json::json!({"app": {"name": "A"}, "purpose": "P"}),
            capabilities: vec![oml_host::PendingCapability {
                declared: serde_json::json!({"id": "writer", "type": "chat", "purpose": "W"}),
                models: vec![],
                not_understood: vec![],
            }],
            expires_at: 1_800_000_000,
        }
    }

    #[tokio::test]
    async fn only_the_typed_phrase_approves_and_silence_or_the_end_of_input_refuses() {
        let view = view();
        let answer = |typed: Vec<Option<String>>, keep_open: bool| {
            let view = view.clone();
            async move {
                let (tx, mut rx) = tokio::sync::mpsc::channel(8);
                for line in typed {
                    tx.send(line).await.unwrap();
                }
                let _open = keep_open.then_some(tx);
                decide_within(&view, &mut rx, Duration::from_millis(200)).await
            }
        };
        let line = |text: &str| Some(text.to_owned());
        let phrase = view.phrase.to_string();

        // Capability, two limits, the phrase.
        let approved = answer(vec![line("y"), line("30"), line(""), line(&phrase)], true)
            .await
            .unwrap();
        assert_eq!(approved.capabilities.keys().collect::<Vec<_>>(), ["writer"]);
        assert_eq!(approved.limits.requests_per_minute, 30);
        // Anything else at the last question refuses.
        assert!(
            answer(vec![line(""), line(""), line(""), line("yes")], true)
                .await
                .is_none()
        );
        // Nobody answers: refused when the time is up, at whichever question.
        assert!(answer(vec![], true).await.is_none());
        assert!(
            answer(vec![line("y"), line(""), line("")], true)
                .await
                .is_none()
        );
        // Input ends, with the marker or without it: refused.
        assert!(answer(vec![line("y"), None], true).await.is_none());
        assert!(answer(vec![line("y"), line("")], false).await.is_none());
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
