// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Authentication for the `DistributedNeuromorphic` gRPC plane and for UDP
//! orchestrator discovery (AARNN_RUST-G03).
//!
//! The orchestrator and every node serve `DistributedNeuromorphic` on the
//! `--grpc-addr` listener. It carries `Join`, `Heartbeat`, `UpdateNetwork`
//! (load, replace, start and stop networks), `RunGAEvaluation`, the snapshot
//! exports and the spike streams. Before this module the reference profile
//! served all of it as plaintext with no authentication, so anyone who could
//! reach the port could take control of the cluster or read its weights.
//!
//! # Server policy
//!
//! [`ClusterAuthPolicy::from_env`] picks one mode when the listener starts:
//!
//! 1. **Mutual TLS.** `NM_GRPC_TLS_CERT`, `NM_GRPC_TLS_KEY` and
//!    `NM_GRPC_TLS_CA` configure a listener that requires a client
//!    certificate signed by the CA, so the transport authenticates every
//!    peer. The management and stable profiles use this.
//! 2. **Bearer not enforced (rollout).** Both the shared bearer below and
//!    `NM_INSECURE_TRUSTED_NETWORK=1` are set. Every caller is served, as in
//!    mode 4, while every client already attaches the bearer. A call without
//!    a valid bearer is logged once per caller address and method, so an
//!    operator can confirm that every process presents the bearer before
//!    removing the flag. This is phase 1 of a rolling upgrade: processes
//!    that predate this module do not attach the bearer, and a mixed
//!    cluster must keep working until all of them are replaced.
//! 3. **Shared bearer.** `NM_ORCHESTRATOR_BEARER_TOKEN` (or, failing that,
//!    `NM_MANAGEMENT_BEARER_TOKEN`) is set. Every RPC must carry
//!    `authorization: Bearer <token>`. Set the same value on the
//!    orchestrator, every node and every web UI or client. The web UI, the
//!    CLI, the runtime autoscaler and the sensory-ingress check already use
//!    this variable; nodes attach it through [`attach_cluster_bearer`].
//! 4. **Insecure trusted network.** `NM_INSECURE_TRUSTED_NETWORK=1` keeps the
//!    old open behaviour for an isolated lab network. Startup logs a warning.
//! 5. **Loopback only (the default).** With none of the above, only callers
//!    on the same host (`127.0.0.0/8`, `::1`) are served. Single-host
//!    development and the bundled run scripts keep working; a remote caller
//!    gets `UNAUTHENTICATED` with a message naming the settings above.
//!
//! # Discovery
//!
//! An orchestrator that holds the shared bearer also sends a signed beacon,
//! `NEUROMORPHIC_ORCHESTRATOR_SIGNED:v1:<unix secs>:<hmac>:<addr>`, where the
//! HMAC-SHA256 key is the bearer. Older workers ignore that prefix and keep
//! using the legacy unsigned beacon. A worker with no configured orchestrator
//! now joins only an orchestrator whose beacon verifies against its own
//! bearer, so a rogue host on the LAN cannot attract workers (or their
//! bearer token). See `discovery_admissible` in `distributed.rs`.

use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};
use tonic::Status;
use tonic::codegen::{Service, http};
use tonic::server::NamedService;

/// Shared cluster bearer token variable (primary).
pub const CLUSTER_BEARER_ENV: &str = "NM_ORCHESTRATOR_BEARER_TOKEN";
/// Fallback bearer variable, kept for the management profile.
pub const MANAGEMENT_BEARER_ENV: &str = "NM_MANAGEMENT_BEARER_TOKEN";
/// Explicit opt-out for an isolated, trusted lab network.
pub const INSECURE_TRUSTED_NETWORK_ENV: &str = "NM_INSECURE_TRUSTED_NETWORK";

/// Legacy, unsigned discovery beacon prefix.
pub const BEACON_PREFIX: &str = "NEUROMORPHIC_ORCHESTRATOR:";
/// Signed discovery beacon prefix. Deliberately not a prefix-match of
/// [`BEACON_PREFIX`], so workers that predate signing ignore it.
pub const SIGNED_BEACON_PREFIX: &str = "NEUROMORPHIC_ORCHESTRATOR_SIGNED:";
/// A signed beacon older or newer than this (seconds) is ignored.
pub const BEACON_MAX_SKEW_SECS: u64 = 300;

const BEACON_SIGNATURE_VERSION: &str = "v1";
const BEACON_SIGNATURE_CONTEXT: &str = "aarnn-discovery-v1";

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn normalise_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let token = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .unwrap_or(trimmed)
        .trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// The shared cluster bearer: `NM_ORCHESTRATOR_BEARER_TOKEN`, else
/// `NM_MANAGEMENT_BEARER_TOKEN`, without any `Bearer ` prefix.
pub fn cluster_bearer_token() -> Option<String> {
    #[cfg(test)]
    if let Some(token) = test_bearer::current() {
        return token;
    }
    [CLUSTER_BEARER_ENV, MANAGEMENT_BEARER_ENV]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find_map(|value| normalise_token(&value))
}

/// Whether `NM_INSECURE_TRUSTED_NETWORK` is enabled.
pub fn insecure_trusted_network() -> bool {
    env_flag(INSECURE_TRUSTED_NETWORK_ENV)
}

/// Unit-test stand-in for the bearer environment, so tests that exercise
/// the real client paths against a bearer-protected listener never mutate
/// the process environment. Attaching a bearer to a call against an
/// unwrapped test server changes nothing, so other tests are unaffected.
/// Only one test may hold an override at a time.
#[cfg(test)]
// The binary also compiles this module; only the library's tests use it.
#[allow(dead_code)]
pub(crate) mod test_bearer {
    use std::sync::RwLock;

    static OVERRIDE: RwLock<Option<Option<String>>> = RwLock::new(None);

    /// `Some(token)` while a test overrides the bearer (`Some(None)` means
    /// "no bearer", whatever the environment holds).
    pub(crate) fn current() -> Option<Option<String>> {
        OVERRIDE.read().map(|value| value.clone()).unwrap_or(None)
    }

    /// Overrides the client bearer until the guard is dropped.
    pub(crate) fn set(token: Option<&str>) -> Guard {
        if let Ok(mut value) = OVERRIDE.write() {
            *value = Some(token.map(str::to_owned));
        }
        Guard
    }

    pub(crate) struct Guard;

    impl Guard {
        /// Replaces the overriding token.
        pub(crate) fn replace(&self, token: Option<&str>) {
            if let Ok(mut value) = OVERRIDE.write() {
                *value = Some(token.map(str::to_owned));
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Ok(mut value) = OVERRIDE.write() {
                *value = None;
            }
        }
    }
}

/// Adds `authorization: Bearer <cluster token>` to an outbound request when
/// a cluster bearer is configured. Requests that already carry an
/// `authorization` header are left alone.
pub fn attach_cluster_bearer<T>(request: &mut tonic::Request<T>) -> Result<(), String> {
    if request.metadata().contains_key("authorization") {
        return Ok(());
    }
    let Some(token) = cluster_bearer_token() else {
        return Ok(());
    };
    let value = format!("Bearer {token}")
        .parse()
        .map_err(|error| format!("cluster bearer token is not valid metadata: {error}"))?;
    request.metadata_mut().insert("authorization", value);
    Ok(())
}

/// Wraps a message in a request carrying the cluster bearer, if any.
pub fn cluster_request<T>(message: T) -> tonic::Request<T> {
    let mut request = tonic::Request::new(message);
    // A token that cannot be encoded as metadata is left off; the server
    // then refuses the call, which is the correct fail-closed outcome.
    let _ = attach_cluster_bearer(&mut request);
    request
}

/// How the `DistributedNeuromorphic` listener authenticates callers.
#[derive(Clone, PartialEq, Eq)]
pub enum ClusterAuthMode {
    /// The listener requires client certificates; the transport
    /// authenticates every peer.
    MutualTls,
    /// A shared bearer is configured but `NM_INSECURE_TRUSTED_NETWORK=1`
    /// keeps the listener open during a rolling upgrade: every caller is
    /// served and calls without the bearer are logged.
    BearerNotEnforced(String),
    /// Every call must present the shared bearer.
    SharedBearer(String),
    /// `NM_INSECURE_TRUSTED_NETWORK=1`: every caller is served.
    InsecureTrustedNetwork,
    /// No credential configured: only same-host callers are served.
    LoopbackOnly,
}

impl std::fmt::Debug for ClusterAuthMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        formatter.write_str(match self {
            Self::MutualTls => "MutualTls",
            Self::BearerNotEnforced(_) => "BearerNotEnforced",
            Self::SharedBearer(_) => "SharedBearer",
            Self::InsecureTrustedNetwork => "InsecureTrustedNetwork",
            Self::LoopbackOnly => "LoopbackOnly",
        })
    }
}

/// Most distinct `(caller, method)` pairs a [`ClusterAuthPolicy`] logs in
/// [`ClusterAuthMode::BearerNotEnforced`]; later ones are only counted.
const UNAUTHENTICATED_LOG_LIMIT: usize = 256;

/// Server-side authentication policy for `DistributedNeuromorphic`.
#[derive(Clone, Debug)]
pub struct ClusterAuthPolicy {
    mode: ClusterAuthMode,
    /// Callers seen without a valid bearer while it is not enforced.
    unauthenticated: Arc<std::sync::Mutex<UnauthenticatedCallers>>,
}

#[derive(Debug, Default)]
struct UnauthenticatedCallers {
    logged: std::collections::HashSet<(Option<IpAddr>, String)>,
    calls: u64,
}

impl ClusterAuthPolicy {
    /// Resolves the policy from the environment. `mutual_tls` is true when
    /// the listener is served with a client-CA TLS configuration.
    pub fn from_env(mutual_tls: bool) -> Self {
        Self::from_parts(
            mutual_tls,
            cluster_bearer_token().as_deref(),
            insecure_trusted_network(),
        )
    }

    /// Builds a policy from explicit inputs, in precedence order: mutual
    /// TLS; a shared bearer, not enforced while the insecure flag is also
    /// set (a rolling upgrade); the shared bearer alone; the insecure flag
    /// alone; else loopback only.
    pub fn from_parts(mutual_tls: bool, bearer: Option<&str>, insecure: bool) -> Self {
        let mode = if mutual_tls {
            ClusterAuthMode::MutualTls
        } else if let Some(token) = bearer.and_then(normalise_token) {
            if insecure {
                ClusterAuthMode::BearerNotEnforced(token)
            } else {
                ClusterAuthMode::SharedBearer(token)
            }
        } else if insecure {
            ClusterAuthMode::InsecureTrustedNetwork
        } else {
            ClusterAuthMode::LoopbackOnly
        };
        Self {
            mode,
            unauthenticated: Arc::default(),
        }
    }

    pub fn mode(&self) -> &ClusterAuthMode {
        &self.mode
    }

    /// One line for the startup log. Never includes the token.
    pub fn describe(&self) -> &'static str {
        match self.mode {
            ClusterAuthMode::MutualTls => {
                "distributed gRPC: mutual TLS (client certificates signed by NM_GRPC_TLS_CA)"
            }
            ClusterAuthMode::BearerNotEnforced(_) => {
                "distributed gRPC: WARNING cluster bearer configured but NOT enforced because NM_INSECURE_TRUSTED_NETWORK=1 (rolling upgrade); calls without it are served and logged once per caller and method; unset NM_INSECURE_TRUSTED_NETWORK to enforce it"
            }
            ClusterAuthMode::SharedBearer(_) => {
                "distributed gRPC: shared bearer required on every call (NM_ORCHESTRATOR_BEARER_TOKEN)"
            }
            ClusterAuthMode::InsecureTrustedNetwork => {
                "distributed gRPC: WARNING NM_INSECURE_TRUSTED_NETWORK=1, any host that reaches this port can control the cluster"
            }
            ClusterAuthMode::LoopbackOnly => {
                "distributed gRPC: no cluster credential configured, serving same-host callers only; set NM_ORCHESTRATOR_BEARER_TOKEN on every orchestrator, node and web UI, configure mTLS, or set NM_INSECURE_TRUSTED_NETWORK=1 on an isolated lab network"
            }
        }
    }

    /// Decides one call from its `authorization` header and peer address.
    pub fn authorize(
        &self,
        authorization: Option<&str>,
        peer: Option<SocketAddr>,
    ) -> Result<(), Status> {
        match &self.mode {
            ClusterAuthMode::MutualTls
            | ClusterAuthMode::InsecureTrustedNetwork
            | ClusterAuthMode::BearerNotEnforced(_) => Ok(()),
            ClusterAuthMode::SharedBearer(expected) => {
                if bearer_matches(authorization, expected) {
                    Ok(())
                } else {
                    Err(Status::unauthenticated(
                        "a valid cluster bearer (NM_ORCHESTRATOR_BEARER_TOKEN) is required",
                    ))
                }
            }
            ClusterAuthMode::LoopbackOnly => {
                if peer.is_some_and(|peer| is_loopback(peer.ip())) {
                    Ok(())
                } else {
                    Err(Status::unauthenticated(
                        "this node accepts remote calls only with a cluster credential: set NM_ORCHESTRATOR_BEARER_TOKEN on every orchestrator, node and client, configure mTLS, or set NM_INSECURE_TRUSTED_NETWORK=1 on an isolated lab network",
                    ))
                }
            }
        }
    }

    /// In [`ClusterAuthMode::BearerNotEnforced`], whether this call would
    /// be refused once the bearer is enforced. Always false in other modes.
    pub fn would_refuse_when_enforced(&self, authorization: Option<&str>) -> bool {
        match &self.mode {
            ClusterAuthMode::BearerNotEnforced(expected) => {
                !bearer_matches(authorization, expected)
            }
            _ => false,
        }
    }

    /// Records a call served without a valid bearer while it is not
    /// enforced. Returns true when this `(caller, method)` pair is new and
    /// should be logged; the first [`UNAUTHENTICATED_LOG_LIMIT`] pairs are
    /// remembered, later ones only counted.
    fn note_unauthenticated(&self, peer: Option<IpAddr>, method: &str) -> (bool, u64) {
        let Ok(mut seen) = self.unauthenticated.lock() else {
            return (false, 0);
        };
        seen.calls = seen.calls.saturating_add(1);
        let calls = seen.calls;
        let key = (peer, method.to_owned());
        if seen.logged.len() >= UNAUTHENTICATED_LOG_LIMIT || seen.logged.contains(&key) {
            return (false, calls);
        }
        seen.logged.insert(key);
        (true, calls)
    }
}

fn bearer_matches(authorization: Option<&str>, expected: &str) -> bool {
    let supplied = authorization
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .unwrap_or_default();
    !supplied.is_empty() && constant_time_eq(supplied.as_bytes(), expected.as_bytes())
}

fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

fn peer_addr<B>(request: &http::Request<B>) -> Option<SocketAddr> {
    use tonic::transport::server::{TcpConnectInfo, TlsConnectInfo};
    request
        .extensions()
        .get::<TcpConnectInfo>()
        .and_then(TcpConnectInfo::remote_addr)
        .or_else(|| {
            request
                .extensions()
                .get::<TlsConnectInfo<TcpConnectInfo>>()
                .and_then(|info| info.get_ref().remote_addr())
        })
}

/// A tonic service wrapper that applies a [`ClusterAuthPolicy`] to every
/// call before the inner service sees it. It works at the HTTP layer, so
/// the generated `DistributedNeuromorphic` handlers stay unchanged, and a
/// refused call never reaches them.
#[derive(Clone)]
pub struct ClusterAuthService<S> {
    inner: S,
    policy: Arc<ClusterAuthPolicy>,
}

impl<S> ClusterAuthService<S> {
    pub fn new(inner: S, policy: Arc<ClusterAuthPolicy>) -> Self {
        Self { inner, policy }
    }
}

impl<S: NamedService> NamedService for ClusterAuthService<S> {
    const NAME: &'static str = S::NAME;
}

impl<S, B> Service<http::Request<B>> for ClusterAuthService<S>
where
    S: Service<
            http::Request<B>,
            Response = http::Response<tonic::body::Body>,
            Error = std::convert::Infallible,
        > + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    B: Send + 'static,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let authorization = request
            .headers()
            .get(http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok());
        let peer = peer_addr(&request);
        if let Err(status) = self.policy.authorize(authorization, peer) {
            return Box::pin(async move { Ok(status.into_http()) });
        }
        if self.policy.would_refuse_when_enforced(authorization) {
            let method = request.uri().path();
            let peer_ip = peer.map(|peer| peer.ip());
            if let (true, calls) = self.policy.note_unauthenticated(peer_ip, method) {
                nm_err!(
                    "[warn] distributed gRPC: {} from {} carried no valid cluster bearer; served only because NM_INSECURE_TRUSTED_NETWORK=1 and refused once it is removed ({} such call(s) so far)",
                    method,
                    peer_ip.map_or_else(|| "an unknown peer".to_owned(), |ip| ip.to_string()),
                    calls
                );
            }
        }
        // `poll_ready` readied `self.inner`; hand that instance the call and
        // keep a fresh clone for the next one (the tower clone-swap rule).
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        Box::pin(inner.call(request))
    }
}

/// HMAC-SHA256 (RFC 2104) built on the `sha2` dependency.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        key_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK];
    let mut outer_pad = [0x5cu8; BLOCK];
    for ((inner, outer), key) in inner_pad
        .iter_mut()
        .zip(outer_pad.iter_mut())
        .zip(key_block)
    {
        *inner ^= key;
        *outer ^= key;
    }
    let inner = Sha256::new()
        .chain_update(inner_pad)
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(outer_pad)
        .chain_update(inner)
        .finalize()
        .into()
}

fn beacon_signature(token: &str, unix_secs: u64, addr: &str) -> String {
    let message = format!("{BEACON_SIGNATURE_CONTEXT}\n{unix_secs}\n{addr}");
    hex::encode(hmac_sha256(token.as_bytes(), message.as_bytes()))
}

/// Seconds since the Unix epoch, or 0 if the clock is before it.
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn host_is_unspecified(addr: &str) -> bool {
    let without_scheme = addr.split_once("://").map(|(_, rest)| rest).unwrap_or(addr);
    let authority = without_scheme.split('/').next().unwrap_or_default();
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host)
    };
    host.is_empty() || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_unspecified())
}

/// Whether `addr` names a concrete host that a signed beacon may carry.
pub fn beacon_addr_is_signable(addr: &str) -> bool {
    let addr = addr.trim();
    !addr.is_empty() && !host_is_unspecified(addr)
}

/// Builds a signed beacon for `addr`. Returns `None` when `addr` has an
/// unspecified host (`0.0.0.0`, `::`): receivers would have to substitute
/// the UDP source address, which an attacker can replay from elsewhere, so
/// a signed beacon must name a concrete address (set `NM_ADVERTISE_ADDR`).
pub fn signed_beacon(addr: &str, token: &str, unix_secs: u64) -> Option<String> {
    let addr = addr.trim();
    if !beacon_addr_is_signable(addr) {
        return None;
    }
    let signature = beacon_signature(token, unix_secs, addr);
    Some(format!(
        "{SIGNED_BEACON_PREFIX}{BEACON_SIGNATURE_VERSION}:{unix_secs}:{signature}:{addr}"
    ))
}

/// An orchestrator address heard on UDP discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredOrchestrator {
    /// `http(s)://host:port` endpoint.
    pub endpoint: String,
    /// True when the beacon verified against this worker's cluster bearer.
    pub authenticated: bool,
}

fn endpoint_for(addr: &str) -> String {
    if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.to_owned()
    } else {
        format!("http://{addr}")
    }
}

/// Parses one discovery datagram.
///
/// - A legacy beacon yields an unauthenticated address. An unspecified
///   host (`0.0.0.0`) is replaced with the UDP source address, as before.
/// - A signed beacon yields an authenticated address only when `token` is
///   set, the signature matches and the timestamp is within
///   [`BEACON_MAX_SKEW_SECS`] of `now_secs`. Any other signed beacon,
///   and any unrecognised datagram, yields `None`.
pub fn parse_discovery_beacon(
    datagram: &str,
    source: IpAddr,
    token: Option<&str>,
    now_secs: u64,
) -> Option<DiscoveredOrchestrator> {
    let datagram = datagram.trim();
    if let Some(signed) = datagram.strip_prefix(SIGNED_BEACON_PREFIX) {
        let token = token?;
        let mut fields = signed.splitn(4, ':');
        let version = fields.next()?;
        let unix_secs = fields.next()?.parse::<u64>().ok()?;
        let signature = fields.next()?;
        let addr = fields.next()?.trim();
        if version != BEACON_SIGNATURE_VERSION
            || addr.is_empty()
            || host_is_unspecified(addr)
            || now_secs.abs_diff(unix_secs) > BEACON_MAX_SKEW_SECS
        {
            return None;
        }
        let expected = beacon_signature(token, unix_secs, addr);
        if !constant_time_eq(
            signature.to_ascii_lowercase().as_bytes(),
            expected.as_bytes(),
        ) {
            return None;
        }
        return Some(DiscoveredOrchestrator {
            endpoint: endpoint_for(addr),
            authenticated: true,
        });
    }
    let addr = datagram.strip_prefix(BEACON_PREFIX)?.trim();
    if addr.is_empty() {
        return None;
    }
    let addr = if addr.starts_with("0.0.0.0") {
        addr.replacen("0.0.0.0", &source.to_string(), 1)
    } else {
        addr.to_owned()
    };
    Some(DiscoveredOrchestrator {
        endpoint: endpoint_for(&addr),
        authenticated: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231_vectors() {
        // RFC 4231 test case 2.
        assert_eq!(
            hex::encode(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 4231 test case 6: a key longer than the block size.
        assert_eq!(
            hex::encode(hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn policy_precedence_is_mtls_then_bearer_then_insecure_then_loopback() {
        assert_eq!(
            ClusterAuthPolicy::from_parts(true, Some("t"), true).mode(),
            &ClusterAuthMode::MutualTls
        );
        assert_eq!(
            ClusterAuthPolicy::from_parts(false, Some("Bearer t"), false).mode(),
            &ClusterAuthMode::SharedBearer("t".to_owned())
        );
        // Both set: the rolling-upgrade mode, which does not enforce.
        assert_eq!(
            ClusterAuthPolicy::from_parts(false, Some("Bearer t"), true).mode(),
            &ClusterAuthMode::BearerNotEnforced("t".to_owned())
        );
        assert_eq!(
            ClusterAuthPolicy::from_parts(false, Some("  "), true).mode(),
            &ClusterAuthMode::InsecureTrustedNetwork
        );
        assert_eq!(
            ClusterAuthPolicy::from_parts(false, None, false).mode(),
            &ClusterAuthMode::LoopbackOnly
        );
        for insecure in [false, true] {
            let policy = ClusterAuthPolicy::from_parts(false, Some("s3cret"), insecure);
            let debug = format!("{policy:?}");
            assert!(!debug.contains("s3cret"), "the token must never be printed");
            assert!(!policy.describe().contains("s3cret"));
        }
    }

    #[test]
    fn bearer_not_enforced_serves_everyone_and_counts_missing_bearers() {
        let policy = ClusterAuthPolicy::from_parts(false, Some("cluster-token"), true);
        let remote: SocketAddr = "10.0.0.7:41000".parse().unwrap();
        for header in [None, Some("Bearer other"), Some("Bearer cluster-token")] {
            assert!(policy.authorize(header, Some(remote)).is_ok());
            assert!(policy.authorize(header, None).is_ok());
        }
        // Only calls that enforcement would refuse are reported.
        assert!(policy.would_refuse_when_enforced(None));
        assert!(policy.would_refuse_when_enforced(Some("Bearer other")));
        assert!(!policy.would_refuse_when_enforced(Some("Bearer cluster-token")));
        let enforced = ClusterAuthPolicy::from_parts(false, Some("cluster-token"), false);
        assert!(!enforced.would_refuse_when_enforced(None));

        // Each caller and method is logged once; every call is counted.
        let ip = Some(remote.ip());
        assert_eq!(policy.note_unauthenticated(ip, "/m/Join"), (true, 1));
        assert_eq!(policy.note_unauthenticated(ip, "/m/Join"), (false, 2));
        assert_eq!(policy.note_unauthenticated(ip, "/m/Heartbeat"), (true, 3));
        assert_eq!(policy.note_unauthenticated(None, "/m/Join"), (true, 4));
        // Clones share the record (tonic clones the service per connection).
        assert_eq!(policy.clone().unauthenticated.lock().unwrap().calls, 4);
        for index in 0..(UNAUTHENTICATED_LOG_LIMIT + 10) {
            policy.note_unauthenticated(ip, &format!("/m/{index}"));
        }
        let seen = policy.unauthenticated.lock().unwrap();
        assert_eq!(seen.logged.len(), UNAUTHENTICATED_LOG_LIMIT);
    }

    #[test]
    fn shared_bearer_refuses_missing_and_wrong_tokens() {
        let policy = ClusterAuthPolicy::from_parts(false, Some("cluster-token"), false);
        let remote: SocketAddr = "10.0.0.7:41000".parse().unwrap();
        let local: SocketAddr = "127.0.0.1:41000".parse().unwrap();
        for header in [
            None,
            Some("Bearer other"),
            Some("cluster-token"),
            Some("Bearer "),
        ] {
            for peer in [Some(remote), Some(local), None] {
                let status = policy.authorize(header, peer).unwrap_err();
                assert_eq!(status.code(), tonic::Code::Unauthenticated);
            }
        }
        assert!(
            policy
                .authorize(Some("Bearer cluster-token"), Some(remote))
                .is_ok()
        );
    }

    #[test]
    fn default_policy_serves_only_loopback_peers() {
        let policy = ClusterAuthPolicy::from_parts(false, None, false);
        for peer in [
            "127.0.0.1:1",
            "127.8.9.10:1",
            "[::1]:1",
            "[::ffff:127.0.0.1]:1",
        ] {
            assert!(policy.authorize(None, peer.parse().ok()).is_ok(), "{peer}");
        }
        for peer in ["10.0.0.7:1", "192.168.1.65:1", "[fe80::1]:1", "0.0.0.0:1"] {
            let status = policy.authorize(None, peer.parse().ok()).unwrap_err();
            assert_eq!(status.code(), tonic::Code::Unauthenticated, "{peer}");
        }
        // No connection info at all is not a loopback peer.
        assert!(policy.authorize(None, None).is_err());

        let insecure = ClusterAuthPolicy::from_parts(false, None, true);
        assert!(insecure.authorize(None, "10.0.0.7:1".parse().ok()).is_ok());
    }

    #[test]
    fn signed_beacons_verify_and_unsigned_ones_stay_unauthenticated() {
        let now = 1_800_000_000;
        let source: IpAddr = "192.168.1.65".parse().unwrap();
        let beacon = signed_beacon("192.168.1.65:50051", "cluster-token", now).unwrap();
        assert!(
            !beacon.starts_with(BEACON_PREFIX),
            "older workers must ignore it"
        );
        assert_eq!(
            parse_discovery_beacon(&beacon, source, Some("cluster-token"), now + 10),
            Some(DiscoveredOrchestrator {
                endpoint: "http://192.168.1.65:50051".to_owned(),
                authenticated: true,
            })
        );
        // Wrong key, no key, stale or future timestamp, or a tampered
        // address: ignored.
        assert_eq!(
            parse_discovery_beacon(&beacon, source, Some("other"), now),
            None
        );
        assert_eq!(parse_discovery_beacon(&beacon, source, None, now), None);
        assert_eq!(
            parse_discovery_beacon(&beacon, source, Some("cluster-token"), now + 301),
            None
        );
        assert_eq!(
            parse_discovery_beacon(&beacon, source, Some("cluster-token"), now - 301),
            None
        );
        let tampered = beacon.replace("192.168.1.65:50051", "203.0.113.9:50051");
        assert_eq!(
            parse_discovery_beacon(&tampered, source, Some("cluster-token"), now),
            None
        );

        // Signed beacons never name an unspecified host.
        assert_eq!(signed_beacon("0.0.0.0:50051", "cluster-token", now), None);
        assert_eq!(
            signed_beacon("http://[::]:50051", "cluster-token", now),
            None
        );

        let legacy = format!("{BEACON_PREFIX}0.0.0.0:50051");
        assert_eq!(
            parse_discovery_beacon(&legacy, source, Some("cluster-token"), now),
            Some(DiscoveredOrchestrator {
                endpoint: "http://192.168.1.65:50051".to_owned(),
                authenticated: false,
            })
        );
        assert_eq!(parse_discovery_beacon("hello", source, None, now), None);
    }
}
