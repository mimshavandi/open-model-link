//! A [`Host`] served over the transport: one task per connection, one per request.
//!
//! The server enforces what the state machine can't see: who may keep a connection open
//! (02 §2.6), how many connections and requests there are at once, how long a request may
//! take and how much of a body is read, and that an app's connections close when its grant
//! ends (01 §1.6).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use oml_proto::EndpointId;
use oml_transport::{Accepted, Body, Connection, Endpoint, RequestBody};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use crate::host::{Handled, Host, Peer, Reply, RequestOptions};
use crate::run_chat::{Backend, ChatLimits, answer_ticket};
use crate::time::unix_now as now;

/// What one server allows at once, and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServeLimits {
    /// Connections in all. One more is closed without an answer.
    pub connections: usize,
    /// Connections from one app.
    pub connections_per_app: usize,
    /// Connections from apps with no grant, which can only be there to pair. They count
    /// towards `connections` too, so the rest of it is kept for paired apps: strangers can't
    /// take every place while an offer is open. An app counts here for as long as it has no
    /// grant: once it is paired, its connections take none of these places.
    pub unpaired_connections: usize,
    /// How long a connection from an app with no grant may stay while no pairing request
    /// of that app waits for the user. It is enough to send the request; a stranger who
    /// sends none, or only wrong ones, loses the place.
    pub unpaired_life: Duration,
    /// Requests being answered on one connection. More wait their turn.
    pub requests_per_connection: usize,
    /// For a connection's handshake.
    pub handshake: Duration,
    /// For one request, from its first byte to the end of its answer.
    pub request: Duration,
    /// How long an app has to read `grant_revoked` before its connections close.
    pub close_after_answer: Duration,
    /// The limits of a chat request once the host has accepted it.
    pub chat: ChatLimits,
}

impl Default for ServeLimits {
    /// 32 connections, 4 per app and 8 for apps with no grant, which stay 10 seconds unless
    /// a pairing request of theirs is waiting; 8 requests at once on each; 10 seconds for a
    /// handshake and 30 for a request.
    fn default() -> Self {
        Self {
            connections: 32,
            connections_per_app: 4,
            unpaired_connections: 8,
            unpaired_life: Duration::from_secs(10),
            requests_per_connection: 8,
            handshake: Duration::from_secs(10),
            request: Duration::from_secs(30),
            close_after_answer: Duration::from_millis(500),
            chat: ChatLimits::default(),
        }
    }
}

/// The open connections, by app.
#[derive(Default)]
struct Open {
    by_app: HashMap<EndpointId, Vec<Connection>>,
    count: usize,
    /// For each connection, by its stable id: when it was let in, or when a pairing request
    /// of its app was last seen waiting, whichever is later.
    since: HashMap<usize, Instant>,
}

/// A connection's place among the open ones. Given back when this is dropped, also when
/// the connection's task panics or is cancelled.
struct Place {
    shared: Arc<Shared>,
    app: EndpointId,
    connection: Connection,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.shared.forget(&self.app, &self.connection);
    }
}

struct Shared {
    host: Arc<Host>,
    limits: ServeLimits,
    open: Mutex<Open>,
    save: Arc<dyn Fn() + Send + Sync>,
    /// The model server, for a host that serves chat.
    backend: Option<Arc<dyn Backend>>,
    /// Held while a save is handed over.
    saving: Mutex<()>,
}

/// A running server. Dropping it stops accepting; [`Server::shutdown`] also closes what is
/// open.
pub struct Server {
    shared: Arc<Shared>,
    endpoint: Endpoint,
    tasks: Vec<JoinHandle<()>>,
}

impl Shared {
    fn open(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a place for a new connection, or says no. Who is unpaired is judged by the
    /// grants as they are now, so an app that was paired on a connection no longer holds
    /// one of the places for unpaired apps.
    fn admit(self: &Arc<Self>, accepted: &Accepted) -> Option<Place> {
        let now = now();
        let mut open = self.open();
        let unpaired = || {
            open.by_app
                .iter()
                .filter(|(app, _)| !self.host.has_grant(app, now))
                .map(|(_, connections)| connections.len())
                .sum::<usize>()
        };
        if open.count >= self.limits.connections
            || open.by_app.get(&accepted.app).map_or(0, Vec::len) >= self.limits.connections_per_app
            || (!self.host.has_grant(&accepted.app, now)
                && unpaired() >= self.limits.unpaired_connections)
        {
            return None;
        }
        open.by_app
            .entry(accepted.app)
            .or_default()
            .push(accepted.connection.clone());
        open.count += 1;
        open.since
            .insert(accepted.connection.stable_id(), Instant::now());
        Some(Place {
            shared: self.clone(),
            app: accepted.app,
            connection: accepted.connection.clone(),
        })
    }

    /// Closes the connections of apps with no grant that have been here for longer than
    /// [`ServeLimits::unpaired_life`] with no pairing request waiting for the user.
    fn close_idle_unpaired(&self, now: u64) {
        let mut open = self.open();
        let Open { by_app, since, .. } = &mut *open;
        for (app, connections) in by_app.iter() {
            if self.host.has_grant(app, now) {
                continue;
            }
            let waiting = self.host.waits_for_the_user(app, now);
            for connection in connections {
                let Some(since) = since.get_mut(&connection.stable_id()) else {
                    continue;
                };
                if waiting {
                    *since = Instant::now();
                } else if since.elapsed() > self.limits.unpaired_life {
                    oml_transport::close(connection);
                }
            }
        }
    }

    /// Tells the program to save the state, off the async tasks: the program may write a
    /// file. One call at a time.
    async fn save(self: &Arc<Self>) {
        let shared = self.clone();
        let saving = tokio::task::spawn_blocking(move || {
            let _turn = shared.saving.lock().unwrap_or_else(PoisonError::into_inner);
            (shared.save)();
        });
        let _ = saving.await;
    }

    fn forget(&self, app: &EndpointId, connection: &Connection) {
        let mut open = self.open();
        if let Some(of_app) = open.by_app.get_mut(app) {
            let before = of_app.len();
            of_app.retain(|c| c.stable_id() != connection.stable_id());
            let gone = before - of_app.len();
            if of_app.is_empty() {
                open.by_app.remove(app);
            }
            open.count -= gone;
        }
        open.since.remove(&connection.stable_id());
    }

    fn close_app(&self, app: &EndpointId) {
        let connections = self.open().by_app.get(app).cloned().unwrap_or_default();
        for connection in connections {
            oml_transport::close(&connection);
        }
    }

    /// Once a second: end grants that ran out, and close connections of apps that have no
    /// business with the host any more, such as one that came for an offer that has expired.
    async fn keep_house(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let now = now();
            let expired = self.host.take_expired(now);
            if !expired.is_empty() {
                self.save().await;
            }
            let apps: Vec<EndpointId> = self.open().by_app.keys().copied().collect();
            for app in apps {
                if expired.contains(&app) || !self.host.admits(&app, now) {
                    self.close_app(&app);
                }
            }
            self.close_idle_unpaired(now);
        }
    }

    async fn connection(self: Arc<Self>, accepted: Accepted) {
        let Accepted {
            connection,
            app,
            addr,
        } = accepted.clone();
        // 02 §2.6: an app with no grant, no offer to answer and no pending request gets no
        // answer at all.
        let place = if self.host.admits(&app, now()) {
            self.admit(&accepted)
        } else {
            None
        };
        let Some(_place) = place else {
            oml_transport::close(&connection);
            return;
        };
        let turns = Arc::new(Semaphore::new(self.limits.requests_per_connection));
        loop {
            let Ok(turn) = turns.clone().acquire_owned().await else {
                break;
            };
            let Ok((send, recv)) = connection.accept_bi().await else {
                break;
            };
            let shared = self.clone();
            let closing = connection.clone();
            tokio::spawn(async move {
                let peer = Peer { app, addr };
                let after = Arc::new(Mutex::new(None));
                let noted = after.clone();
                let handler = |request| shared.clone().answer(peer, request, noted);
                let serving = oml_transport::serve(recv, send, handler);
                tokio::pin!(serving);
                let chat = || {
                    matches!(
                        *after.lock().unwrap_or_else(PoisonError::into_inner),
                        Some(After::Chat)
                    )
                };
                // An accepted chat goes on under its own limits while the model server works
                // or a stream runs, and no longer than those allow in all. What is left
                // after that, writing an answer that is ready, is under the request limit
                // again: an app that doesn't read it doesn't keep it in memory for good.
                let end_by = tokio::time::Instant::now() + shared.limits.chat.total();
                let served = loop {
                    match tokio::time::timeout(shared.limits.request, &mut serving).await {
                        Ok(served) => break Ok(served),
                        Err(_) if chat() && tokio::time::Instant::now() < end_by => {}
                        Err(elapsed) => break Err(elapsed),
                    }
                };
                drop(turn);
                let after = after.lock().unwrap_or_else(PoisonError::into_inner).take();
                match after {
                    // Too slow, or the stream broke before a request arrived: the stream
                    // was dropped, which resets it.
                    None => {}
                    Some(After::CloseAtOnce) => oml_transport::close(&closing),
                    Some(After::CloseApp) => {
                        // Give the answer time to arrive: closing a connection drops what
                        // the other side hasn't acknowledged yet.
                        if served.is_ok() {
                            tokio::time::sleep(shared.limits.close_after_answer).await;
                        }
                        shared.close_app(&app);
                    }
                    Some(After::Nothing | After::Chat) => {}
                }
            });
        }
    }

    async fn answer(
        self: Arc<Self>,
        peer: Peer,
        request: Request<RequestBody>,
        after: Arc<Mutex<Option<After>>>,
    ) -> Response<Body> {
        let (head, mut body) = request.into_parts();
        let path = head.uri.path_and_query().map_or("/", |p| p.as_str());
        // Who is asking and for what decides how much of the body is read, before any of it
        // is: one byte more than the request may have, and no further. The state machine
        // then answers `payload_too_large` in its place in the order of checks (04 §4.9).
        let most = self.host.body_limit(&peer.app, path, now()) + 1;
        let mut bytes = Vec::new();
        while bytes.len() < most {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Some(data) = frame.data_ref() {
                        let room = most - bytes.len();
                        bytes.extend_from_slice(&data[..data.len().min(room)]);
                    }
                }
                Some(Err(_)) => {
                    *after.lock().unwrap_or_else(PoisonError::into_inner) = Some(After::Nothing);
                    return status_only(StatusCode::BAD_REQUEST);
                }
                None => break,
            }
        }
        drop(body);
        let header = |name: &str| head.headers.get(name).and_then(|value| value.to_str().ok());
        let options =
            RequestOptions::from_headers(header("OML-Max-Wait"), header("OML-Queue-Events"));
        let Handled {
            reply,
            close_connections,
            state_changed,
            ticket,
        } = self
            .host
            .handle_with(peer, head.method.as_str(), path, options, &bytes, now());
        if let Some(ticket) = ticket {
            let Some(backend) = self.backend.clone() else {
                // The program said the host serves chat and gave no backend.
                self.host.finish(&ticket.id);
                *after.lock().unwrap_or_else(PoisonError::into_inner) = Some(After::Nothing);
                return status_only(StatusCode::INTERNAL_SERVER_ERROR);
            };
            // From here the chat's own limits apply, not the limit on one request.
            *after.lock().unwrap_or_else(PoisonError::into_inner) = Some(After::Chat);
            let streamed = ticket.streamed();
            let response =
                answer_ticket(self.host.clone(), backend, ticket, self.limits.chat, now).await;
            if !streamed {
                // The answer is whole: only its writing is left.
                *after.lock().unwrap_or_else(PoisonError::into_inner) = Some(After::Nothing);
            }
            return response;
        }
        if state_changed {
            // Before the answer: an app that is told its grant ended can rely on it.
            self.save().await;
        }
        let (then, response) = match reply {
            Reply::NoAnswer => (After::CloseAtOnce, status_only(StatusCode::FORBIDDEN)),
            Reply::Answer {
                status,
                body,
                allow,
                retry_after_secs,
            } => {
                let mut response = match body {
                    Some(json) => {
                        let mut response = Response::new(Body::full(Bytes::from(json.to_string())));
                        response.headers_mut().insert(
                            header::CONTENT_TYPE,
                            header::HeaderValue::from_static("application/json"),
                        );
                        response
                    }
                    None => Response::new(Body::empty()),
                };
                *response.status_mut() =
                    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                if let Some(allow) = allow {
                    response
                        .headers_mut()
                        .insert(header::ALLOW, header::HeaderValue::from_static(allow));
                }
                if let Some(seconds) = retry_after_secs {
                    response
                        .headers_mut()
                        .insert(header::RETRY_AFTER, header::HeaderValue::from(seconds));
                }
                let then = if close_connections {
                    After::CloseApp
                } else {
                    After::Nothing
                };
                (then, response)
            }
        };
        *after.lock().unwrap_or_else(PoisonError::into_inner) = Some(then);
        if matches!(then, After::CloseAtOnce) {
            // The connection goes before anything of this is written.
            if let Some(connection) = self.open().by_app.get(&peer.app) {
                connection.iter().for_each(oml_transport::close);
            }
        }
        response
    }
}

/// What to do once a request is answered.
#[derive(Debug, Clone, Copy)]
enum After {
    Nothing,
    /// The app's grant ended with this request: close its connections (01 §1.6).
    CloseApp,
    /// No answer is due: close the connection (02 §2.6).
    CloseAtOnce,
    /// The request is a chat that was accepted and is not answered in full yet: it runs
    /// under [`ChatLimits`], for as long as those allow.
    Chat,
}

fn status_only(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

impl Server {
    /// Serves `host` on `endpoint`, which must be a host endpoint (`oml_transport::bind`).
    ///
    /// `backend` is the model server of a host that serves chat
    /// ([`crate::HostConfig::serves_chat`]).
    ///
    /// `save` is called whenever the server changed the state: an app ended its grant, or a
    /// grant ran out. The program then writes [`Host::saved`] down. It should take the state
    /// and write it under one lock of its own, shared with its other saves, so that an older
    /// state never lands after a newer one. The call is made on a thread where blocking is
    /// allowed, one at a time, and the request that caused it is answered only when it
    /// returns. What the program changes through [`Host`]'s own calls (approving, revoking)
    /// is the program's to save. A save that fails is the program's to report.
    pub fn start(
        host: Arc<Host>,
        endpoint: Endpoint,
        limits: ServeLimits,
        backend: Option<Arc<dyn Backend>>,
        save: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            host,
            limits,
            open: Mutex::default(),
            save: Arc::new(save),
            backend,
            saving: Mutex::default(),
        });
        let accepting = {
            let (shared, endpoint) = (shared.clone(), endpoint.clone());
            tokio::spawn(async move {
                while let Some(incoming) = endpoint.accept().await {
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        let within = shared.limits.handshake;
                        if let Some(accepted) = oml_transport::accept(incoming, within).await {
                            shared.connection(accepted).await;
                        }
                    });
                }
            })
        };
        let housekeeping = tokio::spawn(shared.clone().keep_house());
        Self {
            shared,
            endpoint,
            tasks: vec![accepting, housekeeping],
        }
    }

    /// Closes an app's connections. Call it after [`Host::revoke`] (01 §1.6).
    pub fn close_app(&self, app: &EndpointId) {
        self.shared.close_app(app);
    }

    /// How many connections are open.
    pub fn connections(&self) -> usize {
        self.shared.open().count
    }

    /// Stops accepting and closes every connection.
    pub async fn shutdown(self) {
        self.endpoint.close().await;
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
