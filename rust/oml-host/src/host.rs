use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;

use oml_proto::EndpointId;
use oml_proto::error::{ApiError, ErrorType};
use oml_proto::manifest::{self, MAX_PAIR_BODY_BYTES, Manifest, V01_TYPES};
use oml_proto::offer::{Offer, PairingSecret};
use oml_proto::pairing::{CheckPhrase, ManifestDigest, format_nonce, verify_proof};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::chat::{self, ChatPlan, EmbeddingsPlan};
use crate::models::{CHAT_CONSTRAINTS, Match, Model, meets, not_understood};
use crate::time::rfc3339;

/// How long an ended grant's app id is kept, so that the app is told `grant_revoked` (01
/// §1.6: at least 24 hours, at most 30 days). This crate keeps it for the minimum.
pub const ENDED_KEEP_SECS: u64 = 24 * 60 * 60;
/// A pending request expires this long after its offer (01 §1.3 step 7).
const PENDING_AFTER_OFFER_SECS: u64 = 5 * 60;
/// How long the outcome of a pairing stays readable after the request expires.
const OUTCOME_KEEP_SECS: u64 = 60 * 60;
/// Wrong proofs allowed per minute, per app key and per network address (01 §1.3 step 3).
const WRONG_PROOFS_PER_MINUTE: usize = 5;
/// The longest an offer can be valid: 10 minutes (01 §1.2).
pub const MAX_OFFER_SECS: u64 = 10 * 60;
/// Offers that can be open at once.
const MAX_OFFERS: usize = 8;

/// The per-app limits (05 §5.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub requests_per_minute: u64,
    pub max_concurrent_requests: u64,
    pub max_queued_jobs: u64,
    pub max_job_segments: u64,
    pub max_job_hours: f64,
    pub long_jobs_window: Value,
    pub run_on_battery: bool,
}

impl Default for Limits {
    /// Modest limits for a host with no jobs.
    fn default() -> Self {
        Self {
            requests_per_minute: 60,
            max_concurrent_requests: 2,
            max_queued_jobs: 0,
            max_job_segments: 0,
            max_job_hours: 0.0,
            long_jobs_window: json!("any_time"),
            run_on_battery: false,
        }
    }
}

/// What the embedding program tells the host about itself.
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub host_id: EndpointId,
    /// The name shown to people, for example the computer's name.
    pub name: String,
    pub implementation_name: String,
    pub implementation_version: String,
    pub models: Vec<Model>,
    /// The largest request body the host reads.
    pub max_request_bytes: usize,
    /// Whether the host serves the Chat profile: chat and embeddings (04 §4.5, §4.6). The
    /// program that says yes gives
    /// the server a [`crate::Backend`].
    pub serves_chat: bool,
    /// How many requests the model server runs at once. The rest wait in the queue.
    pub chat_slots: usize,
}

/// What a request's headers ask of the queue (04 §4.4, 05 §5.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestOptions {
    /// `OML-Max-Wait`, in milliseconds.
    pub max_wait_ms: Option<u64>,
    /// The request has an `OML-Max-Wait` that is not a number of milliseconds.
    pub max_wait_unreadable: bool,
    /// `OML-Queue-Events: 1`.
    pub queue_events: bool,
}

impl RequestOptions {
    /// From the values of the `OML-Max-Wait` and `OML-Queue-Events` headers.
    pub fn from_headers(max_wait: Option<&str>, queue_events: Option<&str>) -> Self {
        let max_wait_ms = max_wait.and_then(|text| text.trim().parse().ok());
        Self {
            max_wait_ms,
            max_wait_unreadable: max_wait.is_some() && max_wait_ms.is_none(),
            queue_events: queue_events.is_some_and(|text| text.trim() == "1"),
        }
    }
}

/// What an accepted request asks of the model server.
#[derive(Debug, Clone, PartialEq)]
pub enum Planned {
    Chat(ChatPlan),
    Embeddings(EmbeddingsPlan),
}

/// A request for the model server that the host accepted: it is in the queue under `id`.
/// The program asks [`Host::turn`] until it may start, runs it, and calls [`Host::finish`]
/// whatever happens. [`crate::answer_ticket`] does all of that.
#[derive(Debug, Clone, PartialEq)]
pub struct Ticket {
    pub id: String,
    pub app: EndpointId,
    pub plan: Planned,
    pub queue_events: bool,
}

impl Ticket {
    /// Whether the answer is a stream that goes on after its head.
    #[must_use]
    pub fn streamed(&self) -> bool {
        matches!(&self.plan, Planned::Chat(plan) if plan.stream)
    }
}

/// Whether a queued request may run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// It is this request's turn, and it now counts as running.
    Start,
    /// Other work runs first. `position` is how many units (05 §5.3); the estimate is
    /// `None` when the host has none.
    Wait {
        position: u64,
        estimated_wait_ms: Option<u64>,
    },
    /// The request is no longer in the queue: its app's grant ended.
    Gone,
}

/// The host's own work, which apps' requests wait behind: the user of the computer runs
/// something. `position` is what the host reports for the first waiting request, and
/// `estimated_wait_ms` its estimate for it, if it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hold {
    pub position: u64,
    pub estimated_wait_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrantCapability {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub models: Vec<String>,
}

/// A grant (01 §1.5), with the manifest the user approved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    pub grant_id: String,
    /// The app's endpoint id, 64 lowercase hex digits.
    pub app_id: String,
    pub manifest: Value,
    pub capabilities: Vec<GrantCapability>,
    pub limits: Limits,
    /// Unix seconds.
    pub created_at: u64,
    pub expires_at: Option<u64>,
}

impl Grant {
    fn api(&self, host_id: &EndpointId) -> Value {
        json!({
            "grant_id": self.grant_id,
            "app_id": self.app_id,
            "host_id": host_id.to_string(),
            "manifest_digest": ManifestDigest::of(&self.manifest).to_string(),
            "capabilities": self.capabilities,
            "limits": self.limits,
            "created_at": rfc3339(self.created_at),
            "expires_at": self.expires_at.map(rfc3339),
            "pending_manifest": null,
        })
    }
}

/// What the host keeps across restarts: the grants, and for each ended grant its app id and
/// end time and nothing else (01 §1.6).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub grants: Vec<Grant>,
    pub ended: Vec<(String, u64)>,
}

/// Who sent a request: the endpoint id the transport authenticated, and the network address
/// where the transport saw the peer itself.
#[derive(Debug, Clone, Copy)]
pub struct Peer {
    pub app: EndpointId,
    pub addr: Option<IpAddr>,
}

/// The host's answer to one request.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Write this response.
    Answer {
        status: u16,
        body: Option<Value>,
        allow: Option<&'static str>,
        /// For a `Retry-After` header, in seconds (04 §4.9).
        retry_after_secs: Option<u64>,
    },
    /// Close the connection at once, without an answer (02 §2.6).
    NoAnswer,
}

/// The answer, and what the embedding program must do besides writing it.
#[derive(Debug, Clone, PartialEq)]
pub struct Handled {
    pub reply: Reply,
    /// Close this app's connections once the answer is written: its grant has ended.
    pub close_connections: bool,
    /// [`Host::saved`] differs from before this call; write it down.
    pub state_changed: bool,
    /// The request is one for the model server, and the host accepted it. `reply` is then
    /// not to be written: the answer is the model's, which the program gets by running the
    /// ticket.
    pub ticket: Option<Ticket>,
}

/// One capability of a pending request, for the approval screen (01 §1.4).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingCapability {
    /// As the manifest has it: `id`, `type`, `purpose`, `required`, `constraints`.
    pub declared: Value,
    /// The host's models that meet every constraint. Only these may be bound.
    pub models: Vec<Model>,
    /// Constraints this host doesn't understand; with any, no model matches (03 §3.3).
    pub not_understood: Vec<String>,
}

/// A pairing request waiting for the user (01 §1.4). The manifest's text is declared by the
/// app and not verified: clean it with `oml_proto::display::clean` before showing it.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingView {
    pub pending_id: String,
    pub app_id: EndpointId,
    pub phrase: CheckPhrase,
    pub manifest: Value,
    pub capabilities: Vec<PendingCapability>,
    /// Unix seconds.
    pub expires_at: u64,
}

/// The user's decision to approve.
#[derive(Debug, Clone, PartialEq)]
pub struct Approval {
    /// Each approved capability id with the model ids bound to it, possibly none. A
    /// capability left out is refused.
    pub capabilities: BTreeMap<String, Vec<String>>,
    pub limits: Limits,
    /// Unix seconds; `None` for no expiry.
    pub expires_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecideError {
    #[error("no pairing request with that id is waiting")]
    NotWaiting,
    #[error("the manifest has no capability {0}")]
    NoSuchCapability(String),
    #[error("the model {model} does not meet the constraints of {capability}")]
    ModelDoesNotMatch { capability: String, model: String },
}

struct OpenOffer {
    secret: PairingSecret,
    expires_at: u64,
    used: bool,
}

enum Outcome {
    Waiting,
    Approved,
    Refused,
}

struct Pending {
    id: String,
    app: EndpointId,
    manifest: Manifest,
    nonce: [u8; 16],
    expires_at: u64,
    outcome: Outcome,
}

#[derive(PartialEq, Eq, Hash)]
enum Sender {
    App(EndpointId),
    Addr(IpAddr),
}

/// One request in the queue or running.
struct Work {
    id: String,
    app: EndpointId,
    /// The grant it was checked against. Under another grant it doesn't run.
    grant_id: String,
    running: bool,
    /// The order of arrival.
    arrived: u64,
}

#[derive(Default)]
struct State {
    work: Vec<Work>,
    /// When each app's requests of the last minute started, for `requests_per_minute`.
    starts: HashMap<EndpointId, VecDeque<u64>>,
    /// A counter for arrivals and turns.
    tick: u64,
    /// When each app last got a turn, as a value of `tick`.
    last_turn: HashMap<EndpointId, u64>,
    hold: Option<Hold>,
    offers: Vec<OpenOffer>,
    pending: Vec<Pending>,
    grants: HashMap<EndpointId, Grant>,
    ended: HashMap<EndpointId, u64>,
    wrong_proofs: HashMap<Sender, VecDeque<u64>>,
    /// Apps whose grants ran out, not yet handed to the embedding program.
    expired: Vec<EndpointId>,
}

/// The host's state. See the crate documentation.
pub struct Host {
    config: HostConfig,
    state: Mutex<State>,
    /// Woken whenever the queue changes.
    queue_changed: tokio::sync::Notify,
}

fn random_id() -> String {
    rand::random::<[u8; 16]>()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn answer(status: u16, body: Value) -> Reply {
    Reply::Answer {
        status,
        body: Some(body),
        allow: None,
        retry_after_secs: None,
    }
}

fn error_reply(error: &ApiError) -> Reply {
    answer(error.status(), error.to_json())
}

fn refuse(kind: ErrorType, message: &str) -> Reply {
    let error = ApiError::new(kind, message);
    answer(error.status(), error.to_json())
}

impl State {
    /// Drops what has run out. Returns whether the saved state changed.
    fn sweep(&mut self, now: u64) -> bool {
        self.offers.retain(|offer| offer.expires_at > now);
        self.pending
            .retain(|p| p.expires_at + OUTCOME_KEEP_SECS > now);
        for times in self.wrong_proofs.values_mut() {
            while times.front().is_some_and(|t| t + 60 <= now) {
                times.pop_front();
            }
        }
        self.wrong_proofs.retain(|_, times| !times.is_empty());
        let forgotten = self.ended.len();
        self.ended
            .retain(|_, ended_at| *ended_at + ENDED_KEEP_SECS > now);
        let expired: Vec<EndpointId> = self
            .grants
            .iter()
            .filter(|(_, g)| g.expires_at.is_some_and(|t| t <= now))
            .map(|(app, _)| *app)
            .collect();
        for app in &expired {
            self.end(app, now);
        }
        let changed = !expired.is_empty() || self.ended.len() != forgotten;
        self.expired.extend(expired);
        changed
    }

    /// Ends a grant (01 §1.6): the grant and everything held for it go; the app id and the
    /// end time stay.
    fn end(&mut self, app: &EndpointId, now: u64) -> bool {
        if self.grants.remove(app).is_none() {
            return false;
        }
        self.pending.retain(|p| p.app != *app);
        self.ended.insert(*app, now);
        self.work.retain(|w| w.app != *app);
        self.starts.remove(app);
        self.last_turn.remove(app);
        true
    }

    fn running(&self) -> usize {
        self.work.iter().filter(|w| w.running).count()
    }

    /// The waiting requests in the order they get their turns: the app that had a turn
    /// longest ago goes first (05 §5.1, fair turns), and one app's requests go in the order
    /// they came.
    fn waiting(&self) -> Vec<&Work> {
        let mut waiting: Vec<&Work> = self.work.iter().filter(|w| !w.running).collect();
        waiting.sort_by_key(|w| (self.last_turn.get(&w.app).copied().unwrap_or(0), w.arrived));
        waiting
    }

    /// The position and the estimate for the waiting request at `index` of [`State::waiting`].
    fn place(&self, index: usize) -> (u64, Option<u64>) {
        match self.hold {
            Some(hold) => (
                hold.position.saturating_add(index as u64),
                hold.estimated_wait_ms,
            ),
            // This crate measures nothing, so it has no estimate of its own.
            None => ((self.running() + index) as u64, None),
        }
    }
}

impl Host {
    /// Starts from what was saved. A saved entry that can't be read is an error, not skipped.
    pub fn new(config: HostConfig, saved: Saved) -> Result<Self, String> {
        let mut state = State::default();
        for grant in saved.grants {
            let app: EndpointId = grant
                .app_id
                .parse()
                .map_err(|_| format!("a saved grant has the app id {:?}", grant.app_id))?;
            state.grants.insert(app, grant);
        }
        for (app_id, ended_at) in saved.ended {
            let app: EndpointId = app_id
                .parse()
                .map_err(|_| format!("a saved ended grant has the app id {app_id:?}"))?;
            state.ended.insert(app, ended_at);
        }
        Ok(Self {
            config,
            state: Mutex::new(state),
            queue_changed: tokio::sync::Notify::new(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while the lock was held leaves the state as it was at that moment; every
        // change below is made in one step, so it is still consistent.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What to write down so that a restart keeps the grants.
    pub fn saved(&self) -> Saved {
        let state = self.state();
        let mut grants: Vec<Grant> = state.grants.values().cloned().collect();
        grants.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        let mut ended: Vec<(String, u64)> = state
            .ended
            .iter()
            .map(|(app, at)| (app.to_string(), *at))
            .collect();
        ended.sort();
        Saved { grants, ended }
    }

    /// Makes a pairing offer valid for `ttl_secs`, and for [`MAX_OFFER_SECS`] at most,
    /// reachable at `addrs`. `None` when too many offers are open already.
    pub fn new_offer(&self, now: u64, ttl_secs: u64, addrs: Vec<SocketAddr>) -> Option<Offer> {
        let mut state = self.state();
        state.sweep(now);
        if state.offers.len() >= MAX_OFFERS {
            return None;
        }
        let secret = PairingSecret::from_bytes(rand::random());
        let expires_at = now.saturating_add(ttl_secs.min(MAX_OFFER_SECS));
        state.offers.push(OpenOffer {
            secret: secret.clone(),
            expires_at,
            used: false,
        });
        Some(Offer {
            host_id: self.config.host_id,
            secret,
            expires_at,
            addrs,
            relay: None,
            name: Some(self.config.name.clone()),
        })
    }

    /// The user cancels every open offer (01 §1.2).
    pub fn cancel_offers(&self) {
        self.state().offers.clear();
    }

    /// The largest request body the host reads ([`HostConfig::max_request_bytes`]).
    pub fn max_request_bytes(&self) -> usize {
        self.config.max_request_bytes
    }

    /// Whether a connection from `app` is kept at all (02 §2.6). False means: close it at
    /// once, without an answer.
    pub fn admits(&self, app: &EndpointId, now: u64) -> bool {
        let mut state = self.state();
        state.sweep(now);
        state.grants.contains_key(app)
            || state.ended.contains_key(app)
            || state.offers.iter().any(|offer| !offer.used)
            || state.pending.iter().any(|p| p.app == *app)
    }

    /// Whether a pairing request of `app` is waiting for the user's decision.
    pub fn waits_for_the_user(&self, app: &EndpointId, now: u64) -> bool {
        let mut state = self.state();
        state.sweep(now);
        state
            .pending
            .iter()
            .any(|p| p.app == *app && matches!(p.outcome, Outcome::Waiting) && p.expires_at > now)
    }

    /// Whether `app` has a live grant.
    pub fn has_grant(&self, app: &EndpointId, now: u64) -> bool {
        let mut state = self.state();
        state.sweep(now);
        state.grants.contains_key(app)
    }

    /// How much of a request's body is worth reading before [`Host::handle`] is called: the
    /// answer depends on no byte past this. An app with no grant gets the pairing limit on
    /// the pairing path and nothing elsewhere, so a stranger can't make the host read more.
    pub fn body_limit(&self, app: &EndpointId, path: &str, now: u64) -> usize {
        if path.split('?').next() == Some("/oml/v0/pair") {
            MAX_PAIR_BODY_BYTES
        } else if self.has_grant(app, now) {
            self.config.max_request_bytes
        } else {
            0
        }
    }

    /// Answers one request. `path` may carry a query, which is ignored.
    ///
    /// This takes no work for the model server: a chat or embeddings request is refused
    /// with `model_unavailable`. A program that runs them calls [`Host::handle_with`] and
    /// sees to the [`Ticket`].
    pub fn handle(&self, peer: Peer, method: &str, path: &str, body: &[u8], now: u64) -> Handled {
        let mut handled =
            self.handle_with(peer, method, path, RequestOptions::default(), body, now);
        if let Some(ticket) = handled.ticket.take() {
            // Left in the queue with nobody to run it, it would hold up every other request.
            self.finish(&ticket.id);
            handled.reply = error_reply(
                &ApiError::new(
                    ErrorType::ModelUnavailable,
                    "The model can't run on this computer right now.",
                )
                .with_detail("reason", "no_model_server"),
            );
        }
        handled
    }

    /// [`Host::handle`], with what the request's headers ask of the queue.
    pub fn handle_with(
        &self,
        peer: Peer,
        method: &str,
        path: &str,
        options: RequestOptions,
        body: &[u8],
        now: u64,
    ) -> Handled {
        let mut state = self.state();
        let mut ticket = None;
        let mut state_changed = state.sweep(now);
        let mut close_connections = false;
        let path = path.split('?').next().unwrap_or_default();
        let pending_id = path
            .strip_prefix("/oml/v0/pair/")
            .filter(|id| !id.is_empty() && !id.contains('/'));

        let reply = 'reply: {
            if !state.grants.contains_key(&peer.app) {
                let may_pair = match pending_id {
                    Some(id) => state
                        .pending
                        .iter()
                        .any(|p| p.app == peer.app && p.id == id),
                    // An offer that was used is no offer any more (01 §1.2): it admits no
                    // stranger. An app whose own request is waiting may still ask, and is
                    // told `offer_used`.
                    None => {
                        path == "/oml/v0/pair"
                            && (state.offers.iter().any(|offer| !offer.used)
                                || state.pending.iter().any(|p| p.app == peer.app))
                    }
                };
                if !may_pair {
                    if state.ended.contains_key(&peer.app) {
                        close_connections = true;
                        break 'reply refuse(
                            ErrorType::GrantRevoked,
                            "This app is no longer paired with this computer.",
                        );
                    }
                    break 'reply Reply::NoAnswer;
                }
            }
            let allowed: &'static str = match path {
                "/oml/v0/pair" => "POST",
                "/oml/v0/grant" => "GET, DELETE",
                "/oml/v0/host" | "/oml/v0/capabilities" | "/oml/v0/queue" | "/v1/models" => "GET",
                "/v1/chat/completions" | "/v1/embeddings" if self.config.serves_chat => "POST",
                _ if pending_id.is_some() => "GET, DELETE",
                _ => {
                    break 'reply refuse(
                        ErrorType::UnknownEndpoint,
                        "This host doesn't serve that path.",
                    );
                }
            };
            if !allowed.split(", ").any(|m| m == method) {
                let error = ApiError::new(
                    ErrorType::MethodNotAllowed,
                    "That path doesn't take this method.",
                );
                break 'reply Reply::Answer {
                    status: error.status(),
                    body: Some(error.to_json()),
                    allow: Some(allowed),
                    retry_after_secs: None,
                };
            }
            let limit = if path == "/oml/v0/pair" {
                MAX_PAIR_BODY_BYTES
            } else {
                self.config.max_request_bytes
            };
            if body.len() > limit {
                let error =
                    ApiError::new(ErrorType::PayloadTooLarge, "The request body is too large.")
                        .with_detail("max_bytes", limit);
                break 'reply error_reply(&error);
            }
            match (method, path) {
                ("POST", "/oml/v0/pair") => self.pair(&mut state, peer, body, now),
                ("GET", _) if pending_id.is_some() => {
                    self.pair_state(&state, &peer.app, pending_id.unwrap_or_default(), now)
                }
                ("DELETE", _) if pending_id.is_some() => {
                    state
                        .pending
                        .retain(|p| !(p.app == peer.app && Some(p.id.as_str()) == pending_id));
                    Reply::Answer {
                        status: 204,
                        body: None,
                        allow: None,
                        retry_after_secs: None,
                    }
                }
                ("GET", "/oml/v0/host") => answer(200, self.host_info()),
                ("GET", "/oml/v0/grant") => {
                    answer(200, state.grants[&peer.app].api(&self.config.host_id))
                }
                ("DELETE", "/oml/v0/grant") => {
                    state.end(&peer.app, now);
                    state_changed = true;
                    close_connections = true;
                    Reply::Answer {
                        status: 204,
                        body: None,
                        allow: None,
                        retry_after_secs: None,
                    }
                }
                ("GET", "/oml/v0/capabilities") => {
                    let busy = state.hold.is_some() || state.work.iter().any(|w| !w.running);
                    answer(200, self.capabilities(&state.grants[&peer.app], busy))
                }
                ("GET", "/oml/v0/queue") => answer(200, Self::queue(&state, &peer.app)),
                ("POST", "/v1/chat/completions" | "/v1/embeddings") => {
                    let models = &self.config.models;
                    let has_model = |id: &str| models.iter().any(|model| model.id == id);
                    let planned = |grant: &Grant| {
                        if path == "/v1/embeddings" {
                            chat::plan_embeddings(body, grant, &has_model).map(Planned::Embeddings)
                        } else {
                            chat::plan(body, grant, &has_model).map(Planned::Chat)
                        }
                    };
                    match self.begin(&mut state, &peer.app, options, planned, now) {
                        Ok(accepted) => {
                            ticket = Some(accepted);
                            // Not written: see `Handled::ticket`.
                            Reply::NoAnswer
                        }
                        Err(reply) => reply,
                    }
                }
                ("GET", "/v1/models") => {
                    let mut ids: Vec<&String> = state.grants[&peer.app]
                        .capabilities
                        .iter()
                        .flat_map(|c| &c.models)
                        .collect();
                    ids.sort();
                    ids.dedup();
                    let data: Vec<Value> = ids
                        .iter()
                        .map(|id| json!({ "id": id, "object": "model" }))
                        .collect();
                    answer(200, json!({ "object": "list", "data": data }))
                }
                _ => refuse(
                    ErrorType::Internal,
                    "The host has no handler for a path it lists.",
                ),
            }
        };
        drop(state);
        if close_connections {
            // The app's waiting requests are gone with its grant.
            self.queue_changed.notify_waiters();
        }
        Handled {
            reply,
            close_connections,
            state_changed,
            ticket,
        }
    }

    /// `GET /oml/v0/queue` (05 §5.3): this app's own work and nobody else's.
    fn queue(state: &State, app: &EndpointId) -> Value {
        let mut items = Vec::new();
        for work in state.work.iter().filter(|w| w.running && w.app == *app) {
            items.push(json!({ "kind": "request", "id": work.id, "position": 0,
                "estimated_wait_ms": 0, "basis": "measured" }));
        }
        for (index, work) in state.waiting().iter().enumerate() {
            if work.app == *app {
                let (position, estimate) = state.place(index);
                items.push(
                    json!({ "kind": "request", "id": work.id, "position": position,
                    "estimated_wait_ms": estimate,
                    "basis": estimate.map(|_| "rough") }),
                );
            }
        }
        let busy = state.hold.is_some() || !state.work.is_empty();
        json!({ "host_state": if busy { "busy" } else { "idle" }, "items": items })
    }

    /// A request for the model server up to the queue: the request against the grant
    /// (`planned`), then the app's limits, then whether the work can be queued (04 §4.9,
    /// checks 3 to 8).
    fn begin(
        &self,
        state: &mut State,
        app: &EndpointId,
        options: RequestOptions,
        planned: impl Fn(&Grant) -> Result<Planned, ApiError>,
        now: u64,
    ) -> Result<Ticket, Reply> {
        let grant = &state.grants[app];
        if options.max_wait_unreadable {
            return Err(error_reply(
                &ApiError::new(
                    ErrorType::InvalidRequest,
                    "OML-Max-Wait is a number of milliseconds.",
                )
                .with_param("OML-Max-Wait"),
            ));
        }
        let plan = planned(grant).map_err(|error| error_reply(&error))?;
        let limits = grant.limits.clone();
        let grant_id = grant.grant_id.clone();

        let limited = |limit: &str| {
            ApiError::new(
                ErrorType::RateLimited,
                "This app has reached a limit the user set for it.",
            )
            .with_detail("limit", limit)
        };
        let starts = state.starts.entry(*app).or_default();
        while starts.front().is_some_and(|t| t + 60 <= now) {
            starts.pop_front();
        }
        if starts.len() as u64 >= limits.requests_per_minute {
            let wait = starts
                .front()
                .map_or(60, |t| (t + 60).saturating_sub(now).max(1));
            let error = limited("requests_per_minute").with_detail("retry_after_ms", wait * 1000);
            return Err(Reply::Answer {
                status: error.status(),
                body: Some(error.to_json()),
                allow: None,
                retry_after_secs: Some(wait),
            });
        }
        let mine = state.work.iter().filter(|w| w.app == *app).count() as u64;
        if mine >= limits.max_concurrent_requests {
            return Err(error_reply(&limited("max_concurrent_requests")));
        }

        let waiting = state.work.iter().filter(|w| !w.running).count();
        let at_once =
            state.hold.is_none() && waiting == 0 && state.running() < self.config.chat_slots;
        if let (false, Some(max_wait)) = (at_once, options.max_wait_ms) {
            // 05 §5.1: answered at once, not held, when the wait is longer than the app
            // accepts or the host can't say how long it is.
            let (position, estimate) = state.place(waiting);
            if estimate.is_none_or(|estimate| estimate > max_wait) {
                return Err(error_reply(
                    &ApiError::new(
                        ErrorType::QueueBusy,
                        "This computer is busy with other work.",
                    )
                    .with_detail("position", position)
                    .with_detail("estimated_wait_ms", estimate),
                ));
            }
        }
        state.starts.entry(*app).or_default().push_back(now);
        state.tick += 1;
        let id = format!("req_{}", random_id());
        state.work.push(Work {
            id: id.clone(),
            app: *app,
            grant_id,
            running: false,
            arrived: state.tick,
        });
        Ok(Ticket {
            id,
            app: *app,
            plan,
            queue_events: options.queue_events,
        })
    }

    /// Whether the queued request `id` may run now. On [`Turn::Start`] it counts as
    /// running until [`Host::finish`]. A request whose grant has ended, run out or been
    /// replaced by a new one is [`Turn::Gone`], also while it runs.
    pub fn turn(&self, id: &str, now: u64) -> Turn {
        let mut state = self.state();
        let Some(work) = state.work.iter().find(|w| w.id == id) else {
            return Turn::Gone;
        };
        let app = work.app;
        let granted = state.grants.get(&app).is_some_and(|grant| {
            grant.grant_id == work.grant_id && grant.expires_at.is_none_or(|end| end > now)
        });
        if !granted {
            state.work.retain(|w| w.id != id);
            drop(state);
            self.queue_changed.notify_waiters();
            return Turn::Gone;
        }
        let waiting = state.waiting();
        let Some(index) = waiting.iter().position(|w| w.id == id) else {
            // It runs.
            return Turn::Start;
        };
        if index > 0 || state.hold.is_some() || state.running() >= self.config.chat_slots {
            let (position, estimated_wait_ms) = state.place(index);
            return Turn::Wait {
                position,
                estimated_wait_ms,
            };
        }
        state.tick += 1;
        let tick = state.tick;
        if let Some(work) = state.work.iter_mut().find(|w| w.id == id) {
            work.running = true;
        }
        state.last_turn.insert(app, tick);
        drop(state);
        self.queue_changed.notify_waiters();
        Turn::Start
    }

    /// The request `id` is over: answered, failed or cancelled. Its place goes to the next.
    pub fn finish(&self, id: &str) {
        self.state().work.retain(|w| w.id != id);
        self.queue_changed.notify_waiters();
    }

    /// Resolves when the queue has changed since this was called: a request started or
    /// ended, or the hold changed. Ask [`Host::turn`] again then.
    pub async fn queue_changed(&self) {
        self.queue_changed.notified().await;
    }

    /// Sets or lifts the hold: while one is set, no app's request starts.
    pub fn hold(&self, hold: Option<Hold>) {
        self.state().hold = hold;
        self.queue_changed.notify_waiters();
    }

    /// `POST /oml/v0/pair`: the checks of 01 §1.3 step 3, in that order.
    fn pair(&self, state: &mut State, peer: Peer, body: &[u8], now: u64) -> Reply {
        let senders = || {
            [Some(Sender::App(peer.app)), peer.addr.map(Sender::Addr)]
                .into_iter()
                .flatten()
        };
        let oldest = senders()
            .filter_map(|s| state.wrong_proofs.get(&s))
            .filter(|t| t.len() >= WRONG_PROOFS_PER_MINUTE)
            .filter_map(|t| t.front().copied())
            .min();
        if let Some(oldest) = oldest {
            let error = ApiError::new(
                ErrorType::RateLimited,
                "Too many wrong pairing attempts. Wait a minute.",
            )
            .with_detail("limit", "pairing_attempts")
            .with_detail("retry_after_ms", (oldest + 60).saturating_sub(now) * 1000);
            return answer(error.status(), error.to_json());
        }
        // Read as I-JSON first, so that the manifest has one meaning before its proof is
        // checked. A body that isn't even that can't carry a proof of anything.
        let Ok(request) = manifest::parse_i_json(body) else {
            return refuse(
                ErrorType::InvalidRequest,
                "The pairing request is not I-JSON.",
            );
        };
        let fields = request.as_object();
        let (Some(declared), Some(proof)) = (
            request.get("manifest"),
            request.get("proof").and_then(Value::as_str),
        ) else {
            return refuse(
                ErrorType::InvalidRequest,
                "A pairing request has a manifest and a proof.",
            );
        };
        if fields.is_some_and(|f| f.len() != 2) {
            return refuse(
                ErrorType::InvalidRequest,
                "A pairing request has only a manifest and a proof.",
            );
        }
        let digest = ManifestDigest::of(declared);
        // Every open offer is tried, so that the time taken doesn't say which one matched.
        let mut matched = None;
        for (index, offer) in state.offers.iter().enumerate() {
            if verify_proof(
                &offer.secret,
                &self.config.host_id,
                &peer.app,
                &digest,
                proof,
            ) {
                matched = Some(index);
            }
        }
        let Some(index) = matched else {
            for sender in senders() {
                state.wrong_proofs.entry(sender).or_default().push_back(now);
            }
            return refuse(
                ErrorType::PairingFailed,
                "The pairing code is wrong or no longer valid.",
            );
        };
        if state.offers[index].used {
            return refuse(
                ErrorType::OfferUsed,
                "This pairing code was already used, by this or another device.",
            );
        }
        let text = serde_json::to_vec(declared).unwrap_or_default();
        let manifest = match manifest::parse(&text, V01_TYPES) {
            Ok(manifest) => manifest,
            Err(e) => {
                let error = ApiError::new(ErrorType::ManifestInvalid, e.message).with_param(e.path);
                return answer(error.status(), error.to_json());
            }
        };
        state.offers[index].used = true;
        // One request per app at a time: a new one replaces what the app left waiting.
        state
            .pending
            .retain(|p| !(p.app == peer.app && matches!(p.outcome, Outcome::Waiting)));
        let pending = Pending {
            id: random_id(),
            app: peer.app,
            manifest,
            nonce: rand::random(),
            expires_at: state.offers[index].expires_at + PENDING_AFTER_OFFER_SECS,
            outcome: Outcome::Waiting,
        };
        let body = json!({ "pending_id": pending.id, "nonce_h": format_nonce(&pending.nonce), "expires_at": rfc3339(pending.expires_at) });
        state.pending.push(pending);
        answer(202, body)
    }

    fn pair_state(&self, state: &State, app: &EndpointId, id: &str, now: u64) -> Reply {
        let Some(pending) = state.pending.iter().find(|p| p.app == *app && p.id == id) else {
            return refuse(
                ErrorType::UnknownEndpoint,
                "No pairing request with that id.",
            );
        };
        match pending.outcome {
            Outcome::Refused => answer(200, json!({ "state": "refused" })),
            Outcome::Approved => match state.grants.get(app) {
                Some(grant) => answer(
                    200,
                    json!({ "state": "approved", "grant": grant.api(&self.config.host_id) }),
                ),
                None => refuse(
                    ErrorType::GrantRevoked,
                    "This app is no longer paired with this computer.",
                ),
            },
            Outcome::Waiting if pending.expires_at <= now => {
                answer(200, json!({ "state": "expired" }))
            }
            Outcome::Waiting => answer(200, json!({ "state": "pending" })),
        }
    }

    fn host_info(&self) -> Value {
        let (chat_fields, embeddings_fields) = chat::optional_fields();
        let features = if self.config.serves_chat {
            json!({
                "chat": { "constraints": CHAT_CONSTRAINTS, "request_fields": chat_fields },
                "embeddings": { "constraints": [], "request_fields": embeddings_fields },
            })
        } else {
            json!({})
        };
        json!({
            "name": self.config.name,
            "implementation": { "name": self.config.implementation_name, "version": self.config.implementation_version },
            "versions": ["0.1"],
            "profiles": if self.config.serves_chat { json!(["core", "chat"]) } else { json!(["core"]) },
            "relay": null,
            "max_request_bytes": self.config.max_request_bytes,
            // This host runs no jobs; the schema's smallest value.
            "job_result_retention_seconds": 86_400,
            "long_jobs_paused_reason": null,
            "features": features,
        })
    }

    fn capabilities(&self, grant: &Grant, busy: bool) -> Value {
        let listed: Vec<Value> = grant
            .capabilities
            .iter()
            .map(|capability| {
                // A bound model the host no longer has can't serve (03 §3.6).
                let models: Vec<Value> =
                    self.config.models.iter().filter(|m| capability.models.contains(&m.id)).map(Model::listed).collect();
                // 04 §4.2: without an estimate, `busy` while other work is waiting to run.
                let status = match (models.is_empty(), busy) {
                    (true, _) => "missing",
                    (false, true) => "busy",
                    (false, false) => "ready",
                };
                json!({ "id": capability.id, "type": capability.kind, "status": status, "models": models })
            })
            .collect();
        json!({ "capabilities": listed })
    }

    fn view(&self, pending: &Pending) -> PendingView {
        let manifest = pending.manifest.value();
        let capabilities = manifest["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|declared| {
                let not_understood = not_understood(declared);
                let models = if not_understood.is_empty() {
                    self.config
                        .models
                        .iter()
                        .filter(|m| meets(m, declared) == Match::Meets)
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                PendingCapability {
                    declared: declared.clone(),
                    models,
                    not_understood,
                }
            })
            .collect();
        PendingView {
            pending_id: pending.id.clone(),
            app_id: pending.app,
            phrase: CheckPhrase::new(&self.config.host_id, &pending.app, &pending.nonce),
            manifest: manifest.clone(),
            capabilities,
            expires_at: pending.expires_at,
        }
    }

    /// The pairing requests waiting for the user.
    pub fn pending(&self, now: u64) -> Vec<PendingView> {
        let mut state = self.state();
        state.sweep(now);
        state
            .pending
            .iter()
            .filter(|p| matches!(p.outcome, Outcome::Waiting) && p.expires_at > now)
            .map(|p| self.view(p))
            .collect()
    }

    /// The user approves. Only models that meet a capability's constraints can be bound to
    /// it (03 §3.5). A grant the app already had is replaced.
    pub fn approve(
        &self,
        pending_id: &str,
        approval: Approval,
        now: u64,
    ) -> Result<Grant, DecideError> {
        let mut state = self.state();
        state.sweep(now);
        let index = state
            .pending
            .iter()
            .position(|p| {
                p.id == pending_id && matches!(p.outcome, Outcome::Waiting) && p.expires_at > now
            })
            .ok_or(DecideError::NotWaiting)?;
        let view = self.view(&state.pending[index]);
        let mut capabilities = Vec::new();
        for (id, models) in &approval.capabilities {
            let declared = view
                .capabilities
                .iter()
                .find(|c| c.declared["id"] == json!(id))
                .ok_or_else(|| DecideError::NoSuchCapability(id.clone()))?;
            if let Some(model) = models
                .iter()
                .find(|m| !declared.models.iter().any(|have| have.id == **m))
            {
                return Err(DecideError::ModelDoesNotMatch {
                    capability: id.clone(),
                    model: model.clone(),
                });
            }
            let kind = declared.declared["type"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            capabilities.push(GrantCapability {
                id: id.clone(),
                kind,
                models: models.clone(),
            });
        }
        let grant = Grant {
            grant_id: random_id(),
            app_id: view.app_id.to_string(),
            manifest: view.manifest,
            capabilities,
            limits: approval.limits,
            created_at: now,
            expires_at: approval.expires_at,
        };
        state.pending[index].outcome = Outcome::Approved;
        state.ended.remove(&view.app_id);
        state.grants.insert(view.app_id, grant.clone());
        Ok(grant)
    }

    /// The user refuses.
    pub fn refuse(&self, pending_id: &str, now: u64) -> Result<(), DecideError> {
        let mut state = self.state();
        let pending = state
            .pending
            .iter_mut()
            .find(|p| {
                p.id == pending_id && matches!(p.outcome, Outcome::Waiting) && p.expires_at > now
            })
            .ok_or(DecideError::NotWaiting)?;
        pending.outcome = Outcome::Refused;
        Ok(())
    }

    /// The live grants.
    pub fn grants(&self, now: u64) -> Vec<Grant> {
        let mut state = self.state();
        state.sweep(now);
        let mut grants: Vec<Grant> = state.grants.values().cloned().collect();
        grants.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        grants
    }

    /// The apps whose grants reached their `expires_at` since the last call. Call it from a
    /// timer: close those apps' connections and save the state (01 §1.6).
    pub fn take_expired(&self, now: u64) -> Vec<EndpointId> {
        let mut state = self.state();
        state.sweep(now);
        std::mem::take(&mut state.expired)
    }

    /// The user revokes a grant (01 §1.6). True if there was one: then close the app's
    /// connections and save the state.
    pub fn revoke(&self, app: &EndpointId, now: u64) -> bool {
        let ended = self.state().end(app, now);
        // The app's waiting requests are gone with its grant.
        self.queue_changed.notify_waiters();
        ended
    }
}
