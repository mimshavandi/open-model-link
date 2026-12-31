//! `oml`: an example Open Model Link client for the terminal.
//!
//! It keeps one app key and the host it paired with in a state folder. The key file is as
//! private as the folder's file permissions make it: this is an example, not a key store.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oml_client::{
    ChatEvent, Client, ClientError, HostConnection, PairingState, needs_pairing_again,
};
use oml_proto::EndpointId;
use oml_proto::display::clean;
use oml_proto::error::{ApiError, ErrorType};
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::Offer;
use serde_json::{Value, json};
use zeroize::{Zeroize, Zeroizing};

const USAGE: &str = "\
Usage:
  oml pair --manifest <file> [--offer-file <file>] [--state <folder>] [--assume-yes]
      Pair with the host an offer names. The offer is the oml:pair?... text the host shows.
      It holds a one-time secret, so it is read from the file, or from standard input when
      no file is given, and never from the command line. You are asked to confirm the host,
      so standard input must be a terminal. --assume-yes is for scripted tests only: nobody
      is asked, and the offer may come through a pipe.
  oml models [--state <folder>]
      List what the grant allows: each capability, its state, and its models.
  oml chat [--model <id>] [--max-wait <seconds>] [--state <folder>]
      Chat with a model of the paired host. Type a message and press Enter; an empty line
      or the end of input stops. --model is a capability id of the manifest or a model id
      the grant allows; without it, the grant's first chat capability. With --max-wait the
      host answers at once when its queue would make the request wait longer than that.
  oml get <path> [--state <folder>]
      Send GET <path> to the paired host and print the answer, for example /oml/v0/grant.
  oml forget [--state <folder>]
      Drop the paired host and its grant from this computer. The app's key is kept.

The state folder (default: .oml) holds this app's key and the paired host.";

/// Shown before the user confirms the host (spec 01 §1.2). This program can't scan a code, so
/// every offer it gets came as text.
const PASTED_WARNING: &str = "\
Warning: this offer came as text, not from a code you scanned yourself. Text can be swapped
on its way to you. Go on only if you copied it from the screen of the computer you want to
pair with, and the name and id below are that computer's.";

/// How often `oml pair` asks the host for its decision.
const POLL_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq)]
enum Command {
    Pair {
        manifest: PathBuf,
        offer_file: Option<PathBuf>,
        state: PathBuf,
        assume_yes: bool,
    },
    Get {
        path: String,
        state: PathBuf,
    },
    Models {
        state: PathBuf,
    },
    Chat {
        model: Option<String>,
        max_wait: Option<Duration>,
        state: PathBuf,
    },
    Forget {
        state: PathBuf,
    },
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut positional = Vec::new();
    let mut manifest = None;
    let mut offer_file = None;
    let mut state = PathBuf::from(".oml");
    let mut assume_yes = false;
    let mut model = None;
    let mut max_wait = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = |what: &str| {
            rest.next()
                .map(PathBuf::from)
                .ok_or(format!("{arg} needs {what}"))
        };
        match arg.as_str() {
            "--manifest" => manifest = Some(value("a file")?),
            "--offer-file" => offer_file = Some(value("a file")?),
            "--state" => state = value("a folder")?,
            "--assume-yes" => assume_yes = true,
            "--model" => model = Some(rest.next().ok_or("--model needs an id")?.clone()),
            "--max-wait" => {
                let text = rest.next().ok_or("--max-wait needs a number of seconds")?;
                let seconds: u64 = text
                    .parse()
                    .map_err(|_| format!("{text} is not a number of seconds"))?;
                max_wait = Some(Duration::from_secs(seconds));
            }
            other if other.starts_with("--") => return Err(format!("unknown option {other}")),
            other => positional.push(other),
        }
    }
    let pairing_options = manifest.is_some() || offer_file.is_some() || assume_yes;
    let chat_options = model.is_some() || max_wait.is_some();
    match positional.as_slice() {
        ["chat"] if !pairing_options => Ok(Command::Chat {
            model,
            max_wait,
            state,
        }),
        _ if chat_options => Err("--model and --max-wait are for chat".into()),
        ["models"] if !pairing_options => Ok(Command::Models { state }),
        ["forget"] if !pairing_options => Ok(Command::Forget { state }),
        ["pair"] => Ok(Command::Pair {
            manifest: manifest.ok_or("pair needs --manifest <file>")?,
            offer_file,
            state,
            assume_yes,
        }),
        ["pair", _] => Err(
            "the offer is not given on the command line, where other programs \
                            can read it: use --offer-file, or paste it when asked"
                .into(),
        ),
        ["get", path] if !pairing_options => Ok(Command::Get {
            path: (*path).to_owned(),
            state,
        }),
        _ => Err("expected: pair, models, chat, get <path>, or forget".into()),
    }
}

/// The current Unix time. A clock that can't be read is an error: an offer's expiry can't be
/// judged without it.
fn now() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| "this computer's clock is set before 1970; set it and try again".to_owned())
}

fn at(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

/// Opens a new file that only its owner can read (on Unix). It never follows or replaces an
/// existing file.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Makes the state folder if it is missing, for its owner only (on Unix). An existing folder
/// that others can open is refused, not changed: it is the user's folder.
fn create_state_folder(state: &Path) -> Result<(), String> {
    if state.is_dir() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(state)
                .map_err(|e| at(state, e))?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                let problem = "other users can open this folder; make it private (chmod 700) \
                               or choose another with --state";
                return Err(at(state, problem));
            }
        }
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(state).map_err(|e| at(state, e))
}

/// Reads 64 hex digits as a key. The key never passes through a type that would leave a
/// copy behind.
fn key_from_hex(text: &str) -> Option<Zeroizing<[u8; 32]>> {
    let digits = text.as_bytes();
    if digits.len() != 64 {
        return None;
    }
    let mut key = Zeroizing::new([0u8; 32]);
    for (byte, [high, low]) in key.iter_mut().zip(digits.as_chunks::<2>().0) {
        let high = char::from(*high).to_digit(16)?;
        let low = char::from(*low).to_digit(16)?;
        *byte = u8::try_from(high * 16 + low).ok()?;
    }
    Some(key)
}

fn key_to_hex(key: &[u8; 32]) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::with_capacity(64));
    for byte in key {
        for nibble in [byte >> 4, byte & 15] {
            text.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
        }
    }
    text
}

/// Reads the app key, or makes one on first use. The copies this program holds are cleared
/// from memory when dropped.
fn load_or_create_key(state: &Path) -> Result<Zeroizing<[u8; 32]>, String> {
    create_state_folder(state)?;
    let path = state.join("key");
    if path.exists() {
        let text = Zeroizing::new(std::fs::read_to_string(&path).map_err(|e| at(&path, e))?);
        return key_from_hex(text.trim()).ok_or_else(|| at(&path, "not a key file"));
    }
    let key = Zeroizing::new(oml_client::generate_key());
    let mut file = create_private(&path).map_err(|e| at(&path, e))?;
    writeln!(file, "{}", *key_to_hex(&key)).map_err(|e| at(&path, e))?;
    Ok(key)
}

/// Writes a file so that a reader sees the old content or the new, never a part: a private
/// temporary file beside it, then a rename.
fn write_atomically(path: &Path, content: &str) -> Result<(), String> {
    let temporary = path.with_extension("tmp");
    match std::fs::remove_file(&temporary) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(at(&temporary, e)),
        _ => {}
    }
    let mut file = create_private(&temporary).map_err(|e| at(&temporary, e))?;
    file.write_all(content.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| at(&temporary, e))?;
    std::fs::rename(&temporary, path).map_err(|e| at(path, e))
}

/// Removes from every string and member name what could steer a terminal or hide text. The
/// JSON came from the host.
fn cleaned(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(clean(text)),
        Value::Array(items) => Value::Array(items.iter().map(cleaned).collect()),
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(k, v)| (clean(k), cleaned(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Reads one line of at most `limit` bytes, one byte at a time: nothing after the line break
/// is taken from `from`, so the next read gets the next line, and no reader's buffer keeps a
/// copy. The line may hold the pairing secret; its buffer is cleared when dropped.
fn read_line(from: &mut impl Read, limit: usize) -> Result<Zeroizing<String>, String> {
    // Room for the whole line from the start: a buffer that grows would leave copies behind.
    let mut line = Zeroizing::new(Vec::with_capacity(limit + 1));
    let mut byte = [0u8; 1];
    while from.read(&mut byte).map_err(|e| e.to_string())? == 1 {
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        if line.len() > limit {
            return Err(format!("more than {limit} bytes on one line"));
        }
    }
    byte.zeroize();
    String::from_utf8(std::mem::take(&mut *line))
        .map(Zeroizing::new)
        .map_err(|e| {
            e.into_bytes().zeroize();
            "not text".to_owned()
        })
}

/// Standard input without the standard library's buffer in front of it, which this program
/// could not clear.
fn unbuffered_stdin() -> Result<std::fs::File, String> {
    #[cfg(unix)]
    let owned = {
        use std::os::fd::AsFd;
        std::io::stdin().as_fd().try_clone_to_owned()
    };
    #[cfg(windows)]
    let owned = {
        use std::os::windows::io::AsHandle;
        std::io::stdin().as_handle().try_clone_to_owned()
    };
    owned
        .map(std::fs::File::from)
        .map_err(|e| format!("standard input can't be read: {e}"))
}

/// Room for a line break after the offer.
const OFFER_READ_LIMIT: usize = oml_proto::offer::MAX_OFFER_BYTES + 2;

fn read_offer(offer_file: Option<&Path>, input: &mut impl Read) -> Result<Offer, String> {
    let text = match offer_file {
        Some(path) => {
            let mut file = std::fs::File::open(path).map_err(|e| at(path, e))?;
            read_line(&mut file, OFFER_READ_LIMIT).map_err(|e| at(path, e))?
        }
        None => {
            println!("Paste the offer text from the host, then press Enter:");
            read_line(input, OFFER_READ_LIMIT)?
        }
    };
    Offer::parse(text.trim()).map_err(|e| format!("the offer can't be used: {e}"))
}

/// The answer to "Pair with this host?": only a plain yes counts.
fn confirmed(input: &mut impl Read) -> Result<bool, String> {
    Ok(matches!(read_line(input, 16)?.trim(), "y" | "Y" | "yes"))
}

const NEEDS_A_TERMINAL: &str = "\
pairing asks you to confirm the host, and standard input is not a terminal, so nobody can
answer. Run it in a terminal (the offer can come from --offer-file). For a scripted test,
--assume-yes skips the question.";

async fn pair(
    manifest: &Path,
    offer_file: Option<&Path>,
    state: &Path,
    assume_yes: bool,
) -> Result<(), String> {
    // The confirmation is a person checking the host. Text from a pipe is not that.
    if !assume_yes && !std::io::stdin().is_terminal() {
        return Err(NEEDS_A_TERMINAL.into());
    }
    let text = std::fs::read(manifest).map_err(|e| at(manifest, e))?;
    let manifest = manifest::parse(&text, V01_TYPES)
        .map_err(|e| format!("the manifest is not valid: {e:?}"))?;
    // One reader for the offer and the answer.
    let mut input = unbuffered_stdin()?;
    let offer = read_offer(offer_file, &mut input)?;

    // §1.2: warn about an offer that came as text, and have the user confirm the host by
    // name before anything is sent.
    let name = offer.name.as_deref().map(clean).unwrap_or_default();
    let name = if name.is_empty() { "(no name)" } else { &name };
    println!("\n{PASTED_WARNING}\n");
    println!("Host name (not verified): {name}");
    println!("Host id:                  {}", offer.host_id);
    if assume_yes {
        println!("Not asked whether to pair with this host (--assume-yes).");
    } else {
        print!("Pair with this host? [y/N] ");
        std::io::stdout().flush().ok();
        if !confirmed(&mut input)? {
            return Err("not paired".into());
        }
    }

    let key = load_or_create_key(state)?;
    let client = Client::new(&key).await.map_err(|e| e.to_string())?;
    let connection = client
        .connect_to_offer(&offer, now()?)
        .await
        .map_err(|e| e.to_string())?;
    let pending = connection
        .pair(&offer, &manifest, now()?)
        .await
        .map_err(|e| e.to_string())?;
    println!("\nCheck phrase: {}", pending.phrase);
    println!("Approve on the host only if it shows the same phrase. Waiting…");
    // The wait ends by itself five minutes after the offer's expiry (§1.3 step 7).
    let outcome = connection.wait_for_pairing(&pending, POLL_EVERY).await;
    client.close().await;
    let grant = match outcome.map_err(|e| e.to_string())? {
        PairingState::Approved(grant) => grant,
        PairingState::Refused => return Err("the host refused the pairing".into()),
        PairingState::Expired | PairingState::Pending => {
            return Err("the pairing request expired before the host decided".into());
        }
    };

    let host =
        json!({ "host_id": offer.host_id.to_string(), "addrs": offer.addrs, "grant": grant });
    let path = state.join("host.json");
    write_atomically(&path, &format!("{host:#}\n"))?;
    println!("Paired. Saved to {}.", path.display());
    Ok(())
}

/// The paired host, as `oml pair` saved it.
struct Paired {
    host_id: EndpointId,
    addrs: Vec<std::net::SocketAddr>,
    grant: Value,
}

fn paired(state: &Path) -> Result<Paired, String> {
    let host_file = state.join("host.json");
    let text = std::fs::read_to_string(&host_file)
        .map_err(|_| "not paired yet: run `oml pair` first".to_owned())?;
    let host: Value = serde_json::from_str(&text).map_err(|e| at(&host_file, e))?;
    let broken = || at(&host_file, "not a saved host");
    Ok(Paired {
        host_id: host["host_id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(broken)?,
        addrs: serde_json::from_value(host["addrs"].clone()).map_err(|_| broken())?,
        grant: host["grant"].clone(),
    })
}

async fn connect(client: &Client, host: &Paired) -> Result<HostConnection, String> {
    client
        .connect(&host.host_id, &host.addrs)
        .await
        .map_err(|e| e.to_string())
}

const PAIR_AGAIN: &str = "This app is no longer paired with the host. Run `oml pair` again.";

fn seconds(ms: u64) -> String {
    format!("{} s", ms.div_ceil(1000))
}

/// What to tell the person about an error of the host (spec 07 §7.1, the app's side), and
/// whether the chat can go on after it.
fn explain(error: &ApiError) -> (String, bool) {
    let detail = |name: &str| error.oml.get(name).filter(|value| !value.is_null());
    let capability = detail("capability")
        .and_then(|c| c["id"].as_str())
        .map(|id| format!(" \"{}\"", clean(id)))
        .unwrap_or_default();
    match error.kind {
        ErrorType::CapabilityMissing => {
            let mut text = format!(
                "The host has no model for the capability{capability} yet. Choose one on the \
                 host, then send the message again."
            );
            if let Some(link) = detail("host_link").and_then(Value::as_str) {
                text.push_str(&format!(" The host's page for it: {}", clean(link)));
            }
            (text, true)
        }
        ErrorType::OutsideGrant => (
            format!(
                "The grant doesn't cover that{}. The app can only use what its manifest asked \
                 for and the host's user approved; to use more, pair again with a manifest \
                 that asks for it.",
                if capability.is_empty() {
                    String::new()
                } else {
                    format!(" (capability{capability})")
                }
            ),
            true,
        ),
        ErrorType::ConsentRequired => (
            "The host needs its user's consent for this first. Answer on the host, then send \
             the message again."
                .into(),
            true,
        ),
        ErrorType::GrantRevoked => (PAIR_AGAIN.into(), false),
        ErrorType::RateLimited => {
            let limit = detail("limit")
                .and_then(Value::as_str)
                .map(|limit| format!(" ({})", clean(limit)))
                .unwrap_or_default();
            let again = detail("retry_after_ms")
                .and_then(Value::as_u64)
                .map_or("a little later".to_owned(), |ms| {
                    format!("in {}", seconds(ms))
                });
            (
                format!("This app has reached a limit of its grant{limit}. Try again {again}."),
                true,
            )
        }
        ErrorType::QueueBusy => {
            let position = detail("position")
                .and_then(Value::as_u64)
                .map(|position| format!(" {position} ahead of this request."))
                .unwrap_or_default();
            let wait = detail("estimated_wait_ms").and_then(Value::as_u64).map_or(
                "The host can't say how long the wait is.".to_owned(),
                |ms| format!("The wait is about {}.", seconds(ms)),
            );
            (
                format!(
                    "The host is busy with other work.{position} {wait} Try again later, or \
                     allow a longer wait with --max-wait."
                ),
                true,
            )
        }
        _ => (
            format!("{}: {}", error.kind.status(), clean(&error.message)),
            true,
        ),
    }
}

/// Text from a model, safe to print: line breaks stay, anything else that could steer the
/// terminal goes.
fn printable(piece: &str) -> String {
    piece.split('\n').map(clean).collect::<Vec<_>>().join("\n")
}

/// The capability `oml chat` uses when none is named: the grant's first one for chat.
fn first_chat_capability(grant: &Value) -> Option<String> {
    grant["capabilities"]
        .as_array()?
        .iter()
        .find(|c| c["type"] == "chat" || c["type"] == "vision")?["id"]
        .as_str()
        .map(str::to_owned)
}

/// Sends the conversation and prints the answer as it arrives. Returns the answer's text.
async fn one_answer(
    connection: &HostConnection,
    model: &str,
    messages: &[Value],
    max_wait: Option<Duration>,
) -> Result<String, ClientError> {
    let request = json!({ "model": model, "messages": messages });
    let mut stream = connection.chat_stream(&request, max_wait).await?;
    let (mut answer, mut waiting) = (String::new(), None);
    while let Some(event) = stream.next().await? {
        match event {
            ChatEvent::Queue(fields) => {
                let place = (
                    fields["position"].as_u64(),
                    fields["estimated_wait_ms"].as_u64(),
                );
                if waiting != Some(place) {
                    waiting = Some(place);
                    let position = place.0.map_or(String::new(), |p| format!(", {p} ahead"));
                    let wait = place
                        .1
                        .map_or(String::new(), |ms| format!(", about {}", seconds(ms)));
                    eprintln!("(waiting for the host{position}{wait})");
                }
            }
            ChatEvent::Chunk(chunk) => {
                if let Some(piece) = chunk["choices"][0]["delta"]["content"].as_str() {
                    answer.push_str(piece);
                    print!("{}", printable(piece));
                    std::io::stdout().flush().ok();
                }
            }
        }
    }
    println!();
    Ok(answer)
}

async fn chat(model: Option<&str>, max_wait: Option<Duration>, state: &Path) -> Result<(), String> {
    let host = paired(state)?;
    let model = match model {
        Some(model) => model.to_owned(),
        None => first_chat_capability(&host.grant)
            .ok_or("the grant has no capability for chat: name one with --model")?,
    };
    let key = load_or_create_key(state)?;
    let client = Client::new(&key).await.map_err(|e| e.to_string())?;
    eprintln!(
        "Chatting through \"{}\". An empty line stops.",
        clean(&model)
    );
    let mut messages: Vec<Value> = Vec::new();
    let result = loop {
        eprint!("> ");
        // Read on another thread, so the connection's work goes on while the person types.
        let line = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).map(|_| line)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|read| read.map_err(|e| e.to_string()));
        let line = match line {
            Ok(line) => line,
            Err(problem) => break Err(problem),
        };
        let text = line.trim();
        if text.is_empty() {
            break Ok(());
        }
        messages.push(json!({ "role": "user", "content": text }));
        // A connection for each message: the host may have closed an idle one.
        let answered = match connect(&client, &host).await {
            Ok(connection) => one_answer(&connection, &model, &messages, max_wait)
                .await
                .map_err(|e| match &e {
                    ClientError::Api(error) => explain(error),
                    e if needs_pairing_again(e) => (PAIR_AGAIN.to_owned(), false),
                    e => (e.to_string(), true),
                }),
            Err(problem) => Err((problem, true)),
        };
        match answered {
            Ok(answer) => messages.push(json!({ "role": "assistant", "content": answer })),
            Err((problem, go_on)) => {
                // The message was not answered, so it is not part of the conversation.
                messages.pop();
                if !go_on {
                    break Err(problem);
                }
                eprintln!("{}", clean(&problem));
            }
        }
    };
    client.close().await;
    result
}

async fn models(state: &Path) -> Result<(), String> {
    let host = paired(state)?;
    let key = load_or_create_key(state)?;
    let client = Client::new(&key).await.map_err(|e| e.to_string())?;
    let connection = connect(&client, &host).await?;
    let reply = connection
        .call(http::Method::GET, "/oml/v0/capabilities", None)
        .await;
    client.close().await;
    let reply = reply.map_err(|e| match &e {
        e if needs_pairing_again(e) => PAIR_AGAIN.to_owned(),
        e => e.to_string(),
    })?;
    let text = |value: &Value| clean(value.as_str().unwrap_or("?"));
    for capability in reply.json["capabilities"].as_array().into_iter().flatten() {
        println!(
            "{} ({}): {}",
            text(&capability["id"]),
            text(&capability["type"]),
            text(&capability["status"])
        );
        for model in capability["models"].as_array().into_iter().flatten() {
            let name = model["name"]
                .as_str()
                .map(|name| format!(" \"{}\"", clean(name)));
            println!(
                "  {}{}, fit: {}",
                text(&model["id"]),
                name.unwrap_or_default(),
                text(&model["fit"]["rating"])
            );
        }
    }
    Ok(())
}

fn forget(state: &Path) -> Result<(), String> {
    let host_file = state.join("host.json");
    match std::fs::remove_file(&host_file) {
        Ok(()) => {
            println!("Forgotten. The host still lists this app until its user revokes it there.");
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("not paired: there is nothing to forget".into())
        }
        Err(e) => Err(at(&host_file, e)),
    }
}

async fn get(path: &str, state: &Path) -> Result<(), String> {
    let host = paired(state)?;
    let key = load_or_create_key(state)?;
    let client = Client::new(&key).await.map_err(|e| e.to_string())?;
    let connection = connect(&client, &host).await?;
    let reply = connection
        .call(http::Method::GET, path, None)
        .await
        .map_err(|e| {
            if needs_pairing_again(&e) {
                format!("{e}. This app may no longer be paired; pair again.")
            } else {
                e.to_string()
            }
        })?;
    client.close().await;
    println!("{:#}", cleaned(&reply.json));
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
                manifest,
                offer_file,
                state,
                assume_yes,
            } => pair(manifest, offer_file.as_deref(), state, *assume_yes).await,
            Command::Get { path, state } => get(path, state).await,
            Command::Models { state } => models(state).await,
            Command::Chat {
                model,
                max_wait,
                state,
            } => chat(model.as_deref(), *max_wait, state).await,
            Command::Forget { state } => forget(state),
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

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("oml-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_commands_parse() {
        assert_eq!(
            parse_args(&args(&["pair", "--manifest", "m.json"])),
            Ok(Command::Pair {
                manifest: "m.json".into(),
                offer_file: None,
                state: ".oml".into(),
                assume_yes: false,
            })
        );
        assert_eq!(
            parse_args(&args(&[
                "pair",
                "--offer-file",
                "o",
                "--manifest",
                "m",
                "--assume-yes"
            ])),
            Ok(Command::Pair {
                manifest: "m".into(),
                offer_file: Some("o".into()),
                state: ".oml".into(),
                assume_yes: true,
            })
        );
        assert_eq!(
            parse_args(&args(&["chat", "--model", "writer", "--max-wait", "5"])),
            Ok(Command::Chat {
                model: Some("writer".into()),
                max_wait: Some(Duration::from_secs(5)),
                state: ".oml".into(),
            })
        );
        assert_eq!(
            parse_args(&args(&["models", "--state", "s"])),
            Ok(Command::Models { state: "s".into() })
        );
        assert_eq!(
            parse_args(&args(&["forget"])),
            Ok(Command::Forget {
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
    fn the_hosts_errors_are_explained_in_plain_words() {
        let error = |kind, oml: Value| {
            let mut error = ApiError::new(kind, "From the host.");
            for (name, value) in oml.as_object().unwrap() {
                error = error.with_detail(name, value.clone());
            }
            explain(&error)
        };
        let (text, go_on) = error(
            ErrorType::CapabilityMissing,
            json!({ "capability": { "id": "writer", "type": "chat" } }),
        );
        assert!(
            text.contains("no model for the capability \"writer\"") && go_on,
            "{text}"
        );
        let (text, go_on) = error(ErrorType::OutsideGrant, json!({}));
        assert!(
            text.contains("grant doesn't cover that.") && go_on,
            "{text}"
        );
        let (text, go_on) = error(ErrorType::ConsentRequired, json!({}));
        assert!(text.contains("consent") && go_on, "{text}");
        let (text, go_on) = error(ErrorType::GrantRevoked, json!({}));
        assert!(text.contains("oml pair") && !go_on, "{text}");
        let (text, _) = error(
            ErrorType::RateLimited,
            json!({ "limit": "requests_per_minute", "retry_after_ms": 4200 }),
        );
        assert!(
            text.contains("(requests_per_minute). Try again in 5 s."),
            "{text}"
        );
        let (text, _) = error(
            ErrorType::QueueBusy,
            json!({ "position": 2, "estimated_wait_ms": null }),
        );
        assert!(
            text.contains("2 ahead") && text.contains("can't say how long"),
            "{text}"
        );
        let (text, _) = error(
            ErrorType::QueueBusy,
            json!({ "position": 1, "estimated_wait_ms": 60000 }),
        );
        assert!(text.contains("about 60 s"), "{text}");
        // Text from the host can't steer the terminal.
        let (text, _) = error(
            ErrorType::CapabilityMissing,
            json!({ "capability": { "id": "a\u{1b}[2Jb" }, "host_link": "x\u{7}y" }),
        );
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{7}'),
            "{text:?}"
        );
    }

    #[test]
    fn a_models_text_keeps_its_lines_and_loses_control_characters() {
        assert_eq!(printable("one\ntwo\u{1b}[31m\r\n"), "one\ntwo[31m\n");
    }

    #[test]
    fn chat_uses_the_grants_first_chat_capability() {
        let grant = json!({ "capabilities": [
            { "id": "search", "type": "embeddings", "models": ["e"] },
            { "id": "writer", "type": "chat", "models": ["m"] },
        ]});
        assert_eq!(first_chat_capability(&grant).as_deref(), Some("writer"));
        assert_eq!(first_chat_capability(&json!({ "capabilities": [] })), None);
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            &["pair"][..],
            &["get"],
            &["get", "/a", "/b"],
            &["get", "/a", "--manifest", "m.json"],
            &["get", "/a", "--offer-file", "o"],
            &["get", "/a", "--verbose"],
            &["chat", "hi"],
            &["get", "/a", "--state"],
            &["get", "/a", "--assume-yes"],
            &["get", "/a", "--model", "m"],
            &["models", "--max-wait", "5"],
            &["chat", "--max-wait", "soon"],
            &["chat", "--manifest", "m.json"],
            &["forget", "--assume-yes"],
            &[],
        ] {
            assert!(parse_args(&args(bad)).is_err(), "{bad:?}");
        }
        // The offer holds a secret: on the command line it is refused, with the reason.
        let on_the_command_line = parse_args(&args(&["pair", "oml:pair?x", "--manifest", "m"]));
        assert!(on_the_command_line.unwrap_err().contains("--offer-file"));
    }

    #[test]
    fn the_key_is_made_once_private_and_read_back() {
        let state = scratch("key").join("nested");
        let first = load_or_create_key(&state).unwrap();
        assert_eq!(load_or_create_key(&state).unwrap(), first);
        #[cfg(unix)]
        assert_eq!((mode(&state), mode(&state.join("key"))), (0o700, 0o600));
        assert_eq!(*key_from_hex(&key_to_hex(&first)).unwrap(), *first);
        for not_a_key in [
            "not a key",
            &"g".repeat(64),
            &"ab".repeat(31),
            &"ab".repeat(33),
        ] {
            std::fs::write(state.join("key"), not_a_key).unwrap();
            assert!(load_or_create_key(&state).is_err(), "{not_a_key}");
        }
        std::fs::remove_dir_all(state.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_file_is_replaced_whole_and_stays_private() {
        let state = scratch("atomic");
        create_state_folder(&state).unwrap();
        let path = state.join("host.json");
        write_atomically(&path, "one").unwrap();
        // A temporary file left by a run that was stopped doesn't get in the way.
        std::fs::write(state.join("host.tmp"), "left over").unwrap();
        write_atomically(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert!(!state.join("host.tmp").exists());
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600);
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn what_the_host_sent_is_cleaned_before_it_is_printed() {
        let sent = json!({"na\u{1b}me": "a\u{1b}[2Jb", "list": ["\u{202e}x", 1, null], "n": 2});
        assert_eq!(
            cleaned(&sent),
            json!({"name": "a[2Jb", "list": ["x", 1, null], "n": 2})
        );
    }

    #[test]
    fn an_offer_is_read_from_a_file() {
        let state = scratch("offer");
        create_state_folder(&state).unwrap();
        let file = state.join("offer.txt");
        let id = "ab".repeat(32);
        let text = format!("oml:pair?v=0.1&h={id}&s=AAECAwQFBgcICQoLDA0ODw&e=4102444800\n");
        std::fs::write(&file, &text).unwrap();
        assert_eq!(
            read_offer(Some(&file), &mut std::io::empty())
                .unwrap()
                .host_id
                .to_string(),
            id
        );
        std::fs::write(&file, "not an offer").unwrap();
        assert!(read_offer(Some(&file), &mut std::io::empty()).is_err());
        // A file far longer than any offer is refused after a bounded read.
        std::fs::write(&file, "x".repeat(1_000_000)).unwrap();
        assert!(
            read_offer(Some(&file), &mut std::io::empty())
                .unwrap_err()
                .contains("2050 bytes")
        );

        // An offer and the answer through one pipe: each read takes its own line and no more.
        let piped = format!("{text}y\nleft over");
        let mut input = piped.as_bytes();
        assert_eq!(
            read_offer(None, &mut input).unwrap().host_id.to_string(),
            id
        );
        assert!(confirmed(&mut input).unwrap());
        assert_eq!(input, b"left over");
        for (answer, yes) in [
            ("yes\n", true),
            ("Y", true),
            ("n\n", false),
            ("\n", false),
            ("", false),
            ("yes please\n", false),
        ] {
            assert_eq!(
                confirmed(&mut answer.as_bytes()).unwrap(),
                yes,
                "{answer:?}"
            );
        }
        assert!(confirmed(&mut &b"an answer far too long"[..]).is_err());
        assert!(read_line(&mut &[0xff, b'\n'][..], 16).is_err());
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_state_folder_others_can_open_is_refused_not_changed() {
        use std::os::unix::fs::PermissionsExt;
        let state = scratch("open");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            load_or_create_key(&state)
                .unwrap_err()
                .contains("chmod 700")
        );
        assert_eq!(mode(&state), 0o755);
        assert!(!state.join("key").exists());
        std::fs::remove_dir_all(&state).unwrap();
    }
}
