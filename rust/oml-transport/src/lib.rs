//! The Open Model Link transport (spec 02): an iroh endpoint with every outside service off,
//! and one HTTP/1.1 exchange per bidirectional QUIC stream.
//!
//! - [`bind`] makes an endpoint for a host or an app. It uses no relay, publishes its address
//!   nowhere, looks addresses up nowhere, and never asks the router to open a port (§2.5).
//!   Port mapping isn't even in the build: iroh is compiled without its `portmapper` feature.
//! - [`connect`] dials a host by its endpoint id at direct addresses, with ALPN `oml/0.1`.
//!   It never sends 0-RTT data (§2.1): this crate has no call that does.
//! - [`accept`] finishes the handshake of a connection a host was dialled with.
//! - [`exchange`] is the app's side of one request (§2.6); [`serve`] is the host's side.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use iroh::endpoint::{
    ConnectionError, IncomingAddr, NetReportConfig, PortmapperConfig, RecvStream, SendStream,
    VarInt, presets,
};
use iroh::{EndpointAddr, PublicKey, RelayMode, SecretKey};
use oml_proto::EndpointId;

mod http1;

pub use http1::{
    Body, BodySender, ExchangeError, PROBE, RequestBody, ResponseBody, Waits, exchange, probe_wait,
    serve,
};
pub use iroh::Endpoint;
pub use iroh::endpoint::{Connection, Incoming};

/// The ALPN identifier of this draft (§2.1).
pub const ALPN: &[u8] = b"oml/0.1";

/// Which side an endpoint is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Accepts `oml/0.1` connections.
    Host,
    /// Only dials.
    App,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("the endpoint could not start: {0}")]
    Bind(String),
    #[error("a host endpoint needs the local addresses to listen on")]
    NoBindAddress,
    #[error("the address {0} can't be used: {1}")]
    BindAddr(SocketAddr, String),
    #[error("{0} is not an Ed25519 public key")]
    NotAKey(EndpointId),
    #[error("no address to reach the host at: the offer had none and none was saved")]
    NoAddress,
    #[error("the host could not be reached: {0}")]
    Connect(String),
    #[error("the host did not answer within {0:?}")]
    ConnectTimedOut(Duration),
    #[error("the other side is not the expected endpoint")]
    WrongPeer,
}

/// Starts an endpoint with the given long-term key.
///
/// `bind_addrs` are the local addresses to use. A host must name them, so that it never
/// listens on an interface nobody chose ([`TransportError::NoBindAddress`]). For an app, empty
/// means any interface, on a port the system picks; an app accepts no connection.
pub async fn bind(
    role: Role,
    secret_key: &[u8; 32],
    bind_addrs: &[SocketAddr],
) -> Result<Endpoint, TransportError> {
    if role == Role::Host && bind_addrs.is_empty() {
        return Err(TransportError::NoBindAddress);
    }
    // The minimal preset sets only the TLS provider: no address lookup service, no relays.
    // The calls below repeat that on purpose, so that a change of iroh's defaults can't turn
    // an outside service on.
    let mut builder = iroh::endpoint::Builder::new(presets::Minimal)
        .secret_key(SecretKey::from_bytes(secret_key))
        .relay_mode(RelayMode::Disabled)
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal());
    if !bind_addrs.is_empty() {
        builder = builder.clear_ip_transports();
        for addr in bind_addrs {
            builder = builder
                .bind_addr(*addr)
                .map_err(|e| TransportError::BindAddr(*addr, e.to_string()))?;
        }
    }
    if role == Role::Host {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    builder
        .bind()
        .await
        .map_err(|e| TransportError::Bind(e.to_string()))
}

/// A new long-term key, from the system's random source.
pub fn generate_key() -> [u8; 32] {
    SecretKey::generate().to_bytes()
}

/// The endpoint id that belongs to a long-term key.
pub fn id_of_key(secret_key: &[u8; 32]) -> EndpointId {
    EndpointId::from_bytes(*SecretKey::from_bytes(secret_key).public().as_bytes())
}

/// The endpoint's own id.
pub fn id_of(endpoint: &Endpoint) -> EndpointId {
    EndpointId::from_bytes(*endpoint.id().as_bytes())
}

/// The id the other side of a connection proved in the handshake. It is the only credential
/// (§2.6).
pub fn remote_id(connection: &Connection) -> EndpointId {
    EndpointId::from_bytes(*connection.remote_id().as_bytes())
}

/// Dials `host` at direct addresses and waits up to `timeout` for the handshake, which proves
/// the other side holds the key for `host` (§1.3 step 1).
pub async fn connect(
    endpoint: &Endpoint,
    host: &EndpointId,
    addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<Connection, TransportError> {
    if addrs.is_empty() {
        return Err(TransportError::NoAddress);
    }
    let key = PublicKey::from_bytes(host.as_bytes()).map_err(|_| TransportError::NotAKey(*host))?;
    let mut addr = EndpointAddr::new(key);
    for ip in addrs {
        addr = addr.with_ip_addr(*ip);
    }
    let connection = tokio::time::timeout(timeout, endpoint.connect(addr, ALPN))
        .await
        .map_err(|_| TransportError::ConnectTimedOut(timeout))?
        .map_err(|e| TransportError::Connect(e.to_string()))?;
    if remote_id(&connection) != *host {
        connection.close(VarInt::from_u32(0), b"");
        return Err(TransportError::WrongPeer);
    }
    Ok(connection)
}

/// One request's stream pair, as one duplex for HTTP.
pub(crate) type Duplex = tokio::io::Join<RecvStream, SendStream>;

/// A connection a host accepted.
#[derive(Debug, Clone)]
pub struct Accepted {
    pub connection: Connection,
    /// The id the app proved in the handshake.
    pub app: EndpointId,
    /// The network address the handshake came from.
    pub addr: Option<IpAddr>,
}

/// Finishes the handshake of an incoming connection, within `within`. `None` if it fails or
/// takes longer: the attempt is dropped.
///
/// Take `incoming` from [`Endpoint::accept`] and call this in a task of its own, so that one
/// slow handshake doesn't hold up the next connection.
pub async fn accept(incoming: Incoming, within: Duration) -> Option<Accepted> {
    let addr = match incoming.remote_addr() {
        IncomingAddr::Ip(addr) => Some(addr.ip()),
        _ => None,
    };
    let connection = tokio::time::timeout(within, incoming).await.ok()?.ok()?;
    Some(Accepted {
        app: remote_id(&connection),
        connection,
        addr,
    })
}

/// True when the connection is over and the other side did not close it: nothing arrived for
/// too long (a phone that slept, a network that changed), it was reset, or this side closed
/// it, or the other side's QUIC stack gave up on it. False while it is open and when the
/// other side's program closed it, which is how a host refuses an app (§2.6).
pub fn lost(connection: &Connection) -> bool {
    is_lost(connection.close_reason().as_ref())
}

fn is_lost(reason: Option<&ConnectionError>) -> bool {
    !matches!(reason, None | Some(ConnectionError::ApplicationClosed(_)))
}

/// Closes a connection at once. Requests on it get no answer (§2.6).
pub fn close(connection: &Connection) {
    connection.close(VarInt::from_u32(0), b"");
}

#[cfg(test)]
mod lost_tests {
    use iroh::endpoint::{ApplicationClose, ConnectionError, VarInt};

    use super::is_lost;

    #[test]
    fn only_an_open_connection_and_the_other_programs_close_are_not_lost() {
        assert!(!is_lost(None));
        let refused = ConnectionError::ApplicationClosed(ApplicationClose {
            error_code: VarInt::from_u32(0),
            reason: bytes::Bytes::new(),
        });
        assert!(!is_lost(Some(&refused)));

        // A phone that slept, a peer that restarted, and this side closing.
        assert!(is_lost(Some(&ConnectionError::TimedOut)));
        assert!(is_lost(Some(&ConnectionError::Reset)));
        assert!(is_lost(Some(&ConnectionError::LocallyClosed)));
        assert!(is_lost(Some(&ConnectionError::VersionMismatch)));
    }
}
