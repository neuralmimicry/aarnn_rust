#![recursion_limit = "2048"]
// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

#[path = "web_ui/mirror_activity.rs"]
mod mirror_activity;
use mirror_activity::{MirrorActivity, MirrorStatus};
#[path = "web_ui/mirror_peers.rs"]
mod mirror_peers;
use mirror_peers::MirrorPeers;
#[path = "web_ui/agentic.rs"]
mod agentic;
#[path = "web_ui/single_flight.rs"]
mod single_flight;
use single_flight::SingleFlightCache;
#[path = "web_ui/neuro_explorer.rs"]
mod neuro_explorer;
#[path = "web_ui/neuro_explorer_phase2.rs"]
mod neuro_explorer_phase2;

use aarnn_rust::auth_store::{
    FileOidcPendingStore, FileSessionStore, OidcPendingRecord, SessionIdentityRecord, SessionRecord,
};
use aarnn_rust::central_auth::{
    CentralApiError, CentralAuthClient, CentralLoginResponse, CentralSessionResponse,
    CentralTokenActionResponse, CentralTokenClient, CentralTokenLedgerResponse,
    CentralTokenSnapshot,
};
use aarnn_rust::config::NetworkConfig;
use aarnn_rust::deployment::{default_infrastructure_roots, detect_infrastructure};
use aarnn_rust::deterministic::{BrainId, LeaseTerm};
use aarnn_rust::distributed::EXTERNAL_SENSORY_LAYER_INDEX;
use aarnn_rust::distributed::proto::{
    ClusterNetworkSnapshotRequest, ConfigUpdate, ControlUpdate, DisplayProjectionRequest,
    NetworkActivityRequest, NetworkActivityResponse, NetworkSnapshotRequest,
    NetworkSnapshotResponse, NetworkUpdateRequest, SensoryInputFrame, SpikeBatch, StatusRequest,
    control_update, distributed_neuromorphic_client::DistributedNeuromorphicClient,
    network_update_request,
};
use aarnn_rust::engine::{EngineSpec, NeuronCapExceeded, RunnerEngine};
use aarnn_rust::fpv_render_jobs::{self as fpv_jobs, FpvRenderError, FpvRenderRequest};
use aarnn_rust::management::{
    Capability as ManagementCapability, ManagementError, MutationContext, Operation, OperationKind,
    OperationState, PersistedAuthorityError, PersistedManagementOrchestrator, Policy, Principal,
};
use aarnn_rust::migration_operation::{
    MIGRATION_OPERATION_SCHEMA_VERSION, MigrationJournal, MigrationOperation, MigrationRequest,
    MigrationTransition, PersistedMigrationJournal,
};
use aarnn_rust::morphology_contract::{AxisAlignedBox, DisplayMode, DisplaySnapshot, Vec3};
use aarnn_rust::nmchain::{
    NmChainAccountSnapshot, NmChainClient, NmChainIdentityUpsertRequest, NmChainLedgerResponse,
    NmChainLoginObservedRequest, NmChainTokenMutationRequest,
};
use aarnn_rust::peripheral::{
    ChannelKind, Direction, MAX_PERIPHERAL_SESSION_TTL_SECS, PeripheralSessionRegistry,
};
use aarnn_rust::runner::{
    decode_snapshot_metadata_with_profile_backfill, decode_snapshot_with_profile_backfill,
};
use aarnn_rust::runtime::{
    RuntimeConfig, RuntimeManager, WorkspaceDisplayProjectionBusy, WorkspaceLimits,
};
use aarnn_rust::runtime_api::{
    WorkspaceAerInjectRequest, WorkspaceControlAction, WorkspaceControlRequest,
    WorkspaceCreateRequest, WorkspaceImportRequest, WorkspacePeripheralGrantRequest,
};
use aarnn_rust::service_access::{
    ResolvedServiceAccess, SERVICE_ACCESS_CONTROL, SERVICE_ACCESS_OBSERVE, SERVICE_ACCESS_REQUEST,
    SERVICE_ACCESS_USE, ServiceAccessMap, normalise_groups, resolve_service_access,
    visible_service_keys,
};
use aarnn_rust::shared_fs::{acquire_lease_with_timeout, write_json_pretty};
use aarnn_rust::spike_io::encoding::TemporalEncodingContext;
use aarnn_rust::spike_io::profiles::{SpikeIoConfig, encode_network_inputs_with};
use aarnn_rust::spike_io::transport::{
    decode_hex_payload as decode_spike_hex_payload, encode_exchange, spikes_from_transport,
};
use aarnn_rust::tenancy::{
    Entitlement, EntitlementClient, QuotaDecision, TenantUsage, check_create, check_device_grant,
    check_start, neuron_cap,
};
use anyhow::Context;
use argon2::password_hash::rand_core::OsRng;
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Form, Path, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use axum_extra::extract::cookie::{Cookie, CookieJar};
use clap::Parser;
use futures_util::StreamExt;
use openidconnect::{
    AccessToken, AdditionalClaims, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    EndpointMaybeSet, EndpointNotSet, EndpointSet, IdToken, IdTokenClaims, IssuerUrl, Nonce,
    NonceVerifier, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope,
    TokenResponse,
    core::{
        CoreAuthenticationFlow, CoreClient, CoreGenderClaim, CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm, CoreProviderMetadata, CoreUserInfoClaims,
    },
    reqwest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::sync::{RwLock, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tonic::Request;

use aarnn_rust::runtime_api::{AutoscalerReport, WorkspaceDistributionEntry, WorkspaceSummary};

type OidcClient = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

fn grpc_max_message_bytes() -> usize {
    const DEFAULT: usize = 512 * 1024 * 1024;
    const MIN: usize = 4 * 1024 * 1024;
    std::env::var("NM_GRPC_MAX_MESSAGE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v >= MIN)
        .unwrap_or(DEFAULT)
}

/// Request body limits by route class. Every `/api` route takes the small
/// default; routes that carry AER frames, LLM text or FPV scenes take the
/// data limit; only the routes that upload a network or snapshot keep the
/// gRPC message bound ([`upload_body_limit`]), since that is where the
/// payload goes next.
const DEFAULT_API_BODY_LIMIT_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_DATA_BODY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const MIN_BODY_LIMIT_BYTES: usize = 64 * 1024;

/// The most `/api/aer/stream` reads before the caller is authorised for a
/// brain: the first frame, when the query does not name the network.
const AER_STREAM_PREAUTH_BYTES: usize = 1024 * 1024;

fn body_limit_from_env(key: &str, default: usize) -> usize {
    env_opt(key)
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value >= MIN_BODY_LIMIT_BYTES)
        .unwrap_or(default)
}

/// Default for `/api` routes (`NM_WEB_UI_BODY_LIMIT_BYTES`, 2 MiB).
fn api_body_limit() -> usize {
    body_limit_from_env("NM_WEB_UI_BODY_LIMIT_BYTES", DEFAULT_API_BODY_LIMIT_BYTES)
}

/// AER inject and stream, LLM mirror and FPV job routes
/// (`NM_WEB_UI_DATA_BODY_LIMIT_BYTES`, 64 MiB).
fn data_body_limit() -> usize {
    body_limit_from_env(
        "NM_WEB_UI_DATA_BODY_LIMIT_BYTES",
        DEFAULT_DATA_BODY_LIMIT_BYTES,
    )
}

/// Network and snapshot uploads (`NM_GRPC_MAX_MESSAGE_BYTES`, 512 MiB).
fn upload_body_limit() -> usize {
    grpc_max_message_bytes()
}

fn payload_too_large(message: impl ToString) -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        Json(json!({ "error": message.to_string() })),
    )
        .into_response()
}

fn env_duration_ms(key: &str, default: Duration) -> Duration {
    env_opt(key)
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_millis)
        .filter(|duration| !duration.is_zero())
        .unwrap_or(default)
}

/// Bound on opening a connection to an orchestrator or worker. Shares
/// `NM_ORCHESTRATOR_CONNECT_TIMEOUT_MS` with worker nodes and the desktop UI.
fn cluster_grpc_connect_timeout() -> Duration {
    env_duration_ms("NM_ORCHESTRATOR_CONNECT_TIMEOUT_MS", Duration::from_secs(5))
}

/// Default bound on one cluster gRPC call (`NM_WEB_UI_CLUSTER_RPC_TIMEOUT_MS`,
/// default 120 s): long enough for a unary cluster snapshot, short enough
/// that a hung orchestrator cannot hold an HTTP handler forever. A request
/// that sets a shorter `grpc-timeout` keeps it; tonic applies the shorter.
fn cluster_grpc_request_timeout() -> Duration {
    env_duration_ms("NM_WEB_UI_CLUSTER_RPC_TIMEOUT_MS", Duration::from_secs(120))
}

/// Endpoint for web UI -> cluster calls: the shared certificate policy, a
/// connect bound, and optionally a request bound for every call on it.
fn cluster_grpc_endpoint(
    addr: &str,
    request_timeout: Option<Duration>,
) -> Result<tonic::transport::Endpoint, String> {
    let endpoint = aarnn_rust::management::grpc_client_endpoint(addr)?
        .connect_timeout(cluster_grpc_connect_timeout());
    Ok(match request_timeout {
        Some(timeout) => endpoint.timeout(timeout),
        None => endpoint,
    })
}

async fn connect_cluster_endpoint(
    endpoint: tonic::transport::Endpoint,
) -> Result<DistributedNeuromorphicClient<tonic::transport::Channel>, String> {
    let grpc_max_msg_bytes = grpc_max_message_bytes();
    let client = DistributedNeuromorphicClient::connect(endpoint)
        .await
        .map_err(|error| error.to_string())?;
    Ok(aarnn_rust::distributed::with_grpc_compression(
        client
            .max_decoding_message_size(grpc_max_msg_bytes)
            .max_encoding_message_size(grpc_max_msg_bytes),
        aarnn_rust::distributed::grpc_client_compression(),
    ))
}

/// Client for ordinary cluster calls: bounded connect and a bounded request
/// (see `cluster_grpc_request_timeout`).
async fn connect_cluster_client(
    addr: String,
) -> Result<DistributedNeuromorphicClient<tonic::transport::Channel>, String> {
    connect_cluster_endpoint(cluster_grpc_endpoint(
        &addr,
        Some(cluster_grpc_request_timeout()),
    )?)
    .await
}

/// Client for paths that stream a network snapshot: bounded connect but no
/// channel-wide request bound, so each call keeps its own `grpc-timeout`
/// (`fetch_streamed_network_snapshot` sets 6 h; the display projection read
/// on the same client sets 60 s).
async fn connect_cluster_stream_client(
    addr: String,
) -> Result<DistributedNeuromorphicClient<tonic::transport::Channel>, String> {
    connect_cluster_endpoint(cluster_grpc_endpoint(&addr, None)?).await
}

async fn fetch_streamed_network_snapshot(
    client: &mut DistributedNeuromorphicClient<tonic::transport::Channel>,
    mut request: Request<NetworkSnapshotRequest>,
) -> Result<NetworkSnapshotResponse, String> {
    request.set_timeout(Duration::from_secs(6 * 60 * 60));
    let response = client
        .stream_network_snapshot(request)
        .await
        .map_err(|error| error.to_string())?;
    aarnn_rust::snapshot_transfer::collect_snapshot_stream(response.into_inner()).await
}

/// A cluster request carrying the shared cluster bearer
/// (`NM_ORCHESTRATOR_BEARER_TOKEN`, else `NM_MANAGEMENT_BEARER_TOKEN`), which
/// the orchestrator and nodes require from remote callers.
fn authenticated_grpc_request<T>(message: T) -> Request<T> {
    let mut request = Request::new(message);
    if let Some(token) = aarnn_rust::cluster_auth::cluster_bearer_token() {
        attach_grpc_bearer(&mut request, &token);
    }
    request
}

fn attach_grpc_bearer<T>(request: &mut Request<T>, token: &str) {
    if let Ok(value) = format!("Bearer {token}").parse() {
        request.metadata_mut().insert("authorization", value);
    }
}

fn grpc_status_to_http(status: &tonic::Status) -> StatusCode {
    match status.code() {
        tonic::Code::InvalidArgument => StatusCode::BAD_REQUEST,
        tonic::Code::NotFound => StatusCode::NOT_FOUND,
        tonic::Code::PermissionDenied => StatusCode::FORBIDDEN,
        tonic::Code::FailedPrecondition => StatusCode::CONFLICT,
        tonic::Code::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[derive(Parser, Debug)]
#[command(author, version, about = "AARNN web UI server", long_about = None)]
struct Args {
    /// Listen address for the web UI server.
    #[arg(long, default_value = "0.0.0.0:8080")]
    listen: String,

    /// Default orchestrator address (e.g., http://host:50051).
    #[arg(long)]
    orchestrator: Option<String>,

    /// Bearer token forwarded to the configured remote orchestrator gRPC endpoint.
    /// Falls back to NM_ORCHESTRATOR_BEARER_TOKEN.
    #[arg(long)]
    orchestrator_bearer_token: Option<String>,

    /// Further orchestrators a caller may select with `addr` on the cluster
    /// routes, comma-separated (`host:port` or `http(s)://host:port`).
    /// `--orchestrator` is always allowed. Falls back to
    /// NM_WEB_UI_ALLOWED_ORCHESTRATORS. Any other `addr` is refused with 403
    /// before the gateway dials it, so the orchestrator bearer token never
    /// leaves the configured cluster.
    #[arg(long, value_delimiter = ',')]
    allowed_orchestrators: Vec<String>,

    /// Network/brain ID to select when the control surface and simulator open.
    #[arg(long)]
    default_network: Option<String>,

    /// Optional node ID to select when the control surface opens.
    #[arg(long)]
    default_node: Option<String>,

    /// Run only the persistent FPV frame worker against NM_FPV_JOB_ROOT.
    #[arg(long, default_value_t = false)]
    fpv_workers_only: bool,

    /// Keep this HTTP gateway from also claiming FPV frames (dedicated workers can be deployed separately).
    #[arg(long, default_value_t = false)]
    disable_fpv_workers: bool,

    /// Auth mode: none, local, oidc. `none` gives every caller aarnn:control,
    /// so it is refused on a non-loopback `--listen` unless
    /// `--insecure-allow-unauthenticated` is also given.
    #[arg(long, default_value = "none")]
    auth_mode: String,

    /// Let `--auth-mode none` listen beyond loopback. Local development and
    /// lab networks only; also NM_WEB_UI_INSECURE_ALLOW_UNAUTHENTICATED=1.
    #[arg(long, default_value_t = false)]
    insecure_allow_unauthenticated: bool,

    /// User database file path.
    #[arg(long, default_value = "data/users.json")]
    users_file: String,

    /// Root directory for persistent runtime workspace sandboxes.
    #[arg(long, default_value = "data/runtime")]
    runtime_root: String,

    /// Scheduler tick interval for background workspace stepping.
    #[arg(long, default_value_t = 25)]
    runtime_tick_ms: u64,

    /// Local worker limit for parallel workspace execution (0 = auto).
    #[arg(long, default_value_t = 0)]
    runtime_workers: usize,

    /// Workspace autosave cadence in scheduler steps.
    #[arg(long, default_value_t = 50)]
    runtime_autosave_steps: u64,

    /// Allow local signup via the web UI (auth_mode=local).
    #[arg(long, default_value_t = false)]
    allow_signup: bool,

    /// Session TTL in seconds.
    #[arg(long, default_value_t = 86400)]
    session_ttl_secs: u64,

    /// Mark browser session cookies Secure (required behind HTTPS ingress).
    #[arg(long, default_value_t = false)]
    session_cookie_secure: bool,

    /// Bootstrap local user (auth_mode=local).
    #[arg(long)]
    local_user: Option<String>,

    /// Bootstrap local password (auth_mode=local).
    #[arg(long)]
    local_pass: Option<String>,

    /// OIDC issuer URL (auth_mode=oidc).
    #[arg(long)]
    oidc_issuer: Option<String>,

    /// OIDC client ID (auth_mode=oidc).
    #[arg(long)]
    oidc_client_id: Option<String>,

    /// OIDC client secret (auth_mode=oidc).
    #[arg(long)]
    oidc_client_secret: Option<String>,

    /// OIDC redirect URL (auth_mode=oidc).
    #[arg(long)]
    oidc_redirect_url: Option<String>,

    /// Optional nmchain API base URL for shared token accounting.
    #[arg(long)]
    nmchain_api_base: Option<String>,

    /// nmchain application id presented in audit records.
    #[arg(long)]
    nmchain_app_id: Option<String>,

    /// Bearer token used for nmchain API access.
    #[arg(long)]
    nmchain_api_token: Option<String>,

    /// nmchain HTTP timeout in seconds.
    #[arg(long, default_value_t = 10)]
    nmchain_timeout_secs: u64,

    /// Optional shared auth/session API base URL.
    #[arg(long)]
    central_auth_api_base: Option<String>,

    /// Shared auth/session HTTP timeout in seconds.
    #[arg(long, default_value_t = 10)]
    central_auth_timeout_secs: u64,

    /// Seconds an authenticated bearer session answer from the shared auth
    /// service is reused before it is checked again. Revocations take effect
    /// within this window; 0 checks every request.
    #[arg(long, default_value_t = 30)]
    central_auth_cache_ttl_secs: u64,

    /// Milliseconds after a mirrored LLM exchange during which embodied
    /// simulation input for the same network is deferred (HTTP 202), so the
    /// brain's response to the exchange is not mixed with robot senses.
    /// 0 never defers.
    #[arg(long, default_value_t = 3_000)]
    simulation_mirror_hold_ms: u64,

    /// Serve this gateway's own mirror state to peer gateways on the internal
    /// `GET /internal/llm-mirror/activity` route (outside `/api`, no user
    /// auth; the payload is timing only). Off by default, and the route is
    /// then not served. Enable it only on a process with no public ingress,
    /// such as the cluster-internal control API that Gail mirrors through.
    /// Falls back to AARNN_EXPORT_MIRROR_ACTIVITY.
    #[arg(long, default_value_t = false)]
    export_mirror_activity: bool,

    /// Peer gateways, comma-separated base URLs (`http://host:port`), whose
    /// mirrored LLM exchanges also defer simulation input on this gateway
    /// and appear in `/api/activity`. Each peer must run with
    /// `--export-mirror-activity`. An unreadable peer fails open (no
    /// deferral). Falls back to AARNN_MIRROR_ACTIVITY_PEERS.
    #[arg(long, value_delimiter = ',')]
    mirror_activity_peers: Vec<String>,

    /// Optional shared billing API base URL for token accounting.
    #[arg(long)]
    billing_api_base: Option<String>,

    /// Shared billing HTTP timeout in seconds.
    #[arg(long, default_value_t = 10)]
    billing_timeout_secs: u64,

    /// Shared commercial login URL used for cross-product SSO.
    #[arg(long)]
    shared_login_url: Option<String>,

    /// Shared commercial token vault URL.
    #[arg(long)]
    token_vault_url: Option<String>,

    /// Shared commercial billing dashboard URL.
    #[arg(long)]
    billing_dashboard_url: Option<String>,

    /// Shared commercial admin billing dashboard URL.
    #[arg(long)]
    billing_admin_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthMode {
    None,
    Local,
    Oidc,
}

impl AuthMode {
    /// `None` for an unrecognised mode, which used to fall back to `none`
    /// (no auth) silently.
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(AuthMode::None),
            "local" => Some(AuthMode::Local),
            "oidc" => Some(AuthMode::Oidc),
            _ => None,
        }
    }
    fn as_str(&self) -> &'static str {
        match self {
            AuthMode::None => "none",
            AuthMode::Local => "local",
            AuthMode::Oidc => "oidc",
        }
    }
}

/// Orchestrator endpoints the gateway may dial for a caller
/// (AARNN_RUST-G02).
///
/// The cluster routes (`/api/status`, `/api/snapshot`, `/api/export`,
/// `/api/activity`, `/api/cluster_snapshot`, `/api/update_network`,
/// `/api/control_network` and the AER routes) take an optional `addr` so
/// the browser can switch between orchestrators. Every outbound call
/// carries the orchestrator bearer token, so a free-form `addr` let any
/// caller make this server dial an arbitrary host and hand it that
/// credential. A requested `addr` must now name the default orchestrator
/// (`--orchestrator`) or one listed in `--allowed-orchestrators`.
///
/// Worker nodes are never caller-chosen. Network-scoped routes dial only
/// the node addresses an allowed orchestrator reports in `GetSystemStatus`
/// (`resolve_network_addrs`), so discovery extends the set only through a
/// trusted orchestrator.
#[derive(Clone, Debug, Default)]
struct ClusterTargetPolicy {
    default_target: Option<String>,
    allowed: BTreeSet<String>,
}

impl ClusterTargetPolicy {
    /// Builds the policy from the default orchestrator and any further
    /// allowed orchestrators. Blank entries are ignored; malformed ones are
    /// a startup error rather than a silently narrower list.
    fn new<'a>(
        default_target: Option<&str>,
        allowed: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, String> {
        let default_target = default_target
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(canonical_cluster_target)
            .transpose()?;
        let mut targets = BTreeSet::new();
        if let Some(target) = &default_target {
            targets.insert(target.clone());
        }
        for raw in allowed {
            let raw = raw.trim();
            if !raw.is_empty() {
                targets.insert(canonical_cluster_target(raw)?);
            }
        }
        Ok(Self {
            default_target,
            allowed: targets,
        })
    }

    fn default_target(&self) -> Option<&str> {
        self.default_target.as_deref()
    }

    /// Resolves the orchestrator a cluster route may dial. No `addr` means
    /// the default orchestrator. A requested `addr` must canonicalise to an
    /// allowed target; otherwise the caller gets 403 and nothing is dialled.
    fn resolve(&self, requested: Option<&str>) -> Result<String, ApiError> {
        let Some(raw) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
            return self.default_target.clone().ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "missing orchestrator address" })),
                )
            });
        };
        let target = canonical_cluster_target(raw).map_err(|details| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid orchestrator address", "details": details })),
            )
        })?;
        if self.allowed.contains(&target) {
            Ok(target)
        } else {
            Err((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "orchestrator_not_allowed",
                    "details": "addr must name an orchestrator configured with --orchestrator or --allowed-orchestrators",
                })),
            ))
        }
    }
}

/// Canonical `scheme://host:port` form used to compare orchestrator
/// addresses. A bare `host:port` means `http://`. Only `http` and `https`
/// are accepted, and an address may not carry credentials, a path or a
/// query, so two spellings of one endpoint compare equal and nothing else
/// can slip through the comparison.
fn canonical_cluster_target(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let uri = normalized
        .parse::<axum::http::Uri>()
        .map_err(|error| format!("'{raw}' is not a valid address: {error}"))?;
    let scheme = uri
        .scheme_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| format!("'{raw}' has no scheme"))?;
    if scheme != "http" && scheme != "https" {
        return Err(format!("'{raw}' must use http or https"));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| format!("'{raw}' has no host"))?;
    if authority.as_str().contains('@') {
        return Err(format!("'{raw}' must not carry credentials"));
    }
    if authority.host().is_empty() {
        return Err(format!("'{raw}' has no host"));
    }
    if !matches!(uri.path(), "" | "/") || uri.query().is_some() {
        return Err(format!("'{raw}' must not include a path or query"));
    }
    Ok(format!(
        "{scheme}://{}",
        authority.as_str().to_ascii_lowercase()
    ))
}

/// Peers whose `x-nm-runtime-user` header is believed in `--auth-mode none`
/// (AARNN_RUST-G04).
///
/// In `none` mode there is no session, and the header used to pick the
/// identity for every caller, so anyone who could reach the listener could
/// act as any workspace owner. The header is now honoured only from these
/// peers: by default the loopback addresses, so a browser or desktop UI on
/// the same machine keeps its workspace namespace. A reverse proxy that sets
/// (and strips client copies of) the header is listed with
/// `NM_WEB_UI_TRUSTED_PROXIES` (comma-separated IPs or CIDRs; `none`
/// trusts no peer). Other callers get `NM_WEB_UI_DEFAULT_RUNTIME_USER`, or
/// `anonymous`. Authenticated modes never read the header.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TrustedProxies(Vec<(IpAddr, u8)>);

impl TrustedProxies {
    fn loopback() -> Self {
        Self(vec![
            (IpAddr::from([127, 0, 0, 0]), 8),
            (IpAddr::from(std::net::Ipv6Addr::LOCALHOST), 128),
        ])
    }

    /// Parses `NM_WEB_UI_TRUSTED_PROXIES`. `None` or blank means the
    /// loopback default; `none` means no peer is trusted.
    fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(Self::loopback());
        };
        if raw.eq_ignore_ascii_case("none") {
            return Ok(Self(Vec::new()));
        }
        let mut entries = Vec::new();
        for entry in raw
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
        {
            let (address, prefix) = match entry.split_once('/') {
                Some((address, prefix)) => (address, Some(prefix)),
                None => (entry, None),
            };
            let address = address
                .parse::<IpAddr>()
                .map_err(|_| format!("'{entry}' is not an IP address or CIDR"))?;
            let max_prefix = if address.is_ipv4() { 32 } else { 128 };
            let prefix = match prefix {
                Some(prefix) => prefix
                    .parse::<u8>()
                    .ok()
                    .filter(|prefix| *prefix <= max_prefix)
                    .ok_or_else(|| format!("'{entry}' has an invalid prefix length"))?,
                None => max_prefix,
            };
            entries.push((address, prefix));
        }
        Ok(Self(entries))
    }

    fn contains(&self, peer: IpAddr) -> bool {
        let peer = match peer {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(peer),
            v4 => v4,
        };
        self.0
            .iter()
            .any(|(network, prefix)| match (network, peer) {
                (IpAddr::V4(network), IpAddr::V4(peer)) => {
                    let mask = u32::MAX.checked_shl(32 - u32::from(*prefix)).unwrap_or(0);
                    u32::from(*network) & mask == u32::from(peer) & mask
                }
                (IpAddr::V6(network), IpAddr::V6(peer)) => {
                    let mask = u128::MAX.checked_shl(128 - u32::from(*prefix)).unwrap_or(0);
                    u128::from(*network) & mask == u128::from(peer) & mask
                }
                _ => false,
            })
    }
}

#[derive(Clone)]
struct AppState {
    default_orchestrator: Option<String>,
    /// Orchestrators a caller may select with `addr` (see
    /// [`ClusterTargetPolicy`]).
    cluster_targets: ClusterTargetPolicy,
    default_network: Option<String>,
    default_node: Option<String>,
    default_runtime_user: Option<String>,
    /// Peers allowed to choose the identity with `x-nm-runtime-user` in
    /// `--auth-mode none` (see [`TrustedProxies`]).
    trusted_proxies: TrustedProxies,
    auth: AuthConfig,
    cors: CorsConfig,
    users: Arc<RwLock<UserStore>>,
    session_store: Arc<FileSessionStore>,
    runtime: Arc<RuntimeManager>,
    /// The generated browser management gateway is backed by this persisted
    /// orchestrator state. It is deliberately optional for the legacy
    /// reference profile; missing state makes management requests fail closed.
    management: Option<Arc<StdMutex<PersistedManagementOrchestrator>>>,
    /// Locally consented, short-lived peripheral sessions. Exact-scoped grant
    /// decisions come from the existing orchestrator Policy; this process-local
    /// registry remains reference-only until Phase 7 authority can replicate it.
    peripheral_sessions: Arc<StdMutex<PeripheralSessionRegistry>>,
    /// Exact deployment grants remain available in the compatibility profile
    /// that does not configure persisted management authority.
    configured_peripheral_input_grants: HashSet<(String, String)>,
    /// Server-managed virtual simulation gateways are authorised separately
    /// from workstation peripheral sessions. Brain scope still comes only
    /// from an exact persisted or deployment-configured PeripheralInput grant.
    simulation_ingress_principals: HashSet<String>,
    /// In-memory migration journals are used only when the reference web
    /// profile has no `NM_MIGRATION_JOURNAL_DIR`. Production deployments set
    /// that directory so every transition uses the crash-safe journal.
    migration_journals: Arc<StdMutex<BTreeMap<BrainId, MigrationJournal>>>,
    chain: Option<Arc<NmChainClient>>,
    token_pricing: TokenPricing,
    commerce: CommerceConfig,
    llm_output_vocab: Arc<RwLock<DynamicOutputDecoder>>,
    /// Mirrored LLM exchanges per network; embodied simulation input waits
    /// while the brain is answering one (see `mirror_activity`).
    llm_mirror_activity: Arc<MirrorActivity>,
    /// Peer gateways whose mirrored exchanges also hold a network here
    /// (`--mirror-activity-peers`, see `mirror_peers`).
    mirror_peers: Option<Arc<MirrorPeers>>,
    /// Serve [`mirror_peers::EXPORT_PATH`] (`--export-mirror-activity`).
    export_mirror_activity: bool,
    /// Worker addresses `/api/activity` reads, per orchestrator, network and
    /// node, so polling does not ask the orchestrator for its full status on
    /// every request (see [`ACTIVITY_TARGETS_TTL`]).
    activity_targets: Arc<ActivityTargetsCache>,
    fpv_job_root: PathBuf,
    /// Hosted tenancy: when set, runtime workspaces are bounded by each
    /// owner's subscription entitlement from Billing.
    tenancy: Option<Arc<EntitlementClient>>,
    /// Agent tools, experiment service and experiment chat
    /// (`/api/agentic/*`, `/api/experiments/*`, `/api/mcp`).
    agentic: Arc<agentic::AgenticState>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
struct DecoderEntry {
    text: String,
    observations: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct DynamicOutputDecoder {
    version: u64,
    network_neurons: u64,
    mappings: HashMap<u32, DecoderEntry>,
    updated_at: u64,
}

impl Default for DynamicOutputDecoder {
    fn default() -> Self {
        Self {
            version: 1,
            network_neurons: 0,
            mappings: HashMap::new(),
            updated_at: 0,
        }
    }
}

#[derive(Clone, Default)]
struct CorsConfig {
    allowed_origins: HashSet<String>,
}

#[derive(Clone)]
struct AuthConfig {
    mode: AuthMode,
    users_file: String,
    allow_signup: bool,
    session_ttl_secs: u64,
    session_cookie_secure: bool,
    oidc: Option<OidcConfig>,
    central: Option<Arc<CentralAuthClient>>,
    billing: Option<Arc<CentralTokenClient>>,
}

#[derive(Clone, Debug)]
struct TokenPricing {
    create_workspace: i64,
    import_workspace: i64,
    start_workspace: i64,
    repeat_workspace: i64,
    step_workspace: i64,
    neuron_daily_rate: i64,
}

#[derive(Clone, Debug, Default)]
struct CommerceConfig {
    shared_login_url: Option<String>,
    token_vault_url: Option<String>,
    buy_tokens_url: Option<String>,
    billing_dashboard_url: Option<String>,
    billing_admin_url: Option<String>,
}

impl TokenPricing {
    fn from_env() -> Self {
        Self {
            create_workspace: env_opt("NM_AARNN_TOKEN_CREATE_COST")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(25)
                .max(0),
            import_workspace: env_opt("NM_AARNN_TOKEN_IMPORT_COST")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(25)
                .max(0),
            start_workspace: env_opt("NM_AARNN_TOKEN_START_COST")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(5)
                .max(0),
            repeat_workspace: env_opt("NM_AARNN_TOKEN_REPEAT_COST")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(2)
                .max(0),
            step_workspace: env_opt("NM_AARNN_TOKEN_STEP_COST")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(1)
                .max(0),
            neuron_daily_rate: env_opt("NM_AARNN_TOKEN_NEURON_DAILY_RATE")
                .or_else(|| env_opt("AARNN_TOKEN_NEURON_DAILY_RATE"))
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(1)
                .max(0),
        }
    }

    fn control_cost(&self, action: WorkspaceControlAction) -> i64 {
        match action {
            WorkspaceControlAction::Start => self.start_workspace,
            WorkspaceControlAction::Repeat => self.repeat_workspace,
            WorkspaceControlAction::Step => self.step_workspace,
            WorkspaceControlAction::Stop
            | WorkspaceControlAction::Reset
            | WorkspaceControlAction::New
            | WorkspaceControlAction::Save => 0,
        }
    }
}

fn control_action_label(action: WorkspaceControlAction) -> &'static str {
    match action {
        WorkspaceControlAction::Start => "start",
        WorkspaceControlAction::Stop => "stop",
        WorkspaceControlAction::Repeat => "repeat",
        WorkspaceControlAction::Reset => "reset",
        WorkspaceControlAction::New => "new",
        WorkspaceControlAction::Save => "save",
        WorkspaceControlAction::Step => "step",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AccessRequirement {
    service_key: &'static str,
    access_level: &'static str,
}

impl AccessRequirement {
    const fn new(service_key: &'static str, access_level: &'static str) -> Self {
        Self {
            service_key,
            access_level,
        }
    }

    const fn aarnn_request() -> Self {
        Self::new("aarnn", SERVICE_ACCESS_REQUEST)
    }

    const fn aarnn_observe() -> Self {
        Self::new("aarnn", SERVICE_ACCESS_OBSERVE)
    }

    const fn aarnn_use() -> Self {
        Self::new("aarnn", SERVICE_ACCESS_USE)
    }

    const fn aarnn_control() -> Self {
        Self::new("aarnn", SERVICE_ACCESS_CONTROL)
    }
}

/// Mount point of the API router in [`build_app`].
const API_MOUNT: &str = "/api";

/// Routes served without a session. `path` is the full public path
/// (see [`api_request_path`]).
fn is_public_api_path(path: &str) -> bool {
    matches!(
        path,
        "/api/openapi.json"
            | "/api/config"
            | "/api/auth/mode"
            | "/api/login"
            | "/api/signup"
            | "/api/me"
    )
}

/// The public path of a request seen by middleware on the nested `/api`
/// router.
///
/// `.nest("/api", api)` strips the prefix before the nested router's own
/// layers run, so [`api_auth_middleware`] sees `/status` for a request to
/// `/api/status`. The access table matches full paths, and matching the
/// stripped path left every route unmapped (AARNN_RUST-G01). Prefer the
/// [`axum::extract::OriginalUri`] the outer router records; without it,
/// re-add the mount prefix.
fn api_request_path(request: &axum::http::Request<axum::body::Body>) -> String {
    if let Some(original) = request.extensions().get::<axum::extract::OriginalUri>() {
        return original.path().to_string();
    }
    format!("{API_MOUNT}{}", request.uri().path())
}

/// The `aarnn` service-access level an authenticated `/api` route needs.
///
/// `path` must be the full public path, including `/api`. Public routes and
/// logout return `None`. Any other route without an entry here, including
/// a route added later and forgotten, needs `aarnn:control`, so the table
/// fails closed. `HEAD` follows `GET`.
fn api_access_requirement(method: &Method, path: &str) -> Option<AccessRequirement> {
    if is_public_api_path(path) {
        return None;
    }
    let segments = path
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    let method = if *method == Method::HEAD {
        "GET"
    } else {
        method.as_str()
    };
    if let Some(requirement) = agentic::access_requirement(method, segments.as_slice()) {
        return Some(requirement);
    }
    match (method, segments.as_slice()) {
        (_, ["api", "logout"]) => None,
        ("GET", ["api", "tokens"]) => Some(AccessRequirement::aarnn_request()),
        ("GET", ["api", "tokens", "ledger"]) => Some(AccessRequirement::aarnn_request()),
        ("GET", ["api", "user", "config"]) => Some(AccessRequirement::aarnn_request()),
        ("POST", ["api", "user", "config"]) => Some(AccessRequirement::aarnn_request()),
        ("GET", ["api", "runtime", "status"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "runtime", "resources"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "runtime", "workspaces"]) => Some(AccessRequirement::aarnn_observe()),
        ("POST", ["api", "runtime", "workspaces"]) => Some(AccessRequirement::aarnn_use()),
        ("GET", ["api", "runtime", "workspaces", _]) => Some(AccessRequirement::aarnn_observe()),
        ("DELETE", ["api", "runtime", "workspaces", _]) => Some(AccessRequirement::aarnn_control()),
        ("GET", ["api", "runtime", "workspaces", _, "snapshot"]) => {
            Some(AccessRequirement::aarnn_observe())
        }
        ("GET", ["api", "runtime", "workspaces", _, "activity"]) => {
            Some(AccessRequirement::aarnn_observe())
        }
        ("GET", ["api", "runtime", "workspaces", _, "topology"]) => {
            Some(AccessRequirement::aarnn_observe())
        }
        ("POST", ["api", "runtime", "workspaces", _, "control"]) => {
            Some(AccessRequirement::aarnn_use())
        }
        ("POST", ["api", "runtime", "workspaces", _, "import"])
        | ("POST", ["api", "runtime", "workspaces", _, "import", "cancel"]) => {
            Some(AccessRequirement::aarnn_use())
        }
        ("GET", ["api", "runtime", "workspaces", _, "export"]) => {
            Some(AccessRequirement::aarnn_observe())
        }
        ("POST", ["api", "runtime", "workspaces", _, "aer", "inject"]) => {
            Some(AccessRequirement::aarnn_use())
        }
        ("GET", ["api", "runtime", "workspaces", _, "aer", "output"]) => {
            Some(AccessRequirement::aarnn_observe())
        }
        ("GET", ["api", "runtime", "workspaces", _, "peripheral-grants"]) => {
            Some(AccessRequirement::aarnn_observe())
        }
        ("POST", ["api", "runtime", "workspaces", _, "peripheral-grants"])
        | ("DELETE", ["api", "runtime", "workspaces", _, "peripheral-grants", _]) => {
            Some(AccessRequirement::aarnn_use())
        }
        ("GET", ["api", "runtime", "tenancy"]) => Some(AccessRequirement::aarnn_request()),
        ("GET", ["api", "management", "status"]) => Some(AccessRequirement::aarnn_observe()),
        ("POST", ["api", "management", "operations"]) => Some(AccessRequirement::aarnn_control()),
        ("POST", ["api", "management", "migrations"])
        | ("POST", ["api", "management", "migrations", "advance"])
        | ("POST", ["api", "management", "migrations", "cancel"]) => {
            Some(AccessRequirement::aarnn_control())
        }
        ("GET", ["api", "management", "migrations", _]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "operations", _]) => Some(AccessRequirement::aarnn_observe()),
        ("POST", ["api", "peripheral", "sessions"])
        | ("DELETE", ["api", "peripheral", "sessions"]) => Some(AccessRequirement::aarnn_use()),
        ("GET", ["api", "peripheral", "sessions"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "status"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "snapshot"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "cluster_snapshot"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "activity"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "export"]) => Some(AccessRequirement::aarnn_observe()),
        ("GET", ["api", "fpv", "jobs"])
        | ("GET", ["api", "fpv", "jobs", _])
        | ("GET", ["api", "fpv", "jobs", _, "video"]) => Some(AccessRequirement::aarnn_observe()),
        ("POST", ["api", "fpv", "jobs"])
        | ("POST", ["api", "fpv", "jobs", _, "cancel"])
        | ("POST", ["api", "fpv", "jobs", _, "retry"]) => Some(AccessRequirement::aarnn_use()),
        // Neuro Explorer: reading is observe, analysing and simulating are
        // use; adding files to the shared model library (uploads, converted
        // circuits) and starting or stopping simulated bodies are control.
        ("GET", ["api", "neuro", "library"])
        | ("GET", ["api", "neuro", "forms", "single-neuron"])
        | ("GET", ["api", "neuro", "forms", "campaign"])
        | ("GET", ["api", "neuro", "forms", "embody"])
        | ("GET", ["api", "neuro", "embodiments"])
        | ("GET", ["api", "neuro", "jobs"])
        | ("GET", ["api", "neuro", "jobs", _])
        | ("GET", ["api", "neuro", "sonata", "fidelity"])
        | ("GET", ["api", "neuro", "atlas"])
        | ("GET", ["api", "neuro", "embody", "sessions"])
        | ("GET", ["api", "neuro", "embody", "sessions", _]) => {
            Some(AccessRequirement::aarnn_observe())
        }
        ("POST", ["api", "neuro", "library", "scan"])
        | ("POST", ["api", "neuro", "forms", "single-neuron", "diff"])
        | ("POST", ["api", "neuro", "forms", "campaign", "diff"])
        | ("POST", ["api", "neuro", "forms", "embody", "diff"])
        | ("POST", ["api", "neuro", "analytics"])
        | ("POST", ["api", "neuro", "analytics", "drill"])
        | ("POST", ["api", "neuro", "morphology"])
        | ("POST", ["api", "neuro", "morphology", "compare"])
        | ("POST", ["api", "neuro", "simulate"])
        | ("POST", ["api", "neuro", "embody", "check"])
        | ("POST", ["api", "neuro", "jobs", _, "cancel"])
        | ("POST", ["api", "neuro", "sonata", "edges"])
        | ("POST", ["api", "neuro", "sonata", "edge-stats"])
        | ("POST", ["api", "neuro", "sonata", "cells"])
        | ("POST", ["api", "neuro", "sonata", "morphology"])
        | ("POST", ["api", "neuro", "channels"])
        | ("POST", ["api", "neuro", "synapses", "place"])
        | ("POST", ["api", "neuro", "campaigns"]) => Some(AccessRequirement::aarnn_use()),
        ("POST", ["api", "neuro", "library", "upload"])
        | ("POST", ["api", "neuro", "sonata", "convert"])
        | ("POST", ["api", "neuro", "embody", "launch"])
        | ("POST", ["api", "neuro", "embody", "sessions", _, "stop"]) => {
            Some(AccessRequirement::aarnn_control())
        }
        ("POST", ["api", "aer", "inject"]) => Some(AccessRequirement::aarnn_use()),
        ("POST", ["api", "simulation", "aer", "inject"]) => Some(AccessRequirement::aarnn_use()),
        ("POST", ["api", "aer", "infer"]) => Some(AccessRequirement::aarnn_use()),
        ("POST", ["api", "aer", "stream"]) => Some(AccessRequirement::aarnn_use()),
        ("POST", ["api", "llm", "mirror"]) => Some(AccessRequirement::aarnn_use()),
        ("POST", ["api", "update_network"]) => Some(AccessRequirement::aarnn_use()),
        ("POST", ["api", "control_network"]) => Some(AccessRequirement::aarnn_use()),
        _ => Some(AccessRequirement::aarnn_control()),
    }
}

/// In a hosted tenancy deployment a customer owns their brains outright: the
/// operations the research profile reserves for `aarnn:control` (stopping,
/// resetting, deleting) are allowed at `aarnn:use` on the caller's own
/// workspaces. Ownership is still enforced by the handlers.
fn tenancy_access_requirement(
    tenancy_enabled: bool,
    method: &Method,
    path: &str,
    requirement: AccessRequirement,
) -> AccessRequirement {
    if !tenancy_enabled {
        return requirement;
    }
    let segments = path
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    match (method.as_str(), segments.as_slice()) {
        ("DELETE", ["api", "runtime", "workspaces", _]) => AccessRequirement::aarnn_use(),
        _ => requirement,
    }
}

fn tenancy_workspace_control_requirement(
    tenancy_enabled: bool,
    action: WorkspaceControlAction,
) -> AccessRequirement {
    if tenancy_enabled {
        AccessRequirement::aarnn_use()
    } else {
        workspace_control_requirement(action)
    }
}

fn workspace_control_requirement(action: WorkspaceControlAction) -> AccessRequirement {
    match action {
        WorkspaceControlAction::Stop
        | WorkspaceControlAction::Reset
        | WorkspaceControlAction::New => AccessRequirement::aarnn_control(),
        WorkspaceControlAction::Start
        | WorkspaceControlAction::Repeat
        | WorkspaceControlAction::Save
        | WorkspaceControlAction::Step => AccessRequirement::aarnn_use(),
    }
}

/// What a legacy cluster route does, for hosted-tenancy scoping (see
/// [`authorize_tenant_cluster_route`]).
#[derive(Clone, Copy, Debug)]
enum ClusterRouteScope<'a> {
    /// Reads cluster-wide state (`/api/status`).
    ClusterWide,
    /// Reads one orchestrator network (snapshot, activity, export).
    ReadNetwork(&'a str),
    /// Loads, replaces or controls an orchestrator network.
    MutateNetwork,
}

/// Hosted-tenancy scope for the legacy cluster routes: the `network_id`
/// ownership check PR #48 left open.
///
/// Tenant brains are runtime workspaces, whose routes are owner-scoped and
/// bounded by plan quotas. The cluster routes act on orchestrator networks
/// directly, outside both. With tenancy enabled:
/// - callers holding `aarnn:control` (operators) keep cluster-wide access;
/// - cluster-wide reads and every cluster mutation are operator-only,
///   because loading or starting an orchestrator network bypasses the
///   plan's network, neuron and running-network quotas;
/// - a tenant may read a cluster network only when its ID is the network
///   ID of the tenant's own workspace and of nobody else's
///   ([`RuntimeManager::network_owned_exclusively_by`]).
///
/// Without tenancy (the research profile) this allows everything and the
/// service-access level alone governs these routes.
async fn authorize_tenant_cluster_route(
    state: &AppState,
    user: &AuthUser,
    scope: ClusterRouteScope<'_>,
) -> Result<(), Response> {
    if state.tenancy.is_none() || user.can_access(AccessRequirement::aarnn_control()) {
        return Ok(());
    }
    let network_id = match scope {
        ClusterRouteScope::ClusterWide | ClusterRouteScope::MutateNetwork => {
            return Err(tenant_cluster_forbidden(
                "cluster-wide reads and cluster network changes need aarnn:control in a hosted tenancy deployment",
            ));
        }
        ClusterRouteScope::ReadNetwork(network_id) => network_id,
    };
    match state
        .runtime
        .network_owned_exclusively_by(&user.username, network_id)
        .await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(tenant_cluster_forbidden(
            "network_id does not belong to one of your workspaces",
        )),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workspace ownership lookup failed: {error}") })),
        )
            .into_response()),
    }
}

fn tenant_cluster_forbidden(details: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "cluster_network_access_denied", "details": details })),
    )
        .into_response()
}

fn insufficient_service_access_response(
    user: &AuthUser,
    requirement: AccessRequirement,
) -> Response {
    let current = user.service_access_for(requirement.service_key);
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "forbidden",
            "details": format!(
                "This operation requires {}:{} authorisation.",
                requirement.service_key,
                requirement.access_level
            ),
            "service_key": requirement.service_key,
            "required_access_level": requirement.access_level,
            "access_level": current.access_level,
            "visible_access_level": current.visible_access_level,
            "visible": current.visible,
        })),
    )
        .into_response()
}

const DEFAULT_SHARED_LOGIN_URL: &str = "https://neuralmimicry.ai/login";
const DEFAULT_TOKEN_VAULT_URL: &str = "https://neuralmimicry.ai/tokens";
const DEFAULT_BILLING_DASHBOARD_URL: &str = "https://neuralmimicry.ai/billing";
const DEFAULT_BILLING_ADMIN_URL: &str = "https://neuralmimicry.ai/billing/admin";
const LOCAL_SERVICE_ACCESS_OVERRIDES: &[(&str, &str)] = &[("aarnn", SERVICE_ACCESS_CONTROL)];

fn append_query_param(url: &str, key: &str, value: &str) -> String {
    let separator = if url.contains('?') {
        if url.ends_with('?') || url.ends_with('&') {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    format!("{url}{separator}{key}={value}")
}

fn env_opt(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn env_bool(keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| env_opt(key).and_then(|value| parse_env_bool(&value)))
}

fn normalize_origin(value: &str) -> Option<String> {
    let normalized = value.trim().trim_end_matches('/');
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.to_string())
    }
}

fn env_list(keys: &[&str]) -> Vec<String> {
    let mut values = Vec::new();
    for key in keys {
        if let Some(raw) = env_opt(key) {
            values.extend(raw.split(',').filter_map(normalize_origin));
        }
    }
    values.sort();
    values.dedup();
    values
}

fn cors_allowed_origins_from_env() -> HashSet<String> {
    env_list(&["AARNN_CORS_ORIGINS", "NM_CORS_ORIGINS"])
        .into_iter()
        .collect()
}

fn cors_enabled_path(path: &str) -> bool {
    matches!(
        path,
        "/api/auth/mode" | "/auth/oidc/exchange" | "/auth/access/exchange"
    )
}

fn allowed_cors_origin(state: &AppState, headers: &HeaderMap) -> Option<String> {
    if state.cors.allowed_origins.is_empty() {
        return None;
    }
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    let normalized = normalize_origin(origin)?;
    state
        .cors
        .allowed_origins
        .contains(&normalized)
        .then_some(normalized)
}

fn add_vary(headers: &mut HeaderMap, value: &'static str) {
    let current = headers
        .get(header::VARY)
        .and_then(|existing| existing.to_str().ok())
        .unwrap_or("");
    if current
        .split(',')
        .any(|item| item.trim().eq_ignore_ascii_case(value))
    {
        return;
    }
    let merged = if current.is_empty() {
        value.to_string()
    } else {
        format!("{}, {}", current, value)
    };
    if let Ok(header_value) = HeaderValue::from_str(&merged) {
        headers.insert(header::VARY, header_value);
    }
}

fn apply_cors_headers(headers: &mut HeaderMap, origin: &str) {
    if let Ok(value) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Content-Type, Authorization, X-Requested-With, X-AARNN-Peripheral-Session",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    add_vary(headers, "Origin");
    add_vary(headers, "Access-Control-Request-Method");
    add_vary(headers, "Access-Control-Request-Headers");
}

fn apply_env_overrides(args: &mut Args) {
    if args.orchestrator.is_none() {
        args.orchestrator =
            env_opt("AARNN_ORCHESTRATOR_ADDR").or_else(|| env_opt("NM_ORCHESTRATOR_ADDR"));
    }
    if args.orchestrator_bearer_token.is_none() {
        args.orchestrator_bearer_token = env_opt("NM_ORCHESTRATOR_BEARER_TOKEN");
    }
    if args.allowed_orchestrators.is_empty() {
        args.allowed_orchestrators = env_opt("NM_WEB_UI_ALLOWED_ORCHESTRATORS")
            .map(|raw| raw.split(',').map(str::to_string).collect())
            .unwrap_or_default();
    }
    if args.runtime_root.trim() == "data/runtime" {
        if let Some(runtime_root) =
            env_opt("NM_WEB_UI_RUNTIME_ROOT").or_else(|| env_opt("NM_RUNTIME_ROOT"))
        {
            args.runtime_root = runtime_root;
        }
    }
    apply_local_auth_overrides(
        args,
        env_opt("AARNN_LOCAL_USER"),
        env_opt("AARNN_LOCAL_PASS"),
    );
    if !args.session_cookie_secure {
        args.session_cookie_secure =
            env_bool(&["AARNN_SESSION_COOKIE_SECURE", "NM_SESSION_COOKIE_SECURE"]).unwrap_or(false);
    }
    if args.oidc_issuer.is_none() {
        args.oidc_issuer = env_opt("NM_OIDC_ISSUER");
    }
    if args.oidc_client_id.is_none() {
        args.oidc_client_id = env_opt("NM_OIDC_CLIENT_ID");
    }
    if args.oidc_client_secret.is_none() {
        args.oidc_client_secret = env_opt("NM_OIDC_CLIENT_SECRET");
    }
    if args.oidc_redirect_url.is_none() {
        args.oidc_redirect_url =
            env_opt("NM_OIDC_REDIRECT_URI").or_else(|| env_opt("NM_OIDC_REDIRECT_URL"));
    }
    if args.nmchain_api_base.is_none() {
        args.nmchain_api_base =
            env_opt("NMCHAIN_API_BASE").or_else(|| env_opt("NM_AARNN_CHAIN_API_BASE"));
    }
    if args.nmchain_app_id.is_none() {
        args.nmchain_app_id = env_opt("NMCHAIN_APP_ID").or_else(|| Some("aarnn".to_string()));
    }
    if args.nmchain_api_token.is_none() {
        args.nmchain_api_token =
            env_opt("NMCHAIN_API_TOKEN").or_else(|| env_opt("NM_AARNN_CHAIN_API_TOKEN"));
    }
    if args.nmchain_timeout_secs == 10 {
        if let Some(timeout) = env_opt("NMCHAIN_TIMEOUT")
            .or_else(|| env_opt("NM_AARNN_CHAIN_TIMEOUT"))
            .and_then(|value| value.parse::<u64>().ok())
        {
            args.nmchain_timeout_secs = timeout.max(1);
        }
    }
    if args.central_auth_api_base.is_none() {
        args.central_auth_api_base =
            env_opt("AARNN_CENTRAL_AUTH_API_BASE").or_else(|| env_opt("NM_CENTRAL_AUTH_API_BASE"));
    }
    if args.central_auth_timeout_secs == 10 {
        if let Some(timeout) = env_opt("AARNN_CENTRAL_AUTH_TIMEOUT_SECS")
            .or_else(|| env_opt("NM_CENTRAL_AUTH_TIMEOUT_SECS"))
            .and_then(|value| value.parse::<u64>().ok())
        {
            args.central_auth_timeout_secs = timeout.max(1);
        }
    }
    if args.central_auth_cache_ttl_secs == 30 {
        if let Some(ttl) = env_opt("AARNN_CENTRAL_AUTH_CACHE_TTL_SECS")
            .or_else(|| env_opt("NM_CENTRAL_AUTH_CACHE_TTL_SECS"))
            .and_then(|value| value.parse::<u64>().ok())
        {
            args.central_auth_cache_ttl_secs = ttl;
        }
    }
    if args.simulation_mirror_hold_ms == 3_000 {
        if let Some(hold) = env_opt("AARNN_SIMULATION_MIRROR_HOLD_MS")
            .or_else(|| env_opt("NM_SIMULATION_MIRROR_HOLD_MS"))
            .and_then(|value| value.parse::<u64>().ok())
        {
            args.simulation_mirror_hold_ms = hold;
        }
    }
    if !args.export_mirror_activity {
        args.export_mirror_activity =
            env_bool(&["AARNN_EXPORT_MIRROR_ACTIVITY", "NM_EXPORT_MIRROR_ACTIVITY"])
                .unwrap_or(false);
    }
    if args.mirror_activity_peers.is_empty() {
        args.mirror_activity_peers = env_opt("AARNN_MIRROR_ACTIVITY_PEERS")
            .or_else(|| env_opt("NM_MIRROR_ACTIVITY_PEERS"))
            .map(|raw| raw.split(',').map(str::to_string).collect())
            .unwrap_or_default();
    }
    if args.billing_api_base.is_none() {
        args.billing_api_base = env_opt("AARNN_BILLING_API_BASE")
            .or_else(|| env_opt("NM_BILLING_API_BASE"))
            .or_else(|| args.central_auth_api_base.clone());
    }
    if args.billing_timeout_secs == 10 {
        if let Some(timeout) = env_opt("AARNN_BILLING_TIMEOUT_SECS")
            .or_else(|| env_opt("NM_BILLING_TIMEOUT_SECS"))
            .and_then(|value| value.parse::<u64>().ok())
        {
            args.billing_timeout_secs = timeout.max(1);
        } else if args.central_auth_timeout_secs != 10 {
            args.billing_timeout_secs = args.central_auth_timeout_secs;
        }
    }
    if args.shared_login_url.is_none() {
        args.shared_login_url = env_opt("AARNN_SHARED_LOGIN_URL")
            .or_else(|| env_opt("NM_SHARED_LOGIN_URL"))
            .or_else(|| Some(DEFAULT_SHARED_LOGIN_URL.to_string()));
    }
    if args.token_vault_url.is_none() {
        args.token_vault_url = env_opt("AARNN_TOKEN_VAULT_URL")
            .or_else(|| env_opt("NM_TOKEN_VAULT_URL"))
            .or_else(|| Some(DEFAULT_TOKEN_VAULT_URL.to_string()));
    }
    if args.billing_dashboard_url.is_none() {
        args.billing_dashboard_url = env_opt("AARNN_BILLING_DASHBOARD_URL")
            .or_else(|| env_opt("NM_BILLING_DASHBOARD_URL"))
            .or_else(|| Some(DEFAULT_BILLING_DASHBOARD_URL.to_string()));
    }
    if args.billing_admin_url.is_none() {
        args.billing_admin_url = env_opt("AARNN_BILLING_ADMIN_URL")
            .or_else(|| env_opt("NM_BILLING_ADMIN_URL"))
            .or_else(|| Some(DEFAULT_BILLING_ADMIN_URL.to_string()));
    }

    if args.auth_mode.trim().eq_ignore_ascii_case("none") {
        if let Some(mode) = env_opt("NM_AUTH_MODE").or_else(|| env_opt("NM_OIDC_AUTH_MODE")) {
            args.auth_mode = mode;
        } else if args.oidc_issuer.is_some() {
            args.auth_mode = "oidc".to_string();
        }
    }

    if args.orchestrator.is_none() || args.runtime_root.trim() == "data/runtime" {
        let roots = default_infrastructure_roots();
        if let Ok(infra) = detect_infrastructure(&roots) {
            if args.orchestrator.is_none() {
                args.orchestrator = infra.recommended_orchestrator_addr();
            }
            if args.runtime_root.trim() == "data/runtime" {
                if let Some(runtime_root) = infra.runtime_root {
                    args.runtime_root = runtime_root;
                }
            }
        }
    }
}

fn apply_local_auth_overrides(
    args: &mut Args,
    local_user: Option<String>,
    local_pass: Option<String>,
) {
    if args.local_user.is_none() {
        args.local_user = local_user;
    }
    if args.local_pass.is_none() {
        args.local_pass = local_pass;
    }
}

fn validate_production_web_auth(args: &Args) -> anyhow::Result<()> {
    if !aarnn_rust::management::production_cutover_enabled() {
        return Ok(());
    }
    if args.auth_mode.trim().to_ascii_lowercase() != "oidc" {
        anyhow::bail!(
            "NM_PRODUCTION_CUTOVER requires the web UI auth mode to be oidc; local/none auth is reference-only"
        );
    }
    if !args.session_cookie_secure {
        anyhow::bail!(
            "NM_PRODUCTION_CUTOVER requires secure HTTP-only web sessions (enable --session-cookie-secure)"
        );
    }
    if args.oidc_issuer.as_deref().is_none_or(str::is_empty)
        || args.oidc_client_id.as_deref().is_none_or(str::is_empty)
        || args.oidc_redirect_url.as_deref().is_none_or(str::is_empty)
    {
        anyhow::bail!("NM_PRODUCTION_CUTOVER requires OIDC issuer, client ID and redirect URL");
    }
    Ok(())
}

/// Environment form of `--insecure-allow-unauthenticated`.
const INSECURE_ALLOW_UNAUTHENTICATED_ENV: &str = "NM_WEB_UI_INSECURE_ALLOW_UNAUTHENTICATED";

/// Whether `--listen` binds only a loopback interface. Any host name other
/// than `localhost` counts as reachable from elsewhere.
fn listen_binds_loopback_only(listen: &str) -> bool {
    let listen = listen.trim();
    if let Ok(addr) = listen.parse::<std::net::SocketAddr>() {
        return addr.ip().is_loopback();
    }
    listen
        .rsplit_once(':')
        .is_some_and(|(host, _)| host.eq_ignore_ascii_case("localhost"))
}

/// Refuses `--auth-mode none` on a non-loopback listener (ExecPlan G6).
///
/// `none` gives every caller that reaches the listener `aarnn:control`, and
/// the default `--listen` is `0.0.0.0:8080`. Without an explicit opt-in the
/// web UI therefore runs unauthenticated only on loopback. Returns whether
/// the opt-in is what let it start, so the caller can warn.
fn check_unauthenticated_listen(
    mode: AuthMode,
    listen: &str,
    insecure_allow_unauthenticated: bool,
) -> anyhow::Result<bool> {
    if mode != AuthMode::None || listen_binds_loopback_only(listen) {
        return Ok(false);
    }
    if insecure_allow_unauthenticated {
        return Ok(true);
    }
    anyhow::bail!(
        "refusing --auth-mode none on {listen}: every caller that reaches it would get \
         aarnn:control. Use --auth-mode local or oidc, listen on loopback (127.0.0.1:8080), \
         or, for local development only, pass --insecure-allow-unauthenticated (or set \
         {INSECURE_ALLOW_UNAUTHENTICATED_ENV}=1)"
    )
}

async fn cors_middleware(
    State(state): State<Arc<AppState>>,
    req: axum::http::Request<axum::body::Body>,
    next: middleware::Next,
) -> Response {
    let path = req.uri().path().to_string();
    if !cors_enabled_path(&path) {
        return next.run(req).await;
    }

    let allowed_origin = allowed_cors_origin(&state, req.headers());
    if req.method() == Method::OPTIONS {
        if let Some(origin) = allowed_origin {
            let mut response = StatusCode::NO_CONTENT.into_response();
            apply_cors_headers(response.headers_mut(), &origin);
            return response;
        }
        return next.run(req).await;
    }

    let mut response = next.run(req).await;
    if let Some(origin) = allowed_origin {
        apply_cors_headers(response.headers_mut(), &origin);
    }
    response
}

#[derive(Clone)]
struct OidcConfig {
    client: OidcClient,
    http_client: reqwest::Client,
    issuer: String,
    pending: Arc<FileOidcPendingStore>,
}

/// The ID token's start time (`nbf`), which `openidconnect` does not read.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StartTime {
    #[serde(default, deserialize_with = "present_number")]
    nbf: Option<f64>,
}

impl AdditionalClaims for StartTime {}

/// A claim that is there must be a number; `null` is refused.
fn present_number<'de, D: serde::Deserializer<'de>>(claim: D) -> Result<Option<f64>, D::Error> {
    f64::deserialize(claim).map(Some)
}

type SignInToken =
    IdToken<StartTime, CoreGenderClaim, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm>;

/// Clock difference with the provider that a start time may show, in seconds;
/// the management API uses the same.
const START_TIME_LEEWAY_S: f64 = 60.0;

impl OidcConfig {
    /// The claims of an ID token, if the provider signed it for us and it is
    /// valid now.
    fn sign_in_claims(
        &self,
        id_token: &str,
        nonce: impl NonceVerifier,
    ) -> Result<IdTokenClaims<StartTime, CoreGenderClaim>, String> {
        let claims = SignInToken::from_str(id_token)
            .map_err(|error| error.to_string())?
            .into_claims(&self.client.id_token_verifier(), nonce)
            .map_err(|error| error.to_string())?;
        match claims.additional_claims().nbf {
            Some(start) if start > now_ts() as f64 + START_TIME_LEEWAY_S => {
                Err("ID token is not valid yet".to_owned())
            }
            _ => Ok(claims),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct UserRecord {
    username: String,
    password_hash: Option<String>,
    oidc_subject: Option<String>,
    oidc_issuer: Option<String>,
    email: Option<String>,
    created_at: u64,
    config: Option<serde_json::Value>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct UserStore {
    users: Vec<UserRecord>,
}

#[derive(Clone, Default)]
struct AuthUser {
    username: String,
    access_token: Option<String>,
    role: String,
    groups: Vec<String>,
    email: Option<String>,
    active_team: Option<Value>,
    team_count: i64,
    pending_invitation_count: i64,
    is_admin: bool,
    service_access: ServiceAccessMap,
}

impl AuthUser {
    fn local(username: impl Into<String>) -> Self {
        Self::local_with_email(username, None)
    }

    fn local_with_email(username: impl Into<String>, email: Option<String>) -> Self {
        build_auth_user(
            username.into(),
            None,
            Some("user".to_string()),
            Vec::new(),
            email,
            None,
            Some(0),
            Some(0),
            Some(false),
            None,
            LOCAL_SERVICE_ACCESS_OVERRIDES,
        )
    }

    fn from_central_login(
        response: &CentralLoginResponse,
        fallback_username: &str,
        access_token: Option<String>,
    ) -> Option<Self> {
        let username = central_login_username(response, fallback_username)?;
        Some(build_auth_user(
            username,
            access_token,
            response.role.clone(),
            response.groups.clone(),
            response.email.clone(),
            response.active_team.clone(),
            response.team_count,
            response.pending_invitation_count,
            response.is_admin,
            Some(response.service_access.clone()),
            &[],
        ))
    }

    fn from_central_session(
        response: &CentralSessionResponse,
        access_token: Option<String>,
    ) -> Option<Self> {
        let username = central_session_username(response)?;
        Some(build_auth_user(
            username,
            access_token,
            response.role.clone(),
            response.groups.clone(),
            response.email.clone(),
            response.active_team.clone(),
            response.team_count,
            response.pending_invitation_count,
            response.is_admin,
            Some(response.service_access.clone()),
            &[],
        ))
    }

    fn from_session_record(record: SessionRecord) -> Self {
        let SessionRecord {
            username,
            access_token,
            identity,
            ..
        } = record;
        let service_access = if identity.service_access.is_empty() {
            None
        } else {
            Some(json!(identity.service_access))
        };
        let local_overrides = if access_token.is_none() {
            LOCAL_SERVICE_ACCESS_OVERRIDES
        } else {
            &[]
        };
        build_auth_user(
            username,
            access_token,
            identity.role,
            identity.groups,
            identity.email,
            identity.active_team,
            identity.team_count,
            identity.pending_invitation_count,
            identity.is_admin,
            service_access,
            local_overrides,
        )
    }

    fn session_identity(&self) -> SessionIdentityRecord {
        SessionIdentityRecord {
            role: Some(self.role.clone()),
            groups: self.groups.clone(),
            email: self.email.clone(),
            active_team: self.active_team.clone(),
            team_count: Some(self.team_count),
            pending_invitation_count: Some(self.pending_invitation_count),
            is_admin: Some(self.is_admin),
            service_access: self.service_access.clone(),
        }
    }

    fn visible_services(&self) -> Vec<String> {
        visible_service_keys(&self.service_access)
    }

    fn service_access_for(&self, service_key: &str) -> ResolvedServiceAccess {
        self.service_access
            .get(service_key)
            .cloned()
            .unwrap_or_else(|| ResolvedServiceAccess::none(service_key.to_string()))
    }

    fn can_access(&self, requirement: AccessRequirement) -> bool {
        if requirement.service_key.is_empty() {
            return true;
        }
        let access = self.service_access_for(requirement.service_key);
        match requirement.access_level {
            SERVICE_ACCESS_REQUEST => access.can_request,
            SERVICE_ACCESS_OBSERVE => access.can_observe,
            SERVICE_ACCESS_USE => access.can_use,
            SERVICE_ACCESS_CONTROL => access.can_control,
            _ => false,
        }
    }
}

impl UserStore {
    async fn load(path: &str) -> Self {
        match fs::read_to_string(path).await {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => UserStore::default(),
        }
    }

    async fn save(&self, path: &str) -> anyhow::Result<()> {
        let path = PathBuf::from(path);
        let snapshot = self.clone();
        tokio::task::spawn_blocking(move || write_json_pretty(&path, &snapshot))
            .await
            .map_err(|err| anyhow::anyhow!("user store save task failed: {}", err))??;
        Ok(())
    }

    fn find_by_username_mut(&mut self, username: &str) -> Option<&mut UserRecord> {
        self.users.iter_mut().find(|u| u.username == username)
    }

    fn find_by_username(&self, username: &str) -> Option<&UserRecord> {
        self.users.iter().find(|u| u.username == username)
    }

    fn find_by_oidc_mut(&mut self, issuer: &str, subject: &str) -> Option<&mut UserRecord> {
        self.users.iter_mut().find(|u| {
            u.oidc_issuer.as_deref() == Some(issuer) && u.oidc_subject.as_deref() == Some(subject)
        })
    }

    fn ensure_unique_username(&self, base: &str) -> String {
        if self.find_by_username(base).is_none() {
            return base.to_string();
        }
        for idx in 1..1000 {
            let candidate = format!("{}{}", base, idx);
            if self.find_by_username(&candidate).is_none() {
                return candidate;
            }
        }
        format!("{}-{}", base, now_ts())
    }
}

fn users_lock_path(path: &str) -> PathBuf {
    PathBuf::from(format!("{}.lock", path))
}

async fn load_users_fresh(state: &AppState) -> UserStore {
    let users = UserStore::load(&state.auth.users_file).await;
    *state.users.write().await = users.clone();
    users
}

async fn modify_users<T, F>(state: &AppState, op: F) -> anyhow::Result<T>
where
    F: FnOnce(&mut UserStore) -> anyhow::Result<T>,
{
    let _lease = acquire_lease_with_timeout(
        users_lock_path(&state.auth.users_file),
        Duration::from_secs(5),
        Duration::from_millis(25),
    )
    .await?;
    let mut users = UserStore::load(&state.auth.users_file).await;
    let result = op(&mut users)?;
    users.save(&state.auth.users_file).await?;
    *state.users.write().await = users;
    Ok(result)
}

fn now_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|_| Duration::from_secs(0))
        .as_secs()
}

fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    Ok(argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("password hash failed: {e}"))?
        .to_string())
}

fn verify_password(hash: &str, password: &str) -> bool {
    let parsed = match PasswordHash::new(hash) {
        Ok(parsed) => parsed,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

fn new_session_id() -> String {
    let mut buf = [0u8; 32];
    fastrand::fill(&mut buf);
    hex::encode(buf)
}

fn session_cookie(session_id: &str, ttl_secs: u64, secure: bool) -> Cookie<'static> {
    let mut cookie = Cookie::new("nm_session", session_id.to_string());
    cookie.set_http_only(true);
    cookie.set_secure(secure);
    cookie.set_same_site(axum_extra::extract::cookie::SameSite::Lax);
    cookie.set_path("/");
    cookie.set_max_age(time::Duration::seconds(ttl_secs as i64));
    cookie
}

fn safe_next_path(value: Option<String>) -> String {
    let candidate = value.unwrap_or_default().trim().to_string();
    if candidate.starts_with('/') && !candidate.starts_with("//") && !candidate.contains("://") {
        return candidate;
    }
    "/".to_string()
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)?;
    if let Some(token) = raw.strip_prefix("Bearer ") {
        return Some(token.trim().to_string());
    }
    if let Some(token) = raw.strip_prefix("bearer ") {
        return Some(token.trim().to_string());
    }
    None
}

fn central_login_username(response: &CentralLoginResponse, fallback: &str) -> Option<String> {
    let candidate = response
        .user
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback.trim());
    (!candidate.is_empty()).then(|| candidate.to_string())
}

fn central_session_username(response: &CentralSessionResponse) -> Option<String> {
    response
        .user
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalize_optional_string(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn json_value_to_nonempty_string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(value)) => normalize_optional_string(Some(value.as_str())),
        Some(Value::Number(value)) => Some(value.to_string()),
        _ => None,
    }
}

fn normalize_identity_role(value: Option<&str>) -> String {
    normalize_optional_string(value)
        .map(|role| role.to_lowercase())
        .unwrap_or_else(|| "user".to_string())
}

fn normalize_identity_groups(values: &[String], role: &str) -> Vec<String> {
    normalise_groups(values, role)
}

fn normalize_identity_active_team(value: Option<Value>) -> Option<Value> {
    match value {
        Some(Value::Object(mut payload)) => {
            let team_id = json_value_to_nonempty_string(payload.get("team_id"))
                .or_else(|| json_value_to_nonempty_string(payload.get("id")));
            let Some(team_id) = team_id else {
                return None;
            };
            payload.insert("team_id".to_string(), Value::String(team_id));
            Some(Value::Object(payload))
        }
        Some(Value::String(team_id)) => {
            let team_id = team_id.trim();
            (!team_id.is_empty()).then(|| json!({ "team_id": team_id }))
        }
        _ => None,
    }
}

fn normalize_identity_count(value: Option<i64>, default: i64) -> i64 {
    value.unwrap_or(default).max(0)
}

fn build_auth_user(
    username: String,
    access_token: Option<String>,
    role: Option<String>,
    groups: Vec<String>,
    email: Option<String>,
    active_team: Option<Value>,
    team_count: Option<i64>,
    pending_invitation_count: Option<i64>,
    is_admin: Option<bool>,
    raw_service_access: Option<Value>,
    override_authenticated_grants: &[(&str, &str)],
) -> AuthUser {
    let username = username.trim().to_string();
    let role = normalize_identity_role(role.as_deref());
    let groups = normalize_identity_groups(&groups, &role);
    let active_team = normalize_identity_active_team(active_team);
    let team_count =
        normalize_identity_count(team_count, if active_team.is_some() { 1 } else { 0 });
    let pending_invitation_count = normalize_identity_count(pending_invitation_count, 0);
    let is_admin =
        is_admin.unwrap_or_else(|| role == "admin" || groups.iter().any(|group| group == "admin"));
    let service_access = resolve_service_access(
        raw_service_access.as_ref().filter(|value| !value.is_null()),
        true,
        &role,
        &groups,
        is_admin,
        override_authenticated_grants,
    );
    AuthUser {
        username,
        access_token: normalize_optional_string(access_token.as_deref()),
        role,
        groups,
        email: normalize_optional_string(email.as_deref()),
        active_team,
        team_count,
        pending_invitation_count,
        is_admin,
        service_access,
    }
}

fn auth_identity_payload(user: &AuthUser) -> Value {
    json!({
        "user": user.username.clone(),
        "username": user.username.clone(),
        "role": user.role.clone(),
        "groups": user.groups.clone(),
        "email": user.email.clone(),
        "active_team": user.active_team.clone(),
        "team_count": user.team_count,
        "pending_invitation_count": user.pending_invitation_count,
        "is_admin": user.is_admin,
        "service_access": user.service_access.clone(),
        "visible_services": user.visible_services(),
    })
}

fn authenticated_identity_payload(user: &AuthUser) -> Value {
    let mut payload = auth_identity_payload(user);
    if let Value::Object(map) = &mut payload {
        map.insert("authenticated".to_string(), Value::Bool(true));
    }
    payload
}

fn login_success_payload(user: &AuthUser) -> Value {
    let mut payload = authenticated_identity_payload(user);
    if let Value::Object(map) = &mut payload {
        map.insert("ok".to_string(), Value::Bool(true));
        if let Some(access_token) = user.access_token.as_ref() {
            map.insert(
                "access_token".to_string(),
                Value::String(access_token.clone()),
            );
        }
    }
    payload
}

async fn store_browser_session(
    state: &AppState,
    jar: CookieJar,
    user: &AuthUser,
) -> anyhow::Result<(CookieJar, String)> {
    let session_id = new_session_id();
    let expires_at = now_ts() + state.auth.session_ttl_secs;
    state
        .session_store
        .put(
            &session_id,
            &SessionRecord {
                username: user.username.clone(),
                expires_at,
                access_token: user.access_token.clone(),
                identity: user.session_identity(),
            },
        )
        .await?;
    let cookie = session_cookie(
        &session_id,
        state.auth.session_ttl_secs,
        state.auth.session_cookie_secure,
    );
    Ok((jar.add(cookie), session_id))
}

#[derive(Deserialize)]
struct StatusQuery {
    addr: Option<String>,
}

#[derive(Deserialize)]
struct TokenLedgerQuery {
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct SnapshotQuery {
    addr: Option<String>,
    network_id: Option<String>,
    node_id: Option<String>,
    projection: Option<String>,
    display_mode: Option<String>,
    max_nodes: Option<usize>,
    max_edges: Option<usize>,
    region_min_x: Option<f64>,
    region_min_y: Option<f64>,
    region_min_z: Option<f64>,
    region_max_x: Option<f64>,
    region_max_y: Option<f64>,
    region_max_z: Option<f64>,
}

#[derive(Deserialize, Default)]
struct RuntimeWorkspaceSnapshotQuery {
    owner: Option<String>,
    if_saved_after_ms: Option<u64>,
    projection: Option<String>,
    display_mode: Option<String>,
    max_nodes: Option<usize>,
    max_edges: Option<usize>,
    region_min_x: Option<f64>,
    region_min_y: Option<f64>,
    region_min_z: Option<f64>,
    region_max_x: Option<f64>,
    region_max_y: Option<f64>,
    region_max_z: Option<f64>,
}

fn resolve_display_region(
    min_x: Option<f64>,
    min_y: Option<f64>,
    min_z: Option<f64>,
    max_x: Option<f64>,
    max_y: Option<f64>,
    max_z: Option<f64>,
) -> Result<Option<AxisAlignedBox>, String> {
    let values = [min_x, min_y, min_z, max_x, max_y, max_z];
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    if values.iter().any(Option::is_none) {
        return Err("a spatial tile requires all six region_min/max coordinates".to_owned());
    }
    let region = AxisAlignedBox {
        min: Vec3 {
            x: min_x.unwrap(),
            y: min_y.unwrap(),
            z: min_z.unwrap(),
        },
        max: Vec3 {
            x: max_x.unwrap(),
            y: max_y.unwrap(),
            z: max_z.unwrap(),
        },
    };
    region
        .validate()
        .map_err(|error| format!("invalid spatial tile: {error}"))?;
    Ok(Some(region))
}

#[derive(Deserialize, Default)]
struct RuntimeWorkspaceTopologyQuery {
    owner: Option<String>,
    max_nodes: Option<usize>,
    max_edges: Option<usize>,
}

#[derive(Deserialize, Default)]
struct RuntimeWorkspaceOwnerQuery {
    owner: Option<String>,
}

#[derive(Deserialize)]
struct ActivityQuery {
    addr: Option<String>,
    network_id: Option<String>,
    node_id: Option<String>,
}

#[derive(Deserialize)]
struct UpdateNetworkPayload {
    addr: Option<String>,
    network_id: String,
    config_json: Option<String>,
    neuron_model: Option<String>,
    learning_rule: Option<String>,
}

#[derive(Deserialize)]
struct ControlNetworkPayload {
    addr: Option<String>,
    network_id: String,
    action: String,
}

#[derive(Deserialize)]
struct ExportQuery {
    addr: Option<String>,
    network_id: Option<String>,
    owner: Option<String>,
    format: String,
}

#[derive(Deserialize)]
struct AerInjectPayload {
    addr: Option<String>,
    network_id: String,
    node_id: Option<String>,
    /// Stable producer session identity for retry-safe placement-aware ingress.
    session_id: Option<String>,
    step_index: Option<i64>,
    time_ms: Option<f32>,
    dt_ms: Option<f32>,
    aer_base: Option<u32>,
    aer_payload_hex: Option<String>,
    spike_indices: Option<Vec<u32>>,
    input_values: Option<Vec<f32>>,
    spike_io: Option<SpikeIoConfig>,
    is_backward: Option<bool>,
}

#[derive(Deserialize)]
struct AerInferencePayload {
    network_id: String,
    node_id: Option<String>,
    step_index: Option<i64>,
    time_ms: Option<f32>,
    dt_ms: Option<f32>,
    aer_base: Option<u32>,
    aer_payload_hex: Option<String>,
    spike_indices: Option<Vec<u32>>,
    input_values: Option<Vec<f32>>,
    spike_io: Option<SpikeIoConfig>,
    is_backward: Option<bool>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
struct AerStreamQuery {
    addr: Option<String>,
    network_id: Option<String>,
    node_id: Option<String>,
    step_index: Option<i64>,
    aer_base: Option<u32>,
    is_backward: Option<bool>,
}

#[derive(Deserialize)]
struct AerStreamFrame {
    network_id: Option<String>,
    node_id: Option<String>,
    step_index: Option<i64>,
    time_ms: Option<f32>,
    dt_ms: Option<f32>,
    aer_base: Option<u32>,
    aer_payload_hex: Option<String>,
    spike_indices: Option<Vec<u32>>,
    input_values: Option<Vec<f32>>,
    spike_io: Option<SpikeIoConfig>,
    is_backward: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum LlmMirrorDirection {
    Input,
    Output,
}

#[derive(Deserialize)]
struct LlmMirrorPayload {
    request_id: String,
    conversation_id: String,
    workflow: String,
    role: String,
    direction: LlmMirrorDirection,
    provider: Option<String>,
    model: Option<String>,
    request_category: Option<String>,
    system: Option<String>,
    prompt_text: Option<String>,
    text: String,
    #[serde(default)]
    message_roles: Vec<String>,
    aer_base: u32,
    output_base: u32,
    aer_payload_hex: String,
    #[serde(default)]
    sensory_spikes: Vec<u8>,
    network_id: Option<String>,
    node_id: Option<String>,
    #[serde(default)]
    request_candidate_reply: bool,
}

#[derive(Serialize)]
struct LlmMirrorCandidateResponse {
    reply_text: Option<String>,
    confidence: Option<f64>,
    usable: bool,
    source: Option<String>,
    output_spike_indices: Vec<u32>,
    output_aer_payload_hex: Option<String>,
    decoder_version: u64,
    decoder_mapped_neurons: usize,
    network_neurons: u64,
}

#[derive(Serialize)]
struct LlmMirrorStimulusResponse {
    attempted: bool,
    accepted_batches: usize,
    target: Option<String>,
    network_id: Option<String>,
    error: Option<String>,
    output_step_index: Option<u64>,
    output_spike_indices: Vec<u32>,
    output_aer_payload_hex: Option<String>,
    /// The response window the output was read over; absent when no output
    /// owner was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    output_window: Option<OutputWindowSummary>,
}

#[derive(Serialize)]
struct LlmMirrorResponseBody {
    accepted: bool,
    request_id: String,
    conversation_id: String,
    direction: LlmMirrorDirection,
    text_chars: usize,
    spike_count: usize,
    aer_payload_hex: String,
    candidate: Option<LlmMirrorCandidateResponse>,
    stimulation: Option<LlmMirrorStimulusResponse>,
}

#[derive(Serialize)]
struct LlmMirrorRecord {
    recorded_at: u64,
    actor: String,
    actor_role: String,
    actor_groups: Vec<String>,
    request_id: String,
    conversation_id: String,
    workflow: String,
    role: String,
    direction: LlmMirrorDirection,
    provider: Option<String>,
    model: Option<String>,
    request_category: Option<String>,
    system: Option<String>,
    prompt_text: Option<String>,
    text: String,
    message_roles: Vec<String>,
    aer_base: u32,
    output_base: u32,
    aer_payload_hex: String,
    sensory_spikes: Vec<u8>,
    stimulation: LlmMirrorStimulusResponse,
    candidate: Option<LlmMirrorCandidateResponse>,
}

#[derive(Deserialize)]
struct LoginPayload {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct SignupPayload {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct OidcExchangePayload {
    access_token: Option<String>,
    id_token: Option<String>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct AccessExchangePayload {
    access_token: Option<String>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct UserConfigPayload {
    config: serde_json::Value,
}

#[derive(Serialize)]
struct AuthModeResponse {
    mode: String,
    allow_signup: bool,
    central_auth: bool,
}

#[derive(Serialize)]
struct UiConfigResponse {
    default_orchestrator: Option<String>,
    default_network: Option<String>,
    default_node: Option<String>,
    default_runtime_user: Option<String>,
    shared_login_url: Option<String>,
    token_vault_url: Option<String>,
    buy_tokens_url: Option<String>,
    billing_dashboard_url: Option<String>,
    billing_admin_url: Option<String>,
    neuron_daily_rate: i64,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpContext {
    request_id: String,
    idempotency_key: String,
    expected_resource_version: u64,
    observed_leader_term: u64,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpOperationRequest {
    principal_id: String,
    brain_id: String,
    /// The generated browser client sends the stable enum name. Accepting the
    /// numeric protobuf value as well keeps the HTTP gateway compatible with
    /// generated clients that use protobuf JSON mappings.
    kind: Value,
    context: ManagementHttpContext,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpStatusQuery {
    brain_id: String,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpOperationQuery {
    brain_id: String,
    observed_leader_term: u64,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpMigrationCommand {
    principal_id: String,
    command_json: String,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpMigrationAdvance {
    principal_id: String,
    transition_json: String,
    brain_id: u64,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpMigrationCancel {
    principal_id: String,
    brain_id: u64,
    operation_id: u64,
    observed_leader_term: u64,
    expected_resource_version: u64,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct ManagementHttpMigrationQuery {
    brain_id: u64,
    observed_leader_term: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PeripheralInputGrantConfig {
    principal: String,
    brain_id: String,
}

#[derive(Debug, Deserialize)]
struct PeripheralSessionCreatePayload {
    brain_id: String,
    local_consent: bool,
    #[serde(default = "default_peripheral_session_ttl")]
    ttl_secs: u64,
}

fn simulation_ingress_principals_from_env() -> anyhow::Result<HashSet<String>> {
    let Some(raw) = env_opt("NM_SIMULATION_INGRESS_PRINCIPALS") else {
        return Ok(HashSet::new());
    };
    parse_simulation_ingress_principals(&raw)
}

fn parse_simulation_ingress_principals(raw: &str) -> anyhow::Result<HashSet<String>> {
    let mut principals = HashSet::new();
    for principal in raw
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if principal.len() > 256 {
            anyhow::bail!("simulation ingress principals must be at most 256 bytes");
        }
        principals.insert(principal.to_owned());
        if principals.len() > 64 {
            anyhow::bail!("NM_SIMULATION_INGRESS_PRINCIPALS exceeds the 64-principal bound");
        }
    }
    Ok(principals)
}

fn is_simulation_ingress_principal(user: &AuthUser, principals: &HashSet<String>) -> bool {
    user.role == "service_account" && principals.contains(&user.username)
}

const fn default_peripheral_session_ttl() -> u64 {
    300
}

fn peripheral_input_grants_from_env() -> anyhow::Result<Vec<(String, String)>> {
    let Some(raw) = env_opt("NM_PERIPHERAL_INPUT_GRANTS_JSON") else {
        return Ok(Vec::new());
    };
    parse_peripheral_input_grants_json(&raw)
}

fn parse_peripheral_input_grants_json(raw: &str) -> anyhow::Result<Vec<(String, String)>> {
    let configured: Vec<PeripheralInputGrantConfig> = serde_json::from_str(&raw)
        .context("NM_PERIPHERAL_INPUT_GRANTS_JSON must be a JSON array of scoped grants")?;
    if configured.len() > 1024 {
        anyhow::bail!("NM_PERIPHERAL_INPUT_GRANTS_JSON exceeds the 1024-grant bound");
    }
    configured
        .into_iter()
        .map(|grant| {
            let principal = grant.principal.trim();
            let brain_id = grant.brain_id.trim();
            if principal.is_empty()
                || principal.len() > 256
                || brain_id.is_empty()
                || brain_id.len() > 256
            {
                anyhow::bail!(
                    "peripheral input grants require bounded principal and brain_id values"
                );
            }
            Ok((principal.to_owned(), brain_id.to_owned()))
        })
        .collect()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // --all-features links reqwest's aws-lc-rs and tonic's ring backend in
    // this process. Select the provider explicitly before the first TLS
    // handshake instead of relying on rustls process-global auto-detection.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut args = Args::parse();
    apply_env_overrides(&mut args);
    let fpv_job_root = env_opt("NM_FPV_JOB_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data/fpv-jobs"));
    if args.fpv_workers_only {
        fpv_jobs::worker_loop(fpv_job_root).await;
        return Ok(());
    }
    if let Some(token) = args
        .orchestrator_bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        unsafe { std::env::set_var("NM_ORCHESTRATOR_BEARER_TOKEN", token) };
    }
    validate_production_web_auth(&args)?;
    let auth_mode_val = AuthMode::parse(&args.auth_mode).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown --auth-mode '{}': use none, local or oidc",
            args.auth_mode.trim()
        )
    })?;
    let insecure_flag = args.insecure_allow_unauthenticated;
    let insecure_allow_unauthenticated =
        insecure_flag || env_bool(&[INSECURE_ALLOW_UNAUTHENTICATED_ENV]).unwrap_or(false);
    if check_unauthenticated_listen(auth_mode_val, &args.listen, insecure_allow_unauthenticated)? {
        eprintln!(
            "[web_ui] WARNING: --auth-mode none on {} ({}): every caller that reaches this listener gets aarnn:control. Local development and lab networks only.",
            args.listen,
            if insecure_flag {
                "--insecure-allow-unauthenticated"
            } else {
                INSECURE_ALLOW_UNAUTHENTICATED_ENV
            }
        );
    }
    let central_auth = match args.central_auth_api_base.clone() {
        Some(base_url) if !base_url.trim().is_empty() => Some(Arc::new(
            CentralAuthClient::new(
                base_url,
                Duration::from_secs(args.central_auth_timeout_secs.max(1)),
            )?
            .with_session_cache_ttl(Duration::from_secs(args.central_auth_cache_ttl_secs)),
        )),
        _ => None,
    };
    let billing = match args.billing_api_base.clone() {
        Some(base_url) if !base_url.trim().is_empty() => Some(Arc::new(CentralTokenClient::new(
            base_url,
            Duration::from_secs(args.billing_timeout_secs.max(1)),
        )?)),
        _ => None,
    };
    let central_auth_enabled = central_auth.is_some();
    let auth_root = std::path::Path::new(&args.users_file)
        .parent()
        .map(|path| path.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("data/auth"));
    let session_store = Arc::new(FileSessionStore::new(auth_root.join("sessions")));
    let oidc_pending_store = Arc::new(FileOidcPendingStore::new(auth_root.join("oidc-pending")));
    let users_lock = acquire_lease_with_timeout(
        users_lock_path(&args.users_file),
        Duration::from_secs(5),
        Duration::from_millis(25),
    )
    .await?;
    let mut users = UserStore::load(&args.users_file).await;

    if auth_mode_val == AuthMode::Local && !central_auth_enabled {
        if let (Some(user), Some(pass)) = (args.local_user.as_deref(), args.local_pass.as_deref()) {
            let hash = hash_password(pass)?;
            let existing = users.find_by_username_mut(user);
            match existing {
                Some(rec) => {
                    rec.password_hash = Some(hash);
                }
                None => {
                    users.users.push(UserRecord {
                        username: user.to_string(),
                        password_hash: Some(hash),
                        oidc_subject: None,
                        oidc_issuer: None,
                        email: None,
                        created_at: now_ts(),
                        config: None,
                    });
                }
            }
            let _ = users.save(&args.users_file).await;
        }
    }
    drop(users_lock);

    let oidc = if auth_mode_val == AuthMode::Oidc {
        let issuer = args
            .oidc_issuer
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing --oidc-issuer"))?;
        let client_id = args
            .oidc_client_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing --oidc-client-id"))?;
        let client_secret = args
            .oidc_client_secret
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing --oidc-client-secret"))?;
        let redirect_url = args
            .oidc_redirect_url
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing --oidc-redirect-url"))?;

        let http_client = reqwest::ClientBuilder::new()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let provider_metadata =
            CoreProviderMetadata::discover_async(IssuerUrl::new(issuer.clone())?, &http_client)
                .await?;
        let client: OidcClient = CoreClient::from_provider_metadata(
            provider_metadata,
            ClientId::new(client_id),
            Some(ClientSecret::new(client_secret)),
        )
        .set_redirect_uri(RedirectUrl::new(redirect_url)?);

        Some(OidcConfig {
            client,
            http_client,
            issuer,
            pending: oidc_pending_store,
        })
    } else {
        None
    };

    let auth = AuthConfig {
        mode: auth_mode_val,
        users_file: args.users_file.clone(),
        allow_signup: args.allow_signup && !central_auth_enabled,
        session_ttl_secs: args.session_ttl_secs,
        session_cookie_secure: args.session_cookie_secure,
        oidc,
        central: central_auth,
        billing,
    };

    let chain = match args.nmchain_api_base.clone() {
        Some(base_url) if !base_url.trim().is_empty() => Some(Arc::new(NmChainClient::new(
            base_url,
            args.nmchain_app_id
                .clone()
                .unwrap_or_else(|| "aarnn".to_string()),
            args.nmchain_api_token.clone(),
            Duration::from_secs(args.nmchain_timeout_secs.max(1)),
        )?)),
        _ => None,
    };
    let token_pricing = TokenPricing::from_env();
    let commerce = CommerceConfig {
        shared_login_url: args.shared_login_url.clone(),
        token_vault_url: args.token_vault_url.clone(),
        buy_tokens_url: args
            .token_vault_url
            .as_deref()
            .map(|url| append_query_param(url, "action", "add")),
        billing_dashboard_url: args.billing_dashboard_url.clone(),
        billing_admin_url: args.billing_admin_url.clone(),
    };
    let cors = CorsConfig {
        allowed_origins: cors_allowed_origins_from_env(),
    };
    let peripheral_input_grants = peripheral_input_grants_from_env()?;
    let simulation_ingress_principals = simulation_ingress_principals_from_env()?;

    // The browser management client is enabled only when an explicit
    // persisted orchestrator state path is supplied. This keeps the
    // compatibility UI from silently becoming a direct worker-control proxy.
    let management = match env_opt("NM_MANAGEMENT_STATE_PATH") {
        Some(path) => {
            let mut policy = Policy::default();
            for principal in env_opt("NM_MANAGEMENT_PRINCIPALS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|principal| !principal.is_empty())
            {
                for capability in [
                    ManagementCapability::Read,
                    ManagementCapability::Operate,
                    ManagementCapability::Reset,
                    ManagementCapability::Export,
                ] {
                    policy.grant(principal, capability);
                }
            }
            for (principal, brain_id) in &peripheral_input_grants {
                policy.grant_for_brain(
                    principal.clone(),
                    brain_id.clone(),
                    ManagementCapability::PeripheralInput,
                );
            }
            let leader_term = env_opt("NM_LEASE_TERM")
                .and_then(|value| value.parse().ok())
                .and_then(|value| aarnn_rust::deterministic::LeaseTerm::new(value).ok())
                .unwrap_or(aarnn_rust::deterministic::LeaseTerm::INITIAL);
            Some(Arc::new(StdMutex::new(
                PersistedManagementOrchestrator::open(path, leader_term, policy)?,
            )))
        }
        None => None,
    };

    let runtime = RuntimeManager::new(RuntimeConfig {
        root_dir: std::path::PathBuf::from(&args.runtime_root),
        tick_interval_ms: args.runtime_tick_ms.max(1),
        initial_reconcile_delay_ms: env_opt("NM_RUNTIME_STARTUP_RECONCILE_DELAY_MS")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(10_000),
        local_worker_limit: if args.runtime_workers == 0 {
            aarnn_rust::affinity::process_parallelism().max(1)
        } else {
            args.runtime_workers.max(1)
        },
        max_loaded_workspaces: aarnn_rust::runtime::max_loaded_workspaces_from_env(),
        resume_existing_workspaces: env_bool(&[
            "NM_RUNTIME_RESUME_EXISTING_WORKSPACES",
            "NM_WEB_UI_RESUME_EXISTING_WORKSPACES",
            "AARNN_RUNTIME_RESUME_EXISTING_WORKSPACES",
        ])
        .unwrap_or(true),
        autosave_steps: args.runtime_autosave_steps.max(1),
        autosave_min_interval_ms: aarnn_rust::runtime::autosave_min_interval_ms_from_env(),
        manifest_persist_interval_ms: aarnn_rust::runtime::manifest_persist_interval_ms_from_env(),
        continuum: aarnn_rust::runtime::ContinuumAutoscalerConfig::from_env(),
        reconcile_interval_ms: env_opt("NM_RUNTIME_RECONCILE_INTERVAL_MS")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1000),
        autoscaler_interval_ms: env_opt("NM_RUNTIME_AUTOSCALER_INTERVAL_MS")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(2000),
        orchestrator_addr: args.orchestrator.clone(),
    })
    .await?;

    let tenancy = EntitlementClient::from_env()?.map(Arc::new);
    if tenancy.is_some() {
        eprintln!(
            "[web_ui] hosted tenancy enabled: runtime workspaces are bounded by subscription entitlements"
        );
    }

    let cluster_targets = ClusterTargetPolicy::new(
        args.orchestrator.as_deref(),
        args.allowed_orchestrators.iter().map(String::as_str),
    )
    .map_err(|error| anyhow::anyhow!("invalid orchestrator allow-list: {error}"))?;
    let mirror_peers = mirror_peers_from_args(&args.mirror_activity_peers)
        .map_err(|error| anyhow::anyhow!("invalid --mirror-activity-peers: {error}"))?;
    if let Some(peers) = &mirror_peers {
        eprintln!(
            "[web_ui] llm mirror peers: {} (merged into simulation deferral and /api/activity; unreadable peers fail open)",
            peers.peers().join(", ")
        );
    }
    if args.export_mirror_activity {
        eprintln!(
            "[web_ui] exporting llm mirror state on {} for peer gateways",
            mirror_peers::EXPORT_PATH
        );
    }
    // Kept for the shutdown path below: the state owns the other handle.
    let runtime_for_shutdown = runtime.clone();
    let agentic_state = agentic::AgenticState::from_env(&args.listen, auth.mode != AuthMode::None);
    let trusted_proxies = TrustedProxies::parse(env_opt("NM_WEB_UI_TRUSTED_PROXIES").as_deref())
        .map_err(|error| anyhow::anyhow!("invalid NM_WEB_UI_TRUSTED_PROXIES: {error}"))?;
    if auth_mode_val == AuthMode::None && !listen_is_loopback(&args.listen) {
        eprintln!(
            "[web_ui] WARNING: --auth-mode none on {}: every caller that reaches this listener gets aarnn:control. Use --auth-mode oidc or local (with central auth) for anything beyond a trusted lab network.",
            args.listen
        );
    }
    let state = Arc::new(AppState {
        // The canonical form, so the browser's default target matches the
        // allow-list entry exactly.
        default_orchestrator: cluster_targets.default_target().map(str::to_owned),
        cluster_targets,
        default_network: args
            .default_network
            .or_else(|| env_opt("NM_WEB_UI_DEFAULT_NETWORK")),
        default_node: args
            .default_node
            .or_else(|| env_opt("NM_WEB_UI_DEFAULT_NODE")),
        default_runtime_user: env_opt("NM_WEB_UI_DEFAULT_RUNTIME_USER"),
        trusted_proxies,
        auth,
        cors,
        users: Arc::new(RwLock::new(users)),
        session_store,
        runtime,
        management,
        peripheral_sessions: Arc::new(StdMutex::new(PeripheralSessionRegistry::default())),
        configured_peripheral_input_grants: peripheral_input_grants.iter().cloned().collect(),
        simulation_ingress_principals,
        migration_journals: Arc::new(StdMutex::new(BTreeMap::new())),
        chain,
        token_pricing,
        commerce,
        llm_output_vocab: Arc::new(RwLock::new(load_dynamic_output_decoder())),
        llm_mirror_activity: Arc::new(MirrorActivity::new(Duration::from_millis(
            args.simulation_mirror_hold_ms,
        ))),
        mirror_peers,
        export_mirror_activity: args.export_mirror_activity,
        activity_targets: Arc::new(ActivityTargetsCache::new(
            ACTIVITY_TARGETS_TTL,
            ACTIVITY_TARGETS_MAX_ENTRIES,
        )),
        fpv_job_root: fpv_job_root.clone(),
        tenancy,
        agentic: agentic_state,
    });
    if !args.disable_fpv_workers {
        tokio::spawn(fpv_jobs::worker_loop(fpv_job_root));
    }

    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    // On SIGTERM or Ctrl-C: stop accepting connections, give in-flight
    // requests a short window (long-lived connections must not block the
    // save), then stop the runtime scheduler and save running workspaces.
    let stop_accepting = Arc::new(tokio::sync::Notify::new());
    let stop_signal = stop_accepting.clone();
    let mut server = tokio::spawn(async move {
        serve_app(listener, app, async move { stop_signal.notified().await }).await
    });
    tokio::select! {
        result = &mut server => {
            result??;
            return Ok(());
        }
        _ = shutdown_signal() => {}
    }
    eprintln!("[web_ui] shutdown requested: draining requests and saving running workspaces");
    stop_accepting.notify_one();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), &mut server).await;
    runtime_for_shutdown.shutdown().await;
    eprintln!("[web_ui] shutdown complete");
    Ok(())
}

/// Resolves on SIGTERM (Kubernetes, systemd) or Ctrl-C.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

/// Serves the app with each connection's peer address available to
/// middleware as `ConnectInfo<SocketAddr>` (used by [`TrustedProxies`]),
/// until `shutdown` resolves.
async fn serve_app(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Whether a `--listen` address binds only the loopback interface.
fn listen_is_loopback(listen: &str) -> bool {
    listen
        .parse::<SocketAddr>()
        .is_ok_and(|addr| addr.ip().is_loopback())
        || listen
            .rsplit_once(':')
            .is_some_and(|(host, _)| host.eq_ignore_ascii_case("localhost"))
}

/// Builds the complete HTTP surface: static assets, OIDC endpoints and the
/// `/api` router behind [`api_auth_middleware`].
///
/// Kept separate from `main` so router-level tests exercise exactly the
/// routing, nesting and middleware order that production serves.
fn build_app(state: Arc<AppState>) -> Router {
    let upload_limit = DefaultBodyLimit::max(upload_body_limit());
    let data_limit = DefaultBodyLimit::max(data_body_limit());
    let api = Router::new()
        .route("/openapi.json", get(openapi_json))
        .route("/config", get(api_config))
        .route("/auth/mode", get(auth_mode_handler))
        .route("/me", get(me))
        .route("/login", post(login))
        .route("/signup", post(signup))
        .route("/logout", post(logout))
        .route("/tokens", get(tokens_balance))
        .route("/tokens/ledger", get(tokens_ledger))
        .route("/user/config", get(get_user_config).post(set_user_config))
        .route("/runtime/status", get(runtime_status))
        .route("/runtime/resources", get(runtime_resources))
        .route(
            "/runtime/workspaces",
            get(runtime_workspaces)
                .post(create_runtime_workspace)
                .layer(upload_limit),
        )
        .route(
            "/runtime/workspaces/{workspace_id}",
            get(runtime_workspace_detail).delete(delete_runtime_workspace),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/snapshot",
            get(runtime_workspace_snapshot),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/activity",
            get(runtime_workspace_activity),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/topology",
            get(runtime_workspace_topology),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/control",
            post(control_runtime_workspace),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/import",
            post(import_runtime_workspace).layer(upload_limit),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/import/cancel",
            post(cancel_runtime_workspace_import),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/export",
            get(export_runtime_workspace),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/aer/inject",
            post(runtime_workspace_aer_inject).layer(data_limit),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/aer/output",
            get(runtime_workspace_aer_output),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/peripheral-grants",
            get(runtime_workspace_peripheral_grants).post(grant_runtime_workspace_peripheral),
        )
        .route(
            "/runtime/workspaces/{workspace_id}/peripheral-grants/{principal}",
            axum::routing::delete(revoke_runtime_workspace_peripheral),
        )
        .route("/runtime/tenancy", get(runtime_tenancy_status))
        .route("/management/status", get(management_http_status))
        .route("/management/operations", post(management_http_submit))
        .route(
            "/management/migrations",
            post(management_http_submit_migration),
        )
        .route(
            "/management/migrations/advance",
            post(management_http_advance_migration),
        )
        .route(
            "/management/migrations/cancel",
            post(management_http_cancel_migration),
        )
        .route(
            "/management/migrations/{operation_id}",
            get(management_http_get_migration),
        )
        .route("/operations/{operation_id}", get(management_http_operation))
        .route(
            "/fpv/jobs",
            get(fpv_list_jobs).post(fpv_submit_job).layer(data_limit),
        )
        .route("/fpv/jobs/{job_id}", get(fpv_get_job))
        .route("/fpv/jobs/{job_id}/cancel", post(fpv_cancel_job))
        .route("/fpv/jobs/{job_id}/retry", post(fpv_retry_job))
        .route("/fpv/jobs/{job_id}/video", get(fpv_download_video))
        .route(
            "/peripheral/sessions",
            get(get_peripheral_session)
                .post(create_peripheral_session)
                .delete(revoke_peripheral_session),
        )
        .route("/status", get(status))
        .route("/snapshot", get(snapshot))
        .route("/cluster_snapshot", get(cluster_snapshot))
        .route("/activity", get(activity))
        .route("/export", get(export))
        .route("/aer/inject", post(aer_inject).layer(data_limit))
        .route(
            "/simulation/aer/inject",
            post(aer_simulation_inject).layer(data_limit),
        )
        .route("/aer/infer", post(aer_infer).layer(data_limit))
        // Reads its body as a stream, which `DefaultBodyLimit` does not
        // bound: the handler enforces `data_body_limit` itself.
        .route("/aer/stream", post(aer_stream))
        .route("/llm/mirror", post(llm_mirror).layer(data_limit))
        .route("/update_network", post(update_network).layer(upload_limit))
        .route("/control_network", post(control_network))
        .merge(agentic::routes(&state.agentic))
        .merge(neuro_explorer::routes())
        .merge(neuro_explorer_phase2::routes())
        // The default for every route above without a limit of its own (a
        // route's own layer is applied after this one, so it wins).
        .layer(DefaultBodyLimit::max(api_body_limit()))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            api_auth_middleware,
        ));

    let mut app = Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/visualization-policy.js", get(visualization_policy_js))
        .route("/service-access.js", get(service_access_js))
        .route("/management-client.generated.js", get(management_client_js))
        .route("/aer-transport.js", get(aer_transport_js))
        .route("/sim/webgl", get(webgl_sim_html))
        .route("/webgl-sim.js", get(webgl_sim_js))
        .route("/webgl-world.js", get(webgl_world_js))
        .route("/sim-content.generated.js", get(sim_content_js))
        .route("/shell.js", get(shell_js))
        .route("/experiment-chat.js", get(experiment_chat_js))
        .route("/neuro-explorer.js", get(neuro_explorer_js))
        .route("/style.css", get(style_css))
        .route("/docs", get(docs_page))
        .route("/docs/", get(docs_page))
        .route("/docs/swagger", get(swagger_page))
        .route("/docs/swagger/", get(swagger_page))
        .route("/auth/access/exchange", post(access_exchange))
        .route("/auth/oidc/login", get(oidc_login))
        .route("/auth/oidc/callback", get(oidc_callback))
        .route("/auth/oidc/exchange", post(oidc_exchange));
    // Opt-in and outside `/api`: a gateway that does not export (the public
    // web UI) does not serve the path at all, so it is 404 there.
    if state.export_mirror_activity {
        app = app.route(mirror_peers::EXPORT_PATH, get(export_mirror_activity));
    }
    app.nest("/api", api)
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            cors_middleware,
        ))
}

/// Builds the peer reader for `--mirror-activity-peers`, or `None` when no
/// peers are configured. Each entry must be a bare `http(s)://host:port`.
fn mirror_peers_from_args(raw: &[String]) -> Result<Option<Arc<MirrorPeers>>, String> {
    let mut peers = Vec::new();
    for entry in raw.iter().map(|entry| entry.trim()) {
        if entry.is_empty() {
            continue;
        }
        let peer = canonical_cluster_target(entry)?;
        if !peers.contains(&peer) {
            peers.push(peer);
        }
    }
    if peers.is_empty() {
        return Ok(None);
    }
    MirrorPeers::new(peers).map(|peers| Some(Arc::new(peers)))
}

#[derive(Deserialize)]
struct MirrorActivityExportQuery {
    network_id: Option<String>,
}

/// `GET /internal/llm-mirror/activity?network_id=...`: this gateway's own
/// mirror state for peer gateways (`mirror_peers`). Served only with
/// `--export-mirror-activity`.
///
/// No user auth: the answer is timing only (whether an exchange holds the
/// network, and for how long), the route is opt-in, and production enables
/// it only on the ClusterIP control API, which has no ingress. As a second
/// guard, a request that carries proxy forwarding headers (an ingress
/// controller always adds them) is answered 404, so the route stays
/// unreachable from outside even if the flag were set on a public process.
/// Only local state is exported, never a merge with this gateway's own
/// peers, so two gateways may list each other without a loop.
async fn export_mirror_activity(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<MirrorActivityExportQuery>,
) -> Response {
    if ["forwarded", "x-forwarded-for", "x-real-ip"]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let network_id = query.network_id.as_deref().map(str::trim).unwrap_or("");
    if network_id.is_empty() || network_id.len() > mirror_peers::MAX_NETWORK_ID_BYTES {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "network_id is required and must be at most 256 bytes" })),
        )
            .into_response();
    }
    (
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(state.llm_mirror_activity.status(network_id)),
    )
        .into_response()
}

/// Mirror state for `network_id` as the simulation ingress and
/// `/api/activity` see it: this gateway's own exchanges merged with those of
/// any `--mirror-activity-peers`. A zero `--simulation-mirror-hold-ms`
/// disables deferral here, so peers are then not consulted either.
async fn llm_mirror_status(state: &AppState, network_id: &str) -> MirrorStatus {
    let local = state.llm_mirror_activity.status(network_id);
    match &state.mirror_peers {
        Some(peers) if state.llm_mirror_activity.enabled() => {
            peers.merged_status(local, network_id).await
        }
        _ => local,
    }
}

async fn index() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/index.html"))
}

async fn app_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/app.js"))
}

async fn visualization_policy_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (
        headers,
        include_str!("../../web_ui/visualization-policy.js"),
    )
}

async fn service_access_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/service-access.js"))
}

async fn management_client_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (
        headers,
        include_str!("../../web_ui/management-client.generated.js"),
    )
}

async fn aer_transport_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/aer-transport.js"))
}

async fn webgl_sim_html() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/webgl-sim.html"))
}

async fn webgl_sim_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/webgl-sim.js"))
}

async fn webgl_world_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/webgl-world.js"))
}

async fn sim_content_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (
        headers,
        include_str!("../../web_ui/sim-content.generated.js"),
    )
}

/// The experiment chat panel, or a no-op script while the agent routes are
/// off (`NM_AARNN_AGENTIC_HTTP` unset), so the page shows no launcher for
/// routes that are not served.
async fn experiment_chat_js(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    let body = if state.agentic.http_enabled() {
        include_str!("../../web_ui/experiment-chat.js")
    } else {
        "// The experiment chat is off on this server (NM_AARNN_AGENTIC_HTTP).\n"
    };
    (headers, body)
}

async fn shell_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/shell.js"))
}

async fn neuro_explorer_js() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/neuro-explorer.js"))
}

async fn style_css() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/css; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/style.css"))
}

async fn docs_page() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/docs.html"))
}

async fn swagger_page() -> impl IntoResponse {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    (headers, include_str!("../../web_ui/swagger.html"))
}

async fn openapi_json(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(build_openapi_spec(&state))
}

fn build_openapi_spec(state: &AppState) -> Value {
    let auth_mode = state.auth.mode.as_str();
    let default_orchestrator = state
        .default_orchestrator
        .clone()
        .unwrap_or_else(|| "(not configured)".to_string());
    let auth_note = format!(
        "Current runtime auth mode: `{}`. Protected endpoints require either the `nm_session` cookie or a Customers-issued bearer token, plus the relevant `service_access.aarnn` authorisation. \
Use `POST /api/login` (local mode) or OIDC endpoints to establish a session.",
        auth_mode
    );

    let mut spec = json!({
      "openapi": "3.0.3",
      "info": {
        "title": "Neuromorphic Web UI API",
        "version": "1.0.0",
        "description": format!(
          "API for orchestrator status, network control, snapshots, activity, export, and user configuration.\n\n{}\n\nDefault orchestrator configured on this server: `{}`.",
          auth_note,
          default_orchestrator
        )
      },
      "servers": [
        { "url": "/", "description": "Current web-ui origin" }
      ],
      "externalDocs": {
        "description": "Human-readable docs and usage guidance",
        "url": "/docs"
      },
      "tags": [
        { "name": "docs", "description": "API documentation endpoints" },
        { "name": "auth", "description": "Authentication and session endpoints" },
        { "name": "config", "description": "Web UI config bootstrap endpoints" },
        { "name": "user", "description": "Per-user persisted configuration" },
        { "name": "cluster", "description": "Cluster/system status and telemetry" },
        { "name": "network", "description": "Network snapshot/activity/control/update/export APIs" },
        { "name": "integration", "description": "Backend integration routes" },
        { "name": "oidc", "description": "OIDC browser and token exchange endpoints" }
      ],
      "components": {
        "securitySchemes": {
          "cookieAuth": {
            "type": "apiKey",
            "in": "cookie",
            "name": "nm_session",
            "description": "Session cookie set by /api/login or OIDC flow."
          },
          "bearerAuth": {
            "type": "http",
            "scheme": "bearer",
            "bearerFormat": "opaque",
            "description": "Customers-issued bearer token for backend integrations such as Gail."
          }
        },
        "schemas": {
          "ErrorResponse": {
            "type": "object",
            "properties": {
              "error": { "type": "string" }
            },
            "required": ["error"]
          },
          "ServiceAccessEntry": {
            "type": "object",
            "properties": {
              "service_key": { "type": "string" },
              "access_level": { "type": "string", "enum": ["none", "request", "observe", "use", "control"] },
              "public_access_level": { "type": "string", "enum": ["none", "request", "observe", "use", "control"] },
              "visible_access_level": { "type": "string", "enum": ["none", "request", "observe", "use", "control"] },
              "visible": { "type": "boolean" },
              "can_request": { "type": "boolean" },
              "can_observe": { "type": "boolean" },
              "can_use": { "type": "boolean" },
              "can_control": { "type": "boolean" }
            },
            "required": [
              "service_key",
              "access_level",
              "public_access_level",
              "visible_access_level",
              "visible",
              "can_request",
              "can_observe",
              "can_use",
              "can_control"
            ]
          },
          "AuthModeResponse": {
            "type": "object",
            "properties": {
              "mode": { "type": "string", "enum": ["none", "local", "oidc"] },
              "allow_signup": { "type": "boolean" },
              "central_auth": { "type": "boolean" }
            },
            "required": ["mode", "allow_signup", "central_auth"]
          },
          "UiConfigResponse": {
            "type": "object",
            "properties": {
              "default_orchestrator": { "type": "string", "nullable": true, "description": "Default gRPC orchestrator address." },
              "default_network": { "type": "string", "nullable": true, "description": "Network/brain ID selected by the simulator launcher." },
              "default_node": { "type": "string", "nullable": true, "description": "Optional node ID selected by the simulator launcher." },
              "default_runtime_user": { "type": "string", "nullable": true, "description": "Default runtime workspace namespace used for anonymous browser sessions." },
              "shared_login_url": { "type": "string", "nullable": true, "description": "Commercial NeuralMimicry login URL used for cross-product SSO handoff." },
              "token_vault_url": { "type": "string", "nullable": true, "description": "Commercial token vault URL." },
              "buy_tokens_url": { "type": "string", "nullable": true, "description": "Deep link to the token vault buy-more flow." },
              "billing_dashboard_url": { "type": "string", "nullable": true, "description": "Commercial billing dashboard URL." },
              "billing_admin_url": { "type": "string", "nullable": true, "description": "Commercial admin billing dashboard URL." },
              "neuron_daily_rate": { "type": "integer", "format": "int64", "description": "Projected token burn per neuron per day." }
            }
          },
          "MeResponse": {
            "type": "object",
            "properties": {
              "authenticated": { "type": "boolean" },
              "mode": { "type": "string", "nullable": true },
              "user": { "type": "string", "nullable": true },
              "username": { "type": "string", "nullable": true },
              "role": { "type": "string", "nullable": true },
              "groups": { "type": "array", "items": { "type": "string" } },
              "email": { "type": "string", "nullable": true },
              "active_team": { "type": "object", "nullable": true, "additionalProperties": true },
              "team_count": { "type": "integer", "format": "int64" },
              "pending_invitation_count": { "type": "integer", "format": "int64" },
              "is_admin": { "type": "boolean" },
              "service_access": {
                "type": "object",
                "additionalProperties": { "$ref": "#/components/schemas/ServiceAccessEntry" }
              },
              "visible_services": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["authenticated"]
          },
          "LoginPayload": {
            "type": "object",
            "properties": {
              "username": { "type": "string" },
              "password": { "type": "string", "format": "password" }
            },
            "required": ["username", "password"]
          },
          "SignupPayload": {
            "type": "object",
            "properties": {
              "username": { "type": "string" },
              "password": { "type": "string", "format": "password" }
            },
            "required": ["username", "password"]
          },
          "LoginResponse": {
            "type": "object",
            "properties": {
              "ok": { "type": "boolean" },
              "authenticated": { "type": "boolean" },
              "user": { "type": "string", "nullable": true },
              "username": { "type": "string", "nullable": true },
              "role": { "type": "string", "nullable": true },
              "groups": { "type": "array", "items": { "type": "string" } },
              "email": { "type": "string", "nullable": true },
              "active_team": { "type": "object", "nullable": true, "additionalProperties": true },
              "team_count": { "type": "integer", "format": "int64" },
              "pending_invitation_count": { "type": "integer", "format": "int64" },
              "is_admin": { "type": "boolean" },
              "service_access": {
                "type": "object",
                "additionalProperties": { "$ref": "#/components/schemas/ServiceAccessEntry" }
              },
              "visible_services": { "type": "array", "items": { "type": "string" } },
              "access_token": { "type": "string", "nullable": true }
            },
            "required": ["ok", "authenticated", "username"]
          },
          "SignupResponse": {
            "type": "object",
            "properties": {
              "ok": { "type": "boolean" }
            },
            "required": ["ok"]
          },
          "LogoutResponse": {
            "type": "object",
            "properties": {
              "ok": { "type": "boolean" }
            },
            "required": ["ok"]
          },
          "UserConfigPayload": {
            "type": "object",
            "properties": {
              "config": { "type": "object", "additionalProperties": true }
            },
            "required": ["config"]
          },
          "UserConfigResponse": {
            "type": "object",
            "properties": {
              "config": { "type": "object", "additionalProperties": true }
            },
            "required": ["config"]
          },
          "SuccessResponse": {
            "type": "object",
            "properties": {
              "success": { "type": "boolean" }
            },
            "required": ["success"]
          },
          "NodeStatus": {
            "type": "object",
            "properties": {
              "node_id": { "type": "string" },
              "address": { "type": "string" },
              "active_networks": { "type": "array", "items": { "type": "string" } },
              "cpu_usage": { "type": "number" },
              "total_ram": { "type": "integer", "format": "uint64" },
              "available_ram": { "type": "integer", "format": "uint64" },
              "num_gpus": { "type": "integer", "format": "uint32" },
              "num_tpus": { "type": "integer", "format": "uint32" },
              "num_fpgas": { "type": "integer", "format": "uint32" },
              "capacity_score": { "type": "number" },
              "desired_dt": { "type": "number" },
              "num_neurons": { "type": "integer", "format": "uint64" },
              "redundant_neurons": { "type": "integer", "format": "uint64" },
              "current_aarnn_depth": { "type": "integer", "format": "uint32" },
              "desired_aarnn_depth": { "type": "integer", "format": "uint32" },
              "avg_step_time_ms": { "type": "number" },
              "temperature_c": { "type": "number" },
              "ga_running": { "type": "boolean" },
              "ga_generation": { "type": "integer", "format": "uint32" },
              "ga_best_fitness": { "type": "number" },
              "ga_best_config_json": { "type": "string" },
              "ga_pacing": { "type": "boolean" },
              "ga_pacing_reason": { "type": "string" },
              "ga_evaluating": { "type": "boolean" },
              "ga_eval_progress": { "type": "number" },
              "ga_total_evaluations": { "type": "integer", "format": "uint64" },
              "ga_active_eval_seed": { "type": "integer", "format": "uint64" },
              "ga_ramp_active": { "type": "boolean" },
              "ga_ramp_population": { "type": "integer", "format": "uint32" },
              "ga_ramp_worker_cap": { "type": "integer", "format": "uint32" },
              "ga_ramp_sim_time_ms": { "type": "number" },
              "ga_ramp_eval_ms": { "type": "integer", "format": "uint64" },
              "ga_ramp_eval_neurons": { "type": "integer", "format": "uint64" },
              "ga_ramp_eval_conns": { "type": "integer", "format": "uint64" },
              "comm_protocol": { "type": "string" },
              "telemetry_source": { "type": "string" },
              "telemetry_ts_ms": { "type": "integer", "format": "uint64" },
              "telemetry_cpu_usage_pct": { "type": "number" },
              "telemetry_mem_used_pct": { "type": "number" },
              "telemetry_net_rx_bps": { "type": "number" },
              "telemetry_net_tx_bps": { "type": "number" },
              "telemetry_disk_used_pct": { "type": "number" },
              "telemetry_disk_read_bps": { "type": "number" },
              "telemetry_disk_write_bps": { "type": "number" },
              "telemetry_gpu_util_pct": { "type": "number" },
              "telemetry_gpu_temp_c": { "type": "number" },
              "telemetry_gpu_power_w": { "type": "number" },
              "telemetry_gpu_mem_used_pct": { "type": "number" },
              "telemetry_recent_action_count": { "type": "integer", "format": "uint32" },
              "peer_comm_protocols": {
                "type": "object",
                "additionalProperties": { "type": "string" }
              }
            },
            "required": ["node_id", "address", "active_networks"]
          },
          "NetworkDistributionEntry": {
            "type": "object",
            "properties": {
              "node_id": { "type": "string" },
              "layers": { "type": "array", "items": { "type": "integer", "format": "uint32" } },
              "layer_neuron_counts": {
                "type": "object",
                "additionalProperties": { "type": "integer", "format": "uint64" }
              },
              "backup_layers": { "type": "array", "items": { "type": "integer", "format": "uint32" } }
            },
            "required": ["node_id", "layers", "layer_neuron_counts"]
          },
          "NetworkStatus": {
            "type": "object",
            "properties": {
              "network_id": { "type": "string" },
              "current_dt": { "type": "number" },
              "total_neurons": { "type": "integer", "format": "uint64" },
              "num_layers": { "type": "integer", "format": "uint32" },
              "desired_aarnn_depth": { "type": "integer", "format": "uint32" },
              "playing": { "type": "boolean" },
              "neuron_model": { "type": "string" },
              "learning_rule": { "type": "string" },
              "deployment_modes": { "type": "array", "items": { "type": "string" } },
              "deployment_scope": { "type": "string" },
              "live_transition_allowed": { "type": "boolean" },
              "autonomous_transition_enabled": { "type": "boolean" },
              "last_transition_reason": { "type": "string" },
              "last_transition_ts_ms": { "type": "integer", "format": "uint64" },
              "last_transition_source": { "type": "string" },
              "shard_movements": { "type": "array", "items": { "$ref": "#/components/schemas/ShardPlacementMovement" } },
              "hierarchical_shards": { "type": "array", "items": { "$ref": "#/components/schemas/HierarchicalPlacementShard" } },
              "distribution": { "type": "array", "items": { "$ref": "#/components/schemas/NetworkDistributionEntry" } }
            },
            "required": ["network_id", "distribution"]
          },
          "ShardPlacementMovement": {
            "type": "object",
            "properties": {
              "shard_id": { "type": "string" },
              "source_node": { "type": "string" },
              "destination_node": { "type": "string" },
              "role": { "type": "string", "enum": ["active", "backup"] },
              "phase": { "type": "string", "enum": ["considering", "moving"] },
              "progress_milli": { "type": "integer", "minimum": 0, "maximum": 1000 },
              "reason": { "type": "string" },
              "updated_at_ms": { "type": "integer", "format": "uint64" }
            },
            "required": ["shard_id", "role", "phase", "progress_milli"]
          },
          "HierarchicalPlacementLayer": {
            "type": "object",
            "properties": {
              "layer": { "type": "integer", "format": "uint32" },
              "neuron_count": { "type": "integer", "format": "uint64" },
              "sub_shard_ids": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["layer", "sub_shard_ids"]
          },
          "HierarchicalPlacementSubShard": {
            "type": "object",
            "properties": {
              "sub_shard_id": { "type": "string" },
              "parent_shard_id": { "type": "string" },
              "layer": { "type": "integer", "format": "uint32" },
              "active_node": { "type": "string" },
              "neuron_count": { "type": "integer", "format": "uint64" },
              "work_units": { "type": "integer", "format": "uint64" },
              "state_bytes": { "type": "integer", "format": "uint64" },
              "latency_to_group_anchor_us": { "type": "integer", "format": "uint64" },
              "role": { "type": "string", "enum": ["active", "backup"] }
            },
            "required": ["sub_shard_id", "parent_shard_id", "layer", "active_node", "role"]
          },
          "HierarchicalPlacementShard": {
            "type": "object",
            "properties": {
              "shard_id": { "type": "string" },
              "network_id": { "type": "string" },
              "group_id": { "type": "string" },
              "area_id": { "type": "integer", "format": "uint64" },
              "area_label": { "type": "string" },
              "active_node": { "type": "string" },
              "role": { "type": "string", "enum": ["active", "backup"] },
              "total_work_units": { "type": "integer", "format": "uint64" },
              "total_state_bytes": { "type": "integer", "format": "uint64" },
              "latency_to_group_anchor_us": { "type": "integer", "format": "uint64" },
              "source": { "type": "string" },
              "layers": { "type": "array", "items": { "$ref": "#/components/schemas/HierarchicalPlacementLayer" } },
              "sub_shards": { "type": "array", "items": { "$ref": "#/components/schemas/HierarchicalPlacementSubShard" } }
            },
            "required": ["shard_id", "network_id", "group_id", "area_id", "area_label", "role", "layers", "sub_shards"]
          },
          "StatusResponse": {
            "type": "object",
            "properties": {
              "orchestrator": { "type": "string" },
              "nodes": { "type": "array", "items": { "$ref": "#/components/schemas/NodeStatus" } },
              "networks": { "type": "array", "items": { "$ref": "#/components/schemas/NetworkStatus" } },
              "timestamp_ms": { "type": "integer", "format": "uint64" }
            },
            "required": ["orchestrator", "nodes", "networks", "timestamp_ms"]
          },
          "SnapshotResponse": {
            "type": "object",
            "properties": {
              "network_id": { "type": "string" },
              "snapshot_json": { "type": "string", "description": "Serialized network snapshot JSON." },
              "source": { "type": "string", "description": "Resolved node address used for this request." },
              "display_snapshots": { "type": "object", "description": "Bounded versioned display views keyed by synthetic_columns and anatomical.", "additionalProperties": true }
            },
            "required": ["network_id", "snapshot_json", "source"]
          },
          "ActivityIndices": {
            "type": "object",
            "properties": {
              "indices": { "type": "array", "items": { "type": "integer", "format": "uint32" } }
            },
            "required": ["indices"]
          },
          "ActivityResponse": {
            "type": "object",
            "properties": {
              "network_id": { "type": "string" },
              "sim_step": { "type": "integer", "format": "uint64" },
              "sim_time_ms": { "type": "number", "format": "double" },
              "sensory": { "$ref": "#/components/schemas/ActivityIndices" },
              "sensory_history": {
                "type": "array",
                "items": {
                  "type": "object",
                  "properties": {
                    "step": { "type": "integer", "format": "uint64" },
                    "indices": { "type": "array", "items": { "type": "integer", "format": "uint32" } }
                  },
                  "required": ["step", "indices"]
                }
              },
              "sensory_target_layer": { "type": "integer", "format": "uint32", "nullable": true },
              "sensory_source": { "type": "string", "nullable": true },
              "hidden": { "type": "array", "items": { "$ref": "#/components/schemas/ActivityIndices" } },
              "output": { "$ref": "#/components/schemas/ActivityIndices" },
              "output_history": {
                "type": "array",
                "items": {
                  "type": "object",
                  "properties": {
                    "step": { "type": "integer", "format": "uint64" },
                    "indices": { "type": "array", "items": { "type": "integer", "format": "uint32" } }
                  },
                  "required": ["step", "indices"]
                }
              },
              "neuromod": {
                "type": "object",
                "nullable": true,
                "description": "Global neuromodulator levels (1.0 = baseline) against stimuli and synaptic energy",
                "properties": {
                  "t_ms": { "type": "number" }, "depth": { "type": "integer" },
                  "dopamine": { "type": "number" }, "serotonin": { "type": "number" },
                  "noradrenaline": { "type": "number" }, "acetylcholine": { "type": "number" },
                  "stimuli": { "type": "number" }, "synapse_drive": { "type": "number" },
                  "synapse_energy": { "type": "number", "nullable": true },
                  "synapse_stimuli": { "type": "number", "nullable": true },
                  "efficacy": { "type": "number" }, "release_factor": { "type": "number" },
                  "drives": { "type": "object", "additionalProperties": { "type": "number" } }
                }
              },
              "source": { "type": "string" }
            },
            "required": ["network_id", "sim_step", "sim_time_ms", "sensory", "sensory_history", "hidden", "output", "output_history", "source"]
          },
          "WorkspaceTopologyResponse": {
            "type": "object",
            "properties": {
              "workspace_id": { "type": "string" },
              "topology": { "$ref": "#/components/schemas/WorkspaceTopology" }
            },
            "required": ["workspace_id", "topology"]
          },
          "WorkspaceTopology": {
            "type": "object",
            "description": "Bounded read-only projection of the authorised workspace topology. Node IDs are scoped to topology_generation.",
            "properties": {
              "schema_version": { "type": "integer", "format": "uint32" },
              "topology_generation": { "type": "string" },
              "step": { "type": "integer", "format": "uint64" },
              "sim_time_ms": { "type": "number", "format": "double" },
              "layers": { "type": "array", "items": { "$ref": "#/components/schemas/WorkspaceTopologyLayer" } },
              "nodes": { "type": "array", "items": { "$ref": "#/components/schemas/WorkspaceTopologyNode" } },
              "edges": { "type": "array", "items": { "$ref": "#/components/schemas/WorkspaceTopologyEdge" } },
              "total_node_count": { "type": "integer", "format": "uint64" },
              "total_edge_count": { "type": "integer", "format": "uint64" },
              "truncated": { "type": "boolean" }
            },
            "required": ["schema_version", "topology_generation", "step", "sim_time_ms", "layers", "nodes", "edges", "total_node_count", "total_edge_count", "truncated"]
          },
          "WorkspaceTopologyLayer": {
            "type": "object",
            "properties": {
              "id": { "type": "string" },
              "name": { "type": "string" },
              "kind": { "type": "string" },
              "neuron_count": { "type": "integer", "format": "uint64" },
              "visible_node_count": { "type": "integer", "format": "uint64" }
            },
            "required": ["id", "name", "kind", "neuron_count", "visible_node_count"]
          },
          "WorkspaceTopologyNode": {
            "type": "object",
            "properties": {
              "id": { "type": "string" },
              "layer_id": { "type": "string" },
              "index": { "type": "integer", "format": "uint64" },
              "active": { "type": "boolean" }
            },
            "required": ["id", "layer_id", "index", "active"]
          },
          "WorkspaceTopologyEdge": {
            "type": "object",
            "properties": {
              "source_id": { "type": "string" },
              "target_id": { "type": "string" },
              "kind": { "type": "string" },
              "weight": { "type": "number", "format": "double" }
            },
            "required": ["source_id", "target_id", "kind", "weight"]
          },
          "UpdateNetworkPayload": {
            "type": "object",
            "properties": {
              "addr": { "type": "string", "nullable": true },
              "network_id": { "type": "string" },
              "config_json": { "type": "string", "nullable": true },
              "neuron_model": { "type": "string", "nullable": true },
              "learning_rule": { "type": "string", "nullable": true }
            },
            "required": ["network_id"]
          },
          "ControlNetworkPayload": {
            "type": "object",
            "properties": {
              "addr": { "type": "string", "nullable": true },
              "network_id": { "type": "string" },
              "action": {
                "type": "string",
                "enum": ["start", "stop", "repeat", "reset", "new"]
              }
            },
            "required": ["network_id", "action"]
          },
              "AerInjectPayload": {
                "type": "object",
                "properties": {
                  "addr": { "type": "string", "nullable": true, "description": "Orchestrator address; defaults to server config." },
                  "network_id": { "type": "string" },
                  "node_id": { "type": "string", "nullable": true, "description": "Optional specific node target." },
                  "session_id": { "type": "string", "nullable": true, "maxLength": 128, "description": "Stable producer session identity for retry-safe sparse sensory admission; required when spike_indices are sent without node_id or another encoding." },
                  "step_index": { "type": "integer", "format": "int64", "nullable": true },
                  "time_ms": { "type": "number", "format": "float", "nullable": true, "description": "Optional physical time for temporal encoders such as phase coding." },
                  "dt_ms": { "type": "number", "format": "float", "nullable": true, "description": "Optional timestep used for temporal encoders when `time_ms` is omitted." },
                  "aer_base": { "type": "integer", "format": "uint32", "nullable": true, "description": "Base address for decoding AER payload." },
                  "aer_payload_hex": { "type": "string", "nullable": true, "description": "Hex-encoded AER1 payload bytes." },
                  "spike_indices": { "type": "array", "items": { "type": "integer", "format": "uint32" }, "nullable": true, "description": "Fallback direct sensory spike indices." },
                  "input_values": { "type": "array", "items": { "type": "number", "format": "float" }, "nullable": true, "description": "Continuous input values to encode into spikes using `spike_io`." },
                  "spike_io": { "type": "object", "nullable": true, "description": "Optional spike I/O override. Supports explicit profile/input/output selection including `ttfs`, `isi`, `phase`, and `multiplex`." },
                  "is_backward": { "type": "boolean", "nullable": true, "description": "Reserved; normally false for sensory injection." }
                },
                "required": ["network_id"]
              },
          "AerInjectResponse": {
            "type": "object",
            "properties": {
              "accepted": { "type": "integer", "format": "uint64" },
              "target": { "type": "string" },
              "network_id": { "type": "string" },
              "frames": { "type": "integer", "format": "uint64", "nullable": true },
              "mode": { "type": "string", "nullable": true }
            },
            "required": ["accepted", "target", "network_id"]
          },
          "LlmMirrorPayload": {
            "type": "object",
            "properties": {
              "request_id": { "type": "string" },
              "conversation_id": { "type": "string" },
              "workflow": { "type": "string" },
              "role": { "type": "string" },
              "direction": { "type": "string", "enum": ["input", "output"] },
              "provider": { "type": "string", "nullable": true },
              "model": { "type": "string", "nullable": true },
              "request_category": { "type": "string", "nullable": true },
              "system": { "type": "string", "nullable": true },
              "prompt_text": { "type": "string", "nullable": true },
              "text": { "type": "string" },
              "message_roles": { "type": "array", "items": { "type": "string" } },
              "aer_base": { "type": "integer", "format": "uint32" },
              "output_base": { "type": "integer", "format": "uint32" },
              "aer_payload_hex": { "type": "string" },
              "sensory_spikes": {
                "type": "array",
                "items": { "type": "integer", "format": "uint8" },
                "description": "Binary spike vector mirrored from Gail's SNN/AER translation layer."
              },
              "network_id": { "type": "string", "nullable": true },
              "node_id": { "type": "string", "nullable": true },
              "request_candidate_reply": { "type": "boolean" }
            },
            "required": [
              "request_id",
              "conversation_id",
              "workflow",
              "role",
              "direction",
              "text",
              "aer_base",
              "output_base",
              "aer_payload_hex"
            ]
          },
          "LlmMirrorCandidate": {
            "type": "object",
            "properties": {
              "reply_text": { "type": "string", "nullable": true },
              "confidence": { "type": "number", "format": "float", "nullable": true },
              "usable": { "type": "boolean" },
              "source": { "type": "string", "nullable": true },
              "output_spike_indices": {
                "type": "array",
                "items": { "type": "integer", "format": "uint32" }
              },
              "output_aer_payload_hex": { "type": "string", "nullable": true },
              "decoder_version": { "type": "integer", "format": "uint64" },
              "decoder_mapped_neurons": { "type": "integer", "format": "uint64" },
              "network_neurons": { "type": "integer", "format": "uint64" }
            },
            "required": ["usable", "output_spike_indices", "decoder_version", "decoder_mapped_neurons", "network_neurons"]
          },
          "LlmMirrorStimulus": {
            "type": "object",
            "properties": {
              "attempted": { "type": "boolean" },
              "accepted_batches": { "type": "integer", "format": "uint64" },
              "target": { "type": "string", "nullable": true },
              "network_id": { "type": "string", "nullable": true },
              "error": { "type": "string", "nullable": true },
              "output_step_index": { "type": "integer", "format": "uint64", "nullable": true },
              "output_spike_indices": {
                "type": "array",
                "items": { "type": "integer", "format": "uint32" }
              },
              "output_aer_payload_hex": { "type": "string", "nullable": true },
              "output_window": { "$ref": "#/components/schemas/LlmMirrorOutputWindow" }
            },
            "required": ["attempted", "accepted_batches", "output_spike_indices"]
          },
          "LlmMirrorOutputWindow": {
            "type": "object",
            "description": "Output read over the response window after the injected frame (AARNN_LLM_RESPONSE_WINDOW_STEPS steps, bounded by AARNN_LLM_INFERENCE_TIMEOUT_MS).",
            "properties": {
              "after_step": { "type": "integer", "format": "uint64" },
              "steps": { "type": "integer", "format": "uint64" },
              "observed_steps": { "type": "integer", "format": "uint64" },
              "missed_steps": { "type": "integer", "format": "uint64" },
              "complete": { "type": "boolean" },
              "frames": {
                "type": "array",
                "items": {
                  "type": "object",
                  "properties": {
                    "step": { "type": "integer", "format": "uint64" },
                    "indices": { "type": "array", "items": { "type": "integer", "format": "uint32" } }
                  },
                  "required": ["step", "indices"]
                }
              }
            },
            "required": ["after_step", "steps", "observed_steps", "missed_steps", "complete", "frames"]
          },
          "LlmMirrorResponse": {
            "type": "object",
            "properties": {
              "accepted": { "type": "boolean" },
              "request_id": { "type": "string" },
              "conversation_id": { "type": "string" },
              "direction": { "type": "string", "enum": ["input", "output"] },
              "text_chars": { "type": "integer", "format": "uint64" },
              "spike_count": { "type": "integer", "format": "uint64" },
              "aer_payload_hex": { "type": "string" },
              "candidate": {
                "$ref": "#/components/schemas/LlmMirrorCandidate",
                "nullable": true
              },
              "stimulation": { "$ref": "#/components/schemas/LlmMirrorStimulus" }
            },
            "required": [
              "accepted",
              "request_id",
              "conversation_id",
              "direction",
              "text_chars",
              "spike_count",
              "aer_payload_hex"
            ]
          },
          "OidcExchangePayload": {
            "type": "object",
            "properties": {
              "access_token": { "type": "string", "nullable": true },
              "id_token": { "type": "string", "nullable": true },
              "next": { "type": "string", "nullable": true }
            }
          }
        }
      },
      "paths": {
        "/api/openapi.json": {
          "get": {
            "tags": ["docs"],
            "summary": "Get OpenAPI specification",
            "operationId": "getOpenApiSpec",
            "responses": {
              "200": {
                "description": "OpenAPI v3 specification for this server."
              }
            }
          }
        },
        "/api/config": {
          "get": {
            "tags": ["config"],
            "summary": "Get web-ui bootstrap config",
            "operationId": "getUiConfig",
            "responses": {
              "200": {
                "description": "UI bootstrap configuration.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/UiConfigResponse" } } }
              }
            }
          }
        },
        "/api/auth/mode": {
          "get": {
            "tags": ["auth"],
            "summary": "Get auth mode",
            "operationId": "getAuthMode",
            "responses": {
              "200": {
                "description": "Authentication mode and signup capability.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/AuthModeResponse" } } }
              }
            }
          }
        },
        "/api/me": {
          "get": {
            "tags": ["auth"],
            "summary": "Get current session user",
            "operationId": "getCurrentUser",
            "responses": {
              "200": {
                "description": "Authenticated status.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/MeResponse" } } }
              },
              "401": {
                "description": "No valid session cookie.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } }
              }
            }
          }
        },
        "/api/login": {
          "post": {
            "tags": ["auth"],
            "summary": "Login (local auth mode)",
            "description": "On success sets `nm_session` cookie.",
            "operationId": "loginLocal",
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/LoginPayload" },
                  "examples": {
                    "default": {
                      "value": { "username": "admin", "password": "change-me" }
                    }
                  }
                }
              }
            },
            "responses": {
              "200": {
                "description": "Login successful.",
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/LoginResponse" } } }
              },
              "400": { "description": "Missing credentials or local auth disabled.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Invalid credentials.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/signup": {
          "post": {
            "tags": ["auth"],
            "summary": "Sign-up (if enabled)",
            "operationId": "signupLocal",
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/SignupPayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Sign-up successful.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SignupResponse" } } } },
              "400": { "description": "Invalid request or local auth disabled.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Sign-up disabled.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "409": { "description": "User exists.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/logout": {
          "post": {
            "tags": ["auth"],
            "summary": "Logout session",
            "operationId": "logout",
            "security": [{ "cookieAuth": [] }],
            "responses": {
              "200": { "description": "Session cleared.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/LogoutResponse" } } } }
            }
          }
        },
        "/api/user/config": {
          "get": {
            "tags": ["user"],
            "summary": "Get saved user UI config",
            "operationId": "getUserConfig",
            "security": [{ "cookieAuth": [] }],
            "responses": {
              "200": { "description": "Saved config payload.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/UserConfigResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          },
          "post": {
            "tags": ["user"],
            "summary": "Persist user UI config",
            "operationId": "setUserConfig",
            "security": [{ "cookieAuth": [] }],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/UserConfigPayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Config saved.", "content": { "application/json": { "schema": { "type": "object", "properties": { "ok": { "type": "boolean" } }, "required": ["ok"] } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/status": {
          "get": {
            "tags": ["cluster"],
            "summary": "Get cluster/system status",
            "operationId": "getSystemStatus",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              {
                "name": "addr",
                "in": "query",
                "required": false,
                "description": "Optional orchestrator gRPC address; defaults to server configured value. Must name --orchestrator or an entry of --allowed-orchestrators; the same rule applies to addr on every cluster route.",
                "schema": { "type": "string" }
              }
            ],
            "responses": {
              "200": { "description": "Cluster status payload.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/StatusResponse" } } } },
              "400": { "description": "Missing or malformed orchestrator address.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Missing aarnn:observe (error forbidden), addr is not an allowed orchestrator (orchestrator_not_allowed), or a hosted-tenancy caller without aarnn:control (cluster_network_access_denied).", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Unable to connect to orchestrator.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/health": {
          "get": {
            "tags": ["health"],
            "summary": "Get system health",
            "operationId": "getSystemHealth",
            "security": [{ "cookieAuth": [] }],
            "parameters": [],
            "responses": {
              "200": { "description": "OK", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/StatusResponse" } } } },
            }
          }
        },
        "/api/runtime/resources": {
          "get": {
            "tags": ["health"],
            "summary": "Get bounded process and cgroup resource counters",
            "operationId": "getRuntimeResources",
            "security": [{"cookieAuth": []}],
            "responses": {
              "200": {"description": "Read-only process RSS, cgroup memory current/high-water/limit, and available OOM counters. Unsupported counters are null.", "content": {"application/json": {"schema": {"type": "object"}}}},
              "401": {"description": "Unauthorised.", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/ErrorResponse"}}}}
            }
          }
        },
        "/api/runtime/workspaces/{workspace_id}/topology": {
          "get": {
            "tags": ["network"],
            "summary": "Get a bounded authorised workspace topology projection",
            "operationId": "getWorkspaceTopology",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "workspace_id", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "owner", "in": "query", "required": false, "schema": { "type": "string" }, "description": "Administrator-only workspace owner override." },
              { "name": "max_nodes", "in": "query", "required": false, "schema": { "type": "integer", "format": "uint64", "minimum": 1, "maximum": 4096 } },
              { "name": "max_edges", "in": "query", "required": false, "schema": { "type": "integer", "format": "uint64", "minimum": 1, "maximum": 32768 } }
            ],
            "responses": {
              "200": { "description": "Bounded topology projection with exact non-zero edges for included nodes.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/WorkspaceTopologyResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Workspace owner access denied.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "404": { "description": "Workspace not found.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/runtime/workspaces/{workspace_id}/aer/inject": {
          "post": {
            "tags": ["network"],
            "summary": "Queue one AER sensory frame for a runtime workspace",
            "description": "The scheduler applies queued frames one per step. Callable by the owner, or by a device principal the owner granted (pass `owner`). In a hosted tenancy deployment the owner's subscription must be active.",
            "operationId": "injectWorkspaceAer",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "workspace_id", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "owner", "in": "query", "required": false, "schema": { "type": "string" }, "description": "Workspace owner when a granted device principal calls." }
            ],
            "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "properties": {
              "spike_indices": { "type": "array", "items": { "type": "integer", "format": "uint32" } },
              "aer_payload_hex": { "type": "string", "nullable": true, "description": "Hex-encoded AER1 payload bytes." },
              "aer_base": { "type": "integer", "format": "uint32", "nullable": true }
            } } } } },
            "responses": {
              "202": { "description": "Frame queued.", "content": { "application/json": { "schema": { "type": "object" } } } },
              "400": { "description": "Invalid frame.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "402": { "description": "Subscription required.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Workspace owner access denied.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "429": { "description": "Input queue full.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/runtime/workspaces/{workspace_id}/aer/output": {
          "get": {
            "tags": ["network"],
            "summary": "Read a runtime workspace's output spikes",
            "operationId": "getWorkspaceAerOutput",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "workspace_id", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "owner", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "since_step", "in": "query", "required": false, "schema": { "type": "integer", "format": "uint64" } }
            ],
            "responses": {
              "200": { "description": "Latest output spikes and bounded history after since_step.", "content": { "application/json": { "schema": { "type": "object" } } } },
              "403": { "description": "Workspace owner access denied.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/runtime/workspaces/{workspace_id}/peripheral-grants": {
          "get": {
            "tags": ["network"],
            "summary": "List device principals granted AER access to a workspace",
            "operationId": "listWorkspacePeripheralGrants",
            "security": [{ "cookieAuth": [] }],
            "parameters": [ { "name": "workspace_id", "in": "path", "required": true, "schema": { "type": "string" } } ],
            "responses": { "200": { "description": "Granted principals.", "content": { "application/json": { "schema": { "type": "object" } } } } }
          },
          "post": {
            "tags": ["network"],
            "summary": "Grant a device principal AER access to a workspace",
            "operationId": "grantWorkspacePeripheral",
            "security": [{ "cookieAuth": [] }],
            "parameters": [ { "name": "workspace_id", "in": "path", "required": true, "schema": { "type": "string" } } ],
            "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object", "required": ["principal"], "properties": { "principal": { "type": "string" } } } } } },
            "responses": {
              "201": { "description": "Granted.", "content": { "application/json": { "schema": { "type": "object" } } } },
              "402": { "description": "Subscription required.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Device quota exceeded.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/runtime/workspaces/{workspace_id}/peripheral-grants/{principal}": {
          "delete": {
            "tags": ["network"],
            "summary": "Revoke a device principal's AER access",
            "operationId": "revokeWorkspacePeripheral",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "workspace_id", "in": "path", "required": true, "schema": { "type": "string" } },
              { "name": "principal", "in": "path", "required": true, "schema": { "type": "string" } }
            ],
            "responses": { "200": { "description": "Remaining grants.", "content": { "application/json": { "schema": { "type": "object" } } } } }
          }
        },
        "/api/runtime/tenancy": {
          "get": {
            "tags": ["health"],
            "summary": "The caller's hosted plan entitlement and current usage",
            "operationId": "getRuntimeTenancy",
            "security": [{ "cookieAuth": [] }],
            "responses": {
              "200": { "description": "Entitlement and usage.", "content": { "application/json": { "schema": { "type": "object" } } } },
              "503": { "description": "Subscription service unavailable.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/snapshot": {
          "get": {
            "tags": ["network"],
            "summary": "Get network snapshot JSON",
            "operationId": "getNetworkSnapshot",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "network_id", "in": "query", "required": true, "schema": { "type": "string" } },
              { "name": "addr", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "node_id", "in": "query", "required": false, "schema": { "type": "string" }, "description": "Optional specific node in cluster to query." }
            ],
            "responses": {
              "200": { "description": "Serialized network snapshot.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SnapshotResponse" } } } },
              "400": { "description": "Missing network_id or address.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Snapshot fetch failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/cluster_snapshot": {
          "get": {
            "tags": ["network"],
            "summary": "Get a complete common-frontier cluster shard snapshot",
            "operationId": "getClusterNetworkSnapshot",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "network_id", "in": "query", "required": true, "schema": { "type": "string" } },
              { "name": "addr", "in": "query", "required": false, "schema": { "type": "string" }, "description": "Orchestrator address." }
            ],
            "responses": {
              "200": { "description": "All assigned shards at one committed runner frontier, with per-shard channel state and digests.", "content": { "application/json": { "schema": { "type": "object" } } } },
              "400": { "description": "Missing network_id or orchestrator address.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "409": { "description": "The cluster cannot produce a complete common-frontier cut.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Cluster snapshot source unavailable.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/activity": {
          "get": {
            "tags": ["network"],
            "summary": "Get latest spike activity",
            "operationId": "getNetworkActivity",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "network_id", "in": "query", "required": true, "schema": { "type": "string" } },
              { "name": "addr", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "node_id", "in": "query", "required": false, "schema": { "type": "string" } }
            ],
            "responses": {
              "200": { "description": "Activity vectors for sensory/hidden/output. `llm_mirror` reports whether a mirrored LLM exchange currently holds the network (`active`, `in_flight`, `idle_ms`, `hold_ms`, `retry_after_ms`), merged with any `--mirror-activity-peers`; with peers configured it also carries `peer_errors`, the peers that could not be read (they never make the network active).", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ActivityResponse" } } } },
              "400": { "description": "Missing network_id or address.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Activity fetch failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/update_network": {
          "post": {
            "tags": ["network"],
            "summary": "Update network config/model/learning rule",
            "operationId": "updateNetworkConfig",
            "security": [{ "cookieAuth": [] }],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/UpdateNetworkPayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Update result.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SuccessResponse" } } } },
              "400": { "description": "Missing orchestrator address or invalid update payload.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Cluster policy denied the requested live transition.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "404": { "description": "Target network was not found.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "409": { "description": "Live deployment transition requires explicit permission.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "500": { "description": "Update failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Connect failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/control_network": {
          "post": {
            "tags": ["network"],
            "summary": "Send control action (start/stop/repeat/reset/new)",
            "operationId": "controlNetwork",
            "security": [{ "cookieAuth": [] }],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/ControlNetworkPayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Control result.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SuccessResponse" } } } },
              "400": { "description": "Invalid action or missing address.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "500": { "description": "Update failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Connect failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/peripheral/sessions": {
          "post": {
            "tags": ["peripheral"],
            "summary": "Create a locally consented AER input session",
            "description": "Requires a deployment grant scoped to the authenticated principal and brain. The returned session expires within 15 minutes and must be revoked when input stops.",
            "operationId": "createPeripheralInputSession",
            "security": [{ "cookieAuth": [] }],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": {
                    "type": "object",
                    "required": ["brain_id", "local_consent"],
                    "properties": {
                      "brain_id": { "type": "string" },
                      "local_consent": { "type": "boolean", "enum": [true] },
                      "ttl_secs": { "type": "integer", "minimum": 1, "maximum": 900, "default": 300 }
                    }
                  }
                }
              }
            },
            "responses": {
              "201": { "description": "Locally consented session created; response contains the session token and visible expiry." },
              "400": { "description": "Invalid scope, expiry, or missing local consent." },
              "403": { "description": "No exact principal/brain AER-input grant or authentication is disabled." },
              "503": { "description": "Peripheral session registry unavailable or at capacity." }
            }
          },
          "get": {
            "tags": ["peripheral"],
            "summary": "Get owned peripheral session status",
            "operationId": "getPeripheralSession",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "X-AARNN-Peripheral-Session", "in": "header", "required": true, "schema": { "type": "string" } }
            ],
            "responses": {
              "200": { "description": "Session scope, expiry, consent time and active indicator state." },
              "403": { "description": "Session belongs to another principal or authentication is disabled." },
              "404": { "description": "Session was not found." }
            }
          },
          "delete": {
            "tags": ["peripheral"],
            "summary": "Revoke an owned peripheral session immediately",
            "operationId": "revokePeripheralSession",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "X-AARNN-Peripheral-Session", "in": "header", "required": true, "schema": { "type": "string" } }
            ],
            "responses": {
              "200": { "description": "Session revoked and local indicator marked inactive." },
              "403": { "description": "Session belongs to another principal or authentication is disabled." },
              "404": { "description": "Session was not found." }
            }
          }
        },
        "/api/aer/inject": {
              "post": {
                "tags": ["network"],
                "summary": "Inject one AER exchange into a running network",
                "description": "Requires an exact principal/brain PeripheralInput grant and active locally consented AER session. Sparse `spike_indices` without an explicit `node_id` use the orchestrator's placement-aware prepare/commit path; provide a stable `session_id` for idempotent retries. Other transports accept raw AER or continuous values encoded by `spike_io`.",
            "operationId": "injectAerExchange",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "X-AARNN-Peripheral-Session", "in": "header", "required": true, "schema": { "type": "string" }, "description": "Active locally consented AER input session scoped to the request brain." }
            ],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/AerInjectPayload" },
                  "examples": {
                    "spikeIndices": {
                      "value": {
                        "network_id": "default",
                        "spike_indices": [0, 4, 17]
                      }
                    },
                        "aerPayloadHex": {
                          "value": {
                            "network_id": "default",
                            "aer_base": 4096,
                            "aer_payload_hex": "41455231b80b0000000000000100802001"
                          }
                        },
                        "ttfsValues": {
                          "value": {
                            "network_id": "default",
                            "step_index": 3,
                            "input_values": [0.1, 0.6, 0.95],
                            "spike_io": {
                              "profile": "generic",
                              "input_strategy": "ttfs",
                              "ttfs": { "threshold": 0.0, "window_steps": 8 }
                            }
                          }
                        }
                      }
                    }
              }
            },
            "responses": {
              "200": { "description": "AER exchange accepted.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/AerInjectResponse" } } } },
              "400": { "description": "Invalid payload or missing fields.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Missing, expired, revoked, or incorrectly scoped peripheral session.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Target connection/stream unavailable.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
            }
          },
        "/api/simulation/aer/inject": {
          "post": {
            "tags": ["network"],
            "summary": "Inject a virtual simulation sensory frame",
            "description": "Server-managed virtual simulations only. Requires an authenticated service account on the simulation-ingress allow-list, `aarnn:use`, and an exact brain-scoped PeripheralInput grant. It does not create or accept a workstation PeripheralSession and cannot authorise physical devices. Every frame must provide a stable producer `session_id` and non-negative `step_index` from the shared world clock.",
            "operationId": "injectSimulationAerExchange",
            "security": [{ "cookieAuth": [] }, { "bearerAuth": [] }],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/AerInjectPayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Virtual sensory frame accepted.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/AerInjectResponse" } } } },
              "202": { "description": "Frame deferred, not injected: the brain is answering a mirrored LLM exchange for this network (in flight, or within the configured hold after it), whether mirrored through this gateway or through a `--mirror-activity-peers` gateway. An unreadable peer never causes a deferral. Body: `status` `deferred`, `reason` `llm_mirror_active`, `retry_after_ms`, and the `llm_mirror` state. The robot should pause and retry after `retry_after_ms`.", "content": { "application/json": { "schema": { "type": "object" } } } },
              "400": { "description": "Invalid payload, missing stable source step/session, or target override.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Service identity or exact brain input grant denied.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Target connection or sensory admission unavailable.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/aer/infer": {
          "post": {
            "tags": ["network"],
            "summary": "Admit one browser/WebGL sensory frame and return later output spikes",
            "description": "Resolves an active worker when node_id is omitted, admits the frame through the distributed AER path, and returns output activity observed after admission.",
            "operationId": "inferAerExchange",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "X-AARNN-Peripheral-Session", "in": "header", "required": true, "schema": { "type": "string" }, "description": "Active locally consented AER input session scoped to the request brain." }
            ],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/AerInjectPayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Admission and output spike result.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/SuccessResponse" } } } },
              "400": { "description": "Invalid or empty sensory frame.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Missing, expired, revoked, or incorrectly scoped peripheral session.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "No active worker or inference transport failure.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/aer/stream": {
              "post": {
                "tags": ["network"],
                "summary": "Inject a stream of AER exchanges (NDJSON over HTTP)",
                "description": "Accepts newline-delimited JSON frames in request body. Each frame can contain raw spike transport fields (`aer_payload_hex`, `spike_indices`) or `input_values` with a `spike_io` encoder selection. Use `Content-Type: application/x-ndjson`.",
            "operationId": "streamAerExchange",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "X-AARNN-Peripheral-Session", "in": "header", "required": true, "schema": { "type": "string" }, "description": "Active locally consented AER input session scoped to every stream frame." },
              { "name": "network_id", "in": "query", "required": false, "schema": { "type": "string" }, "description": "Optional default network ID for all frames; if omitted each frame must include `network_id`." },
              { "name": "addr", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "node_id", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "step_index", "in": "query", "required": false, "schema": { "type": "integer", "format": "int64" } },
              { "name": "aer_base", "in": "query", "required": false, "schema": { "type": "integer", "format": "uint32" } },
              { "name": "is_backward", "in": "query", "required": false, "schema": { "type": "boolean" } }
            ],
            "requestBody": {
              "required": true,
              "content": {
                "application/x-ndjson": {
                  "schema": { "type": "string", "description": "NDJSON frames, one JSON object per line." },
                  "examples": {
                    "ndjson": {
                          "value": "{\"spike_indices\":[0,1,2]}\\n{\"input_values\":[0.2,0.9],\"spike_io\":{\"profile\":\"generic\",\"input_strategy\":\"phase\",\"phase\":{\"frequency_hz\":8.0,\"threshold\":0.55}}}\\n"
                        }
                      }
                    }
              }
            },
            "responses": {
              "200": { "description": "Stream accepted and forwarded.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/AerInjectResponse" } } } },
              "400": { "description": "Invalid NDJSON or missing data.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Missing, expired, revoked, or incorrectly scoped peripheral session.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Target connection/stream unavailable.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/llm/mirror": {
          "post": {
            "tags": ["integration"],
            "summary": "Mirror Gail LLM I/O into the AARNN runtime",
            "description": "Accepts a mirrored Gail input or output exchange, persists the exchange beneath the runtime root, optionally stimulates the selected network with the supplied AER payload, and can return a low-confidence bootstrap candidate reply. When network_id is set, the authenticated principal must have an exact peripheral-input grant and an active locally consented AER session. Backend integrations must send that session in X-AARNN-Peripheral-Session.",
            "operationId": "mirrorLlmExchange",
            "security": [{ "cookieAuth": [] }, { "bearerAuth": [] }],
            "parameters": [
              { "name": "X-AARNN-Peripheral-Session", "in": "header", "required": false, "schema": { "type": "string" }, "description": "Required when network_id is supplied; identifies the active scoped AER input session." }
            ],
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/LlmMirrorPayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Mirrored exchange accepted.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/LlmMirrorResponse" } } } },
              "400": { "description": "Invalid mirrored exchange payload.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "403": { "description": "Missing, expired, revoked, or incorrectly scoped peripheral session.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/api/export": {
          "get": {
            "tags": ["network"],
            "summary": "Export network using conversion tools",
            "operationId": "exportNetwork",
            "security": [{ "cookieAuth": [] }],
            "parameters": [
              { "name": "network_id", "in": "query", "required": true, "schema": { "type": "string" } },
              { "name": "format", "in": "query", "required": true, "schema": { "type": "string", "enum": ["neuroml", "pynn", "nir", "onnx", "tflite", "biox6", "biox6-preview"] } },
              { "name": "addr", "in": "query", "required": false, "schema": { "type": "string" } }
            ],
            "responses": {
              "200": {
                "description": "Exported artifact file.",
                "content": {
                  "application/octet-stream": {
                    "schema": { "type": "string", "format": "binary" }
                  }
                }
              },
              "400": { "description": "Missing/invalid parameters.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "401": { "description": "Unauthorised.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "500": { "description": "Tool or file processing failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "503": { "description": "Snapshot source unavailable.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/auth/oidc/login": {
          "get": {
            "tags": ["oidc"],
            "summary": "Start browser OIDC login",
            "operationId": "startOidcLogin",
            "responses": {
              "303": { "description": "Redirect to OIDC authorisation endpoint." },
              "503": { "description": "OIDC not configured.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/auth/oidc/callback": {
          "get": {
            "tags": ["oidc"],
            "summary": "OIDC redirect callback handler",
            "operationId": "oidcCallback",
            "parameters": [
              { "name": "code", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "state", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "error", "in": "query", "required": false, "schema": { "type": "string" } },
              { "name": "error_description", "in": "query", "required": false, "schema": { "type": "string" } }
            ],
            "responses": {
              "303": { "description": "Redirect to app after successful token exchange." },
              "400": { "description": "Invalid callback payload.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        },
        "/auth/oidc/exchange": {
          "post": {
            "tags": ["oidc"],
            "summary": "Exchange OIDC tokens for local session",
            "operationId": "oidcExchange",
            "requestBody": {
              "required": true,
              "content": {
                "application/json": {
                  "schema": { "$ref": "#/components/schemas/OidcExchangePayload" }
                }
              }
            },
            "responses": {
              "200": { "description": "Session established; cookie set." },
              "400": { "description": "Missing token payload.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "500": { "description": "OIDC validation failed.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } }
            }
          }
        }
      }
    });
    // Internal route: documented only where it is served.
    if state.export_mirror_activity {
        spec["paths"][mirror_peers::EXPORT_PATH] = json!({
          "get": {
            "tags": ["internal"],
            "summary": "Internal: this gateway's own mirrored-exchange state, for peer gateways",
            "description": "Internal, cluster-only. Served only with `--export-mirror-activity` (production: the ClusterIP control API that Gail mirrors through); a gateway without it answers 404. A peer gateway configured with `--mirror-activity-peers` reads it to defer simulation input while Gail mirrors an exchange through this process. No user auth: the answer is timing only. Requests carrying proxy forwarding headers (`Forwarded`, `X-Forwarded-For`, `X-Real-IP`) are answered 404, so the route is not reachable through an ingress. Reports local state only, without this gateway's own peers.",
            "operationId": "internalMirrorActivity",
            "x-internal": true,
            "parameters": [
              { "name": "network_id", "in": "query", "required": true, "schema": { "type": "string", "maxLength": 256 } }
            ],
            "responses": {
              "200": { "description": "`active`, `in_flight`, `idle_ms` (null before the first exchange), `hold_ms`, `retry_after_ms`.", "content": { "application/json": { "schema": { "type": "object" } } } },
              "400": { "description": "Missing or oversized network_id.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/ErrorResponse" } } } },
              "404": { "description": "Export not enabled on this gateway, or the request came through a proxy." }
            }
          }
        });
    }
    spec
}

async fn api_auth_middleware(
    State(state): State<Arc<AppState>>,
    mut req: axum::http::Request<axum::body::Body>,
    next: middleware::Next,
) -> axum::response::Response {
    if state.auth.mode == AuthMode::None {
        // AARNN_RUST-G04: only a trusted peer may choose the identity.
        let peer = req
            .extensions()
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let header_user = peer
            .filter(|peer| state.trusted_proxies.contains(*peer))
            .and_then(|_| req.headers().get("x-nm-runtime-user"))
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let runtime_user = header_user
            .or_else(|| state.default_runtime_user.clone())
            .unwrap_or_else(|| "anonymous".to_string());
        req.extensions_mut().insert(AuthUser::local(runtime_user));
        return next.run(req).await;
    }
    let path = api_request_path(&req);
    if is_public_api_path(&path) {
        return next.run(req).await;
    }
    let access_requirement = api_access_requirement(req.method(), &path).map(|requirement| {
        tenancy_access_requirement(state.tenancy.is_some(), req.method(), &path, requirement)
    });
    let jar = CookieJar::from_headers(req.headers());
    if let Some(user) = session_auth_user(&state, &jar).await {
        if let Some(requirement) = access_requirement {
            if !user.can_access(requirement) {
                return insufficient_service_access_response(&user, requirement);
            }
        }
        req.extensions_mut().insert(user);
        return next.run(req).await;
    }
    match bearer_auth_user(&state, req.headers()).await {
        Ok(Some(user)) => {
            if let Some(requirement) = access_requirement {
                if !user.can_access(requirement) {
                    return insufficient_service_access_response(&user, requirement);
                }
            }
            req.extensions_mut().insert(user);
            return next.run(req).await;
        }
        Ok(None) => {}
        Err(_) => return central_auth_unavailable_response(),
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "unauthorized" })),
    )
        .into_response()
}

async fn auth_mode_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(AuthModeResponse {
        mode: state.auth.mode.as_str().to_string(),
        allow_signup: state.auth.allow_signup,
        central_auth: state.auth.central.is_some(),
    })
}

async fn api_config(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(UiConfigResponse {
        default_orchestrator: state.default_orchestrator.clone(),
        default_network: state.default_network.clone(),
        default_node: state.default_node.clone(),
        default_runtime_user: state.default_runtime_user.clone(),
        shared_login_url: state.commerce.shared_login_url.clone(),
        token_vault_url: state.commerce.token_vault_url.clone(),
        buy_tokens_url: state.commerce.buy_tokens_url.clone(),
        billing_dashboard_url: state.commerce.billing_dashboard_url.clone(),
        billing_admin_url: state.commerce.billing_admin_url.clone(),
        neuron_daily_rate: state.token_pricing.neuron_daily_rate,
    })
}

async fn me(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    jar: CookieJar,
) -> axum::response::Response {
    if state.auth.mode == AuthMode::None {
        return Json(json!({
            "authenticated": false,
            "mode": "none",
            "user": Value::Null,
            "username": Value::Null,
            "role": Value::Null,
            "groups": Vec::<String>::new(),
            "email": Value::Null,
            "active_team": Value::Null,
            "team_count": 0,
            "pending_invitation_count": 0,
            "is_admin": false,
            "service_access": json!({}),
            "visible_services": Vec::<String>::new(),
        }))
        .into_response();
    }
    if let Some(user) = session_auth_user(&state, &jar).await {
        return Json(authenticated_identity_payload(&user)).into_response();
    }
    match bearer_auth_user(&state, &headers).await {
        Ok(Some(user)) => return Json(authenticated_identity_payload(&user)).into_response(),
        Ok(None) => {}
        Err(_) => return central_auth_unavailable_response(),
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "unauthorized" })),
    )
        .into_response()
}

async fn login(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Json(payload): Json<LoginPayload>,
) -> impl IntoResponse {
    if state.auth.mode != AuthMode::Local {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "local auth disabled" })),
        )
            .into_response();
    }
    let username = payload.username.trim();
    let password = payload.password.trim();
    if username.is_empty() || password.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing credentials" })),
        )
            .into_response();
    }
    if let Some(central) = state.auth.central.as_ref() {
        let response = match central.login(username, password).await {
            Ok(response) => response,
            Err(err) => {
                let status = err.status.unwrap_or(502);
                let error = err
                    .payload
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("central_auth_failed");
                let details = err
                    .payload
                    .get("details")
                    .and_then(Value::as_str)
                    .unwrap_or(err.message.as_str());
                return (
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    Json(json!({
                        "error": error,
                        "details": details,
                    })),
                )
                    .into_response();
            }
        };
        let access_token = match response
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => Some(value.to_string()),
            None => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "central_auth_invalid", "details": "central auth did not return an access token" })),
                )
                    .into_response();
            }
        };
        let Some(auth_user) = AuthUser::from_central_login(&response, username, access_token)
        else {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": "central_auth_invalid", "details": "central auth did not return a username" })),
            )
                .into_response();
        };
        let (jar, session_id) = match store_browser_session(&state, jar, &auth_user).await {
            Ok(result) => result,
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("failed to persist session: {}", err) })),
                )
                    .into_response();
            }
        };
        chain_sync_identity_best_effort(&state, &auth_user, "local", None, "login").await;
        chain_record_login_best_effort(
            &state,
            &auth_user.username,
            "local",
            Some(session_id),
            "login",
        )
        .await;
        return (jar, Json(login_success_payload(&auth_user))).into_response();
    }

    let users = load_users_fresh(&state).await;
    let user = match users.find_by_username(username) {
        Some(u) => u,
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "invalid credentials" })),
            )
                .into_response();
        }
    };
    let hash = match user.password_hash.as_deref() {
        Some(h) => h,
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "invalid credentials" })),
            )
                .into_response();
        }
    };
    if !verify_password(hash, password) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid credentials" })),
        )
            .into_response();
    }

    let auth_user = AuthUser::local(username.to_string());
    let (jar, session_id) = match store_browser_session(&state, jar, &auth_user).await {
        Ok(result) => result,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to persist session: {}", err) })),
            )
                .into_response();
        }
    };
    chain_sync_identity_best_effort(&state, &auth_user, "local", None, "login").await;
    chain_record_login_best_effort(&state, username, "local", Some(session_id), "login").await;
    (jar, Json(login_success_payload(&auth_user))).into_response()
}

async fn signup(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<SignupPayload>,
) -> impl IntoResponse {
    if state.auth.mode != AuthMode::Local {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "local auth disabled" })),
        )
            .into_response();
    }
    if !state.auth.allow_signup {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "signup disabled" })),
        )
            .into_response();
    }
    if state.auth.central.is_some() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "signup disabled" })),
        )
            .into_response();
    }
    let username = payload.username.trim();
    let password = payload.password.trim();
    if username.is_empty() || password.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing credentials" })),
        )
            .into_response();
    }

    let hash = match hash_password(password) {
        Ok(h) => h,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    if let Err(err) = modify_users(&state, |users| {
        if users.find_by_username(username).is_some() {
            anyhow::bail!("user exists");
        }
        users.users.push(UserRecord {
            username: username.to_string(),
            password_hash: Some(hash.clone()),
            oidc_subject: None,
            oidc_issuer: None,
            email: None,
            created_at: now_ts(),
            config: None,
        });
        Ok(())
    })
    .await
    {
        let code = if err.to_string() == "user exists" {
            StatusCode::CONFLICT
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        return (code, Json(json!({ "error": err.to_string() }))).into_response();
    }
    let auth_user = AuthUser::local(username.to_string());
    chain_sync_identity_best_effort(&state, &auth_user, "local", None, "signup").await;
    Json(json!({ "ok": true })).into_response()
}

async fn logout(State(state): State<Arc<AppState>>, jar: CookieJar) -> impl IntoResponse {
    if let Some(cookie) = jar.get("nm_session") {
        let session_id = cookie.value().to_string();
        let _ = state.session_store.delete(&session_id).await;
    }
    let expired = session_cookie("", 0, state.auth.session_cookie_secure);
    let jar = jar.remove(expired);
    (jar, Json(json!({ "ok": true })))
}

async fn access_exchange(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Form(payload): Form<AccessExchangePayload>,
) -> impl IntoResponse {
    let next_path = safe_next_path(payload.next);
    let Some(central) = state.auth.central.as_ref() else {
        return Redirect::to(&next_path).into_response();
    };
    let Some(access_token) = payload
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Redirect::to(&next_path).into_response();
    };
    let session = match central.session(access_token).await {
        Ok(session) => session,
        Err(_) => return Redirect::to(&next_path).into_response(),
    };
    if !session.authenticated {
        return Redirect::to(&next_path).into_response();
    }
    let Some(auth_user) = AuthUser::from_central_session(&session, Some(access_token.to_string()))
    else {
        return Redirect::to(&next_path).into_response();
    };
    let (jar, session_id) = match store_browser_session(&state, jar, &auth_user).await {
        Ok(result) => result,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to persist session: {}", err) })),
            )
                .into_response();
        }
    };
    chain_sync_identity_best_effort(
        &state,
        &auth_user,
        "central_access",
        None,
        "access_exchange",
    )
    .await;
    chain_record_login_best_effort(
        &state,
        &auth_user.username,
        "central_access",
        Some(session_id),
        "access_exchange",
    )
    .await;
    (jar, Redirect::to(&next_path)).into_response()
}

fn pricing_payload(pricing: &TokenPricing) -> Value {
    json!({
        "create_workspace": pricing.create_workspace,
        "import_workspace": pricing.import_workspace,
        "start_workspace": pricing.start_workspace,
        "repeat_workspace": pricing.repeat_workspace,
        "step_workspace": pricing.step_workspace,
    })
}

async fn chain_sync_identity_best_effort(
    state: &AppState,
    user: &AuthUser,
    provider: &str,
    subject: Option<String>,
    source: &str,
) {
    let Some(chain) = state.chain.as_ref() else {
        return;
    };
    let payload = NmChainIdentityUpsertRequest {
        request_id: None,
        user_id: user.username.clone(),
        role: Some(user.role.clone()),
        email: user.email.clone(),
        provider: Some(provider.to_string()),
        subject,
        meta: json!({
            "source": source,
            "groups": user.groups.clone(),
            "active_team": user.active_team.clone(),
            "team_count": user.team_count,
            "pending_invitation_count": user.pending_invitation_count,
            "is_admin": user.is_admin,
            "service_access": user.service_access.clone(),
            "visible_services": user.visible_services(),
        }),
    };
    if let Err(err) = chain.upsert_identity(&payload).await {
        eprintln!(
            "[warn] nmchain identity upsert failed for {}: {}",
            user.username, err
        );
    }
}

async fn chain_record_login_best_effort(
    state: &AppState,
    username: &str,
    auth_mode: &str,
    session_id: Option<String>,
    source: &str,
) {
    let Some(chain) = state.chain.as_ref() else {
        return;
    };
    let payload = NmChainLoginObservedRequest {
        request_id: None,
        user_id: username.to_string(),
        system: chain.app_id().to_string(),
        auth_mode: Some(auth_mode.to_string()),
        session_id,
        remote_addr: None,
        meta: json!({ "source": source }),
    };
    if let Err(err) = chain.observe_login(&payload).await {
        eprintln!(
            "[warn] nmchain login record failed for {}: {}",
            username, err
        );
    }
}

async fn chain_token_snapshot(
    state: &AppState,
    username: &str,
) -> anyhow::Result<Option<NmChainAccountSnapshot>> {
    let Some(chain) = state.chain.as_ref() else {
        return Ok(None);
    };
    chain
        .account_snapshot("user", username)
        .await
        .map(Some)
        .context("failed to fetch nmchain token snapshot")
}

async fn chain_token_entries(
    state: &AppState,
    username: &str,
    limit: usize,
) -> anyhow::Result<Vec<aarnn_rust::nmchain::NmChainLedgerEntry>> {
    let Some(chain) = state.chain.as_ref() else {
        return Ok(Vec::new());
    };
    let response: NmChainLedgerResponse = chain
        .ledger_entries("user", username, limit)
        .await
        .context("failed to fetch nmchain token ledger")?;
    Ok(response.entries)
}

async fn shared_token_snapshot(
    state: &AppState,
    access_token: &str,
) -> Result<Option<CentralTokenSnapshot>, CentralApiError> {
    let Some(billing) = state.auth.billing.as_ref() else {
        return Ok(None);
    };
    billing.token_snapshot(access_token).await.map(Some)
}

async fn shared_token_entries(
    state: &AppState,
    access_token: &str,
    limit: usize,
) -> Result<Vec<aarnn_rust::central_auth::CentralTokenLedgerEntry>, CentralApiError> {
    let Some(billing) = state.auth.billing.as_ref() else {
        return Ok(Vec::new());
    };
    let response: CentralTokenLedgerResponse = billing.token_ledger(access_token, limit).await?;
    Ok(response.entries)
}

async fn ensure_token_budget(state: &AppState, user: &AuthUser, cost: i64) -> anyhow::Result<()> {
    if cost <= 0 {
        return Ok(());
    }
    if let Some(access_token) = user.access_token.as_deref() {
        if let Some(snapshot) = shared_token_snapshot(state, access_token)
            .await
            .map_err(|err| anyhow::anyhow!(err.to_string()))?
        {
            if snapshot.available < cost {
                anyhow::bail!(
                    "insufficient tokens: need {}, available {}",
                    cost,
                    snapshot.available
                );
            }
            return Ok(());
        }
    }
    let Some(snapshot) = chain_token_snapshot(state, &user.username).await? else {
        return Ok(());
    };
    if snapshot.available < cost {
        anyhow::bail!(
            "insufficient tokens: need {}, available {}",
            cost,
            snapshot.available
        );
    }
    Ok(())
}

async fn debit_tokens(
    state: &AppState,
    user: &AuthUser,
    amount: i64,
    request_id: String,
    meta: Value,
) -> anyhow::Result<()> {
    if amount <= 0 {
        return Ok(());
    }
    if let Some(access_token) = user.access_token.as_deref() {
        if let Some(billing) = state.auth.billing.as_ref() {
            let response: CentralTokenActionResponse = billing
                .debit_tokens(access_token, amount, &request_id, meta)
                .await
                .map_err(|err| anyhow::anyhow!(err.to_string()))?;
            let used_total = response.used.unwrap_or_else(|| {
                response
                    .entry
                    .as_ref()
                    .map(|entry| entry.delta.abs())
                    .unwrap_or(amount)
            });
            let shortfall = response.shortfall.unwrap_or_else(|| {
                response
                    .entry
                    .as_ref()
                    .map(|entry| entry.shortfall)
                    .unwrap_or(0)
            });
            if shortfall > 0 || used_total < amount {
                anyhow::bail!(
                    "token debit shortfall: {}",
                    shortfall.max(amount - used_total)
                );
            }
            return Ok(());
        }
    }
    let Some(chain) = state.chain.as_ref() else {
        return Ok(());
    };
    let result = chain
        .apply_token(&NmChainTokenMutationRequest {
            request_id: Some(request_id),
            account_scope: "user".to_string(),
            account_id: user.username.to_string(),
            entry_type: "debit".to_string(),
            delta: -amount,
            meta,
        })
        .await
        .context("failed to debit tokens from nmchain")?;
    if let Some(entry) = result.entry {
        if entry.shortfall > 0 {
            anyhow::bail!("token debit shortfall: {}", entry.shortfall);
        }
    }
    Ok(())
}

async fn refund_tokens(
    state: &AppState,
    user: &AuthUser,
    amount: i64,
    request_id: String,
    meta: Value,
) {
    if amount <= 0 {
        return;
    }
    if let Some(access_token) = user.access_token.as_deref() {
        if let Some(billing) = state.auth.billing.as_ref() {
            if let Err(err) = billing
                .refund_tokens(access_token, amount, &request_id, meta)
                .await
            {
                eprintln!(
                    "[warn] billing refund failed for {}: {}",
                    user.username, err
                );
            }
            return;
        }
    }
    let Some(chain) = state.chain.as_ref() else {
        return;
    };
    let payload = NmChainTokenMutationRequest {
        request_id: Some(request_id),
        account_scope: "user".to_string(),
        account_id: user.username.to_string(),
        entry_type: "refund".to_string(),
        delta: amount,
        meta,
    };
    if let Err(err) = chain.apply_token(&payload).await {
        eprintln!(
            "[warn] nmchain refund failed for {}: {}",
            user.username, err
        );
    }
}

async fn tokens_balance(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> axum::response::Response {
    let pricing = pricing_payload(&state.token_pricing);
    let neuron_daily_rate = state.token_pricing.neuron_daily_rate;
    let token_vault_url = state.commerce.token_vault_url.clone();
    let buy_tokens_url = state.commerce.buy_tokens_url.clone();
    let billing_dashboard_url = state.commerce.billing_dashboard_url.clone();
    let billing_admin_url = state.commerce.billing_admin_url.clone();
    if let Some(access_token) = user.access_token.as_deref() {
        if let Some(billing) = state.auth.billing.as_ref() {
            return match billing.token_snapshot(access_token).await {
                Ok(snapshot) => Json(json!({
                    "configured": true,
                    "pricing": pricing,
                    "balance": snapshot.balance,
                    "tokens": snapshot.tokens,
                    "paid_balance": snapshot.paid_balance,
                    "free_balance": snapshot.free_balance,
                    "available": snapshot.available,
                    "reserved": snapshot.reserved,
                    "in_use": snapshot.in_use,
                    "capacity": snapshot.capacity,
                    "display_capacity": snapshot.display_capacity,
                    "low_threshold": snapshot.low_threshold,
                    "status": snapshot.status,
                    "last_topup_tokens": snapshot.last_topup_tokens,
                    "last_topup_at": snapshot.last_topup_at,
                    "updated_at": snapshot.updated_at,
                    "spent_total": snapshot.spent_total,
                    "cashout_total": snapshot.cashout_total,
                    "shortfall_total": snapshot.shortfall_total,
                    "free_grant_total": snapshot.free_grant_total,
                    "identity": snapshot.identity,
                    "neuron_daily_rate": neuron_daily_rate,
                    "token_vault_url": token_vault_url,
                    "buy_tokens_url": buy_tokens_url,
                    "billing_dashboard_url": billing_dashboard_url,
                    "billing_admin_url": billing_admin_url,
                }))
                .into_response(),
                Err(err) => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": err.to_string() })),
                )
                    .into_response(),
            };
        }
    }
    match chain_token_snapshot(&state, &user.username).await {
        Ok(Some(snapshot)) => Json(json!({
            "configured": true,
            "pricing": pricing,
            "balance": snapshot.balance,
            "tokens": snapshot.tokens,
            "paid_balance": snapshot.paid_balance,
            "free_balance": snapshot.free_balance,
            "available": snapshot.available,
            "reserved": snapshot.reserved,
            "in_use": snapshot.in_use,
            "capacity": snapshot.capacity,
            "display_capacity": snapshot.display_capacity,
            "low_threshold": snapshot.low_threshold,
            "status": snapshot.status,
            "last_topup_tokens": snapshot.last_topup_tokens,
            "last_topup_at": snapshot.last_topup_at,
            "updated_at": snapshot.updated_at,
            "spent_total": snapshot.spent_total,
            "cashout_total": snapshot.cashout_total,
            "shortfall_total": snapshot.shortfall_total,
            "free_grant_total": snapshot.free_grant_total,
            "identity": snapshot.identity,
            "neuron_daily_rate": neuron_daily_rate,
            "token_vault_url": token_vault_url,
            "buy_tokens_url": buy_tokens_url,
            "billing_dashboard_url": billing_dashboard_url,
            "billing_admin_url": billing_admin_url,
        }))
        .into_response(),
        Ok(None) => Json(json!({
            "configured": false,
            "pricing": pricing,
            "balance": 0,
            "tokens": 0,
            "paid_balance": 0,
            "free_balance": 0,
            "available": 0,
            "reserved": 0,
            "in_use": 0,
            "capacity": 0,
            "display_capacity": 1,
            "low_threshold": 0,
            "status": "unconfigured",
            "last_topup_tokens": 0,
            "last_topup_at": null,
            "updated_at": null,
            "spent_total": 0,
            "cashout_total": 0,
            "shortfall_total": 0,
            "free_grant_total": 0,
            "identity": null,
            "neuron_daily_rate": neuron_daily_rate,
            "token_vault_url": token_vault_url,
            "buy_tokens_url": buy_tokens_url,
            "billing_dashboard_url": billing_dashboard_url,
            "billing_admin_url": billing_admin_url,
        }))
        .into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn tokens_ledger(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<TokenLedgerQuery>,
) -> axum::response::Response {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    if let Some(access_token) = user.access_token.as_deref() {
        if state.auth.billing.is_some() {
            return match shared_token_entries(&state, access_token, limit).await {
                Ok(entries) => Json(json!({
                    "configured": true,
                    "entries": entries,
                }))
                .into_response(),
                Err(err) => (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": err.to_string() })),
                )
                    .into_response(),
            };
        }
    }
    match chain_token_entries(&state, &user.username, limit).await {
        Ok(entries) => Json(json!({
            "configured": state.chain.is_some(),
            "entries": entries,
        }))
        .into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn get_user_config(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> axum::response::Response {
    if state.auth.mode == AuthMode::None {
        return Json(json!({ "config": {} })).into_response();
    }
    let users = load_users_fresh(&state).await;
    if let Some(rec) = users.find_by_username(&user.username) {
        return Json(json!({ "config": rec.config.clone().unwrap_or_else(|| json!({})) }))
            .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "user not found" })),
    )
        .into_response()
}

async fn set_user_config(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<UserConfigPayload>,
) -> axum::response::Response {
    if state.auth.mode == AuthMode::None {
        return Json(json!({ "ok": true })).into_response();
    }
    if let Err(err) = modify_users(&state, |users| {
        let rec = match users.find_by_username_mut(&user.username) {
            Some(rec) => rec,
            None => {
                users.users.push(UserRecord {
                    username: user.username.clone(),
                    password_hash: None,
                    oidc_subject: None,
                    oidc_issuer: None,
                    email: None,
                    created_at: now_ts(),
                    config: None,
                });
                users.find_by_username_mut(&user.username).unwrap()
            }
        };
        rec.config = Some(payload.config.clone());
        Ok(())
    })
    .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

async fn runtime_status(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> axum::response::Response {
    match state
        .runtime
        .runtime_status_for_users(&user.username, runtime_workspace_scope_owners(&user))
        .await
    {
        Ok(mut status) => {
            enrich_workspace_summaries_with_distribution(state.as_ref(), &mut status.workspaces)
                .await;
            Json(status).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Clone, Debug, Serialize)]
struct RuntimeResourceSample {
    observed_at_unix_ms: u64,
    cgroup_version: Option<u8>,
    process_rss_bytes: Option<u64>,
    cgroup_memory_current_bytes: Option<u64>,
    cgroup_memory_peak_bytes: Option<u64>,
    cgroup_memory_limit_bytes: Option<u64>,
    cgroup_memory_fail_count: Option<u64>,
    cgroup_oom_count: Option<u64>,
    cgroup_oom_kill_count: Option<u64>,
}

fn read_counter(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_cgroup_event(path: &std::path::Path, key: &str) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.next()? == key).then(|| fields.next()?.parse().ok())?
        })
}

fn read_process_rss_bytes(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| {
            let rest = line.strip_prefix("VmRSS:")?;
            let mut fields = rest.split_whitespace();
            let kilobytes = fields.next()?.parse::<u64>().ok()?;
            (fields.next()? == "kB").then(|| kilobytes.saturating_mul(1024))
        })
}

fn read_memory_limit(path: &std::path::Path) -> Option<u64> {
    let limit = read_counter(path)?;
    // cgroup v1 uses a very large numeric sentinel for an unlimited limit.
    (limit < (1_u64 << 60)).then_some(limit)
}

fn runtime_resource_sample(
    cgroup_root: &std::path::Path,
    proc_status: &std::path::Path,
    observed_at_unix_ms: u64,
) -> RuntimeResourceSample {
    let v2_current = cgroup_root.join("memory.current");
    let v1_root = cgroup_root.join("memory");
    let (cgroup_version, current, peak, limit, fail_count, oom_count, oom_kill_count) =
        if v2_current.exists() {
            let events = cgroup_root.join("memory.events");
            (
                Some(2),
                read_counter(&v2_current),
                read_counter(&cgroup_root.join("memory.peak")),
                std::fs::read_to_string(cgroup_root.join("memory.max"))
                    .ok()
                    .and_then(|raw| raw.trim().parse::<u64>().ok()),
                None,
                read_cgroup_event(&events, "oom"),
                read_cgroup_event(&events, "oom_kill"),
            )
        } else if v1_root.join("memory.usage_in_bytes").exists() {
            (
                Some(1),
                read_counter(&v1_root.join("memory.usage_in_bytes")),
                read_counter(&v1_root.join("memory.max_usage_in_bytes")),
                read_memory_limit(&v1_root.join("memory.limit_in_bytes")),
                read_counter(&v1_root.join("memory.failcnt")),
                None,
                None,
            )
        } else {
            (None, None, None, None, None, None, None)
        };

    RuntimeResourceSample {
        observed_at_unix_ms,
        cgroup_version,
        process_rss_bytes: read_process_rss_bytes(proc_status),
        cgroup_memory_current_bytes: current,
        cgroup_memory_peak_bytes: peak,
        cgroup_memory_limit_bytes: limit,
        cgroup_memory_fail_count: fail_count,
        cgroup_oom_count: oom_count,
        cgroup_oom_kill_count: oom_kill_count,
    }
}

async fn runtime_resources(Extension(_user): Extension<AuthUser>) -> impl IntoResponse {
    let observed_at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64;
    Json(runtime_resource_sample(
        std::path::Path::new("/sys/fs/cgroup"),
        std::path::Path::new("/proc/self/status"),
        observed_at_unix_ms,
    ))
}

async fn runtime_workspaces(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> axum::response::Response {
    match state
        .runtime
        .list_workspaces_for_users(runtime_workspace_scope_owners(&user))
        .await
    {
        Ok(mut workspaces) => {
            enrich_workspace_summaries_with_distribution(state.as_ref(), &mut workspaces).await;
            Json(workspaces).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn create_runtime_workspace(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<WorkspaceCreateRequest>,
) -> axum::response::Response {
    let (limits, entitlement) = match tenancy_workspace_limits(
        &state,
        &user,
        &user.username,
        true,
        payload.auto_start.unwrap_or(false),
    )
    .await
    {
        Ok(gate) => gate,
        Err(response) => return response,
    };
    let cost = state.token_pricing.create_workspace;
    if let Err(err) = ensure_token_budget(&state, &user, cost).await {
        return (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({ "error": err.to_string(), "required_tokens": cost })),
        )
            .into_response();
    }
    match state
        .runtime
        .create_workspace_with_limits(&user.username, payload, limits)
        .await
    {
        Ok(detail) => {
            if cost > 0 {
                let workspace_id = detail.summary.workspace_id.clone();
                let request_id = format!(
                    "aarnn:create:{}:{}",
                    user.username.trim(),
                    workspace_id.trim()
                );
                let debit = debit_tokens(
                    &state,
                    &user,
                    cost,
                    request_id,
                    json!({
                        "operation": "create_workspace",
                        "workspace_id": workspace_id,
                        "network_id": detail.summary.network_id,
                        "source": "aarnn_web_ui",
                    }),
                )
                .await;
                if let Err(err) = debit {
                    let _ = state
                        .runtime
                        .delete_workspace(&user.username, &detail.summary.workspace_id)
                        .await;
                    return (
                        StatusCode::PAYMENT_REQUIRED,
                        Json(json!({ "error": err.to_string(), "required_tokens": cost })),
                    )
                        .into_response();
                }
            }
            Json(detail).into_response()
        }
        Err(err) => neuron_cap_error_response(&err, entitlement.as_ref()).unwrap_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response()
        }),
    }
}

/// The entitlement that bounds `owner`, or `None` when quotas do not apply
/// (tenancy disabled, or the caller is an administrator acting for staff).
async fn tenancy_entitlement(
    state: &AppState,
    user: &AuthUser,
    owner: &str,
) -> Result<Option<Entitlement>, axum::response::Response> {
    let Some(tenancy) = state.tenancy.as_ref() else {
        return Ok(None);
    };
    if user.is_admin && owner.eq_ignore_ascii_case(user.username.trim()) {
        return Ok(None);
    }
    if owner.eq_ignore_ascii_case("system") {
        return Ok(None);
    }
    tenancy.entitlement(owner).await.map(Some).map_err(|err| {
        eprintln!("[warn] tenancy entitlement lookup failed for an owner: {err}");
        let mut response = (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "entitlement_service_unavailable",
                "details": "The subscription service could not be reached; try again shortly.",
            })),
        )
            .into_response();
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        response
    })
}

async fn tenant_usage(state: &AppState, owner: &str) -> anyhow::Result<TenantUsage> {
    let workspaces = state.runtime.list_workspaces(owner).await?;
    let devices = state.runtime.owner_peripheral_principals(owner).await?;
    Ok(TenantUsage {
        networks: workspaces.len() as u64,
        running_networks: workspaces
            .iter()
            .filter(|workspace| workspace.running)
            .count() as u64,
        devices: devices.len() as u64,
    })
}

fn tenancy_usage_error_response(err: anyhow::Error) -> axum::response::Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": format!("failed to count workspace usage: {err}") })),
    )
        .into_response()
}

fn quota_denied_response(
    decision: &QuotaDecision,
    entitlement: &Entitlement,
) -> Option<axum::response::Response> {
    match decision {
        QuotaDecision::Allowed => None,
        QuotaDecision::SubscriptionRequired => Some(
            (
                StatusCode::PAYMENT_REQUIRED,
                Json(json!({
                    "error": "subscription_required",
                    "details": "An active AARNN hosting subscription is required for this operation.",
                    "service_key": aarnn_rust::tenancy::TENANCY_SERVICE_KEY,
                })),
            )
                .into_response(),
        ),
        QuotaDecision::Exceeded { quota, limit, used } => Some(
            (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "quota_exceeded",
                    "details": format!("Your plan allows {limit} ({quota}); {used} in use."),
                    "quota": quota,
                    "limit": limit,
                    "used": used,
                    "plan_id": entitlement.plan_id,
                })),
            )
                .into_response(),
        ),
    }
}

fn neuron_cap_error_response(
    err: &anyhow::Error,
    entitlement: Option<&Entitlement>,
) -> Option<axum::response::Response> {
    let exceeded = err.downcast_ref::<NeuronCapExceeded>()?;
    Some(
        (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "quota_exceeded",
                "details": exceeded.to_string(),
                "quota": "max_neurons_per_network",
                "limit": exceeded.cap,
                "used": exceeded.total,
                "plan_id": entitlement.and_then(|entitlement| entitlement.plan_id.clone()),
            })),
        )
            .into_response(),
    )
}

/// The plan limits for a new or imported brain, or a denial response.
async fn tenancy_workspace_limits(
    state: &AppState,
    user: &AuthUser,
    owner: &str,
    creating: bool,
    auto_start: bool,
) -> Result<(WorkspaceLimits, Option<Entitlement>), axum::response::Response> {
    let Some(entitlement) = tenancy_entitlement(state, user, owner).await? else {
        return Ok((WorkspaceLimits::default(), None));
    };
    let usage = tenant_usage(state, owner)
        .await
        .map_err(tenancy_usage_error_response)?;
    let decision = if creating {
        check_create(&entitlement, usage)
    } else if entitlement.active {
        QuotaDecision::Allowed
    } else {
        QuotaDecision::SubscriptionRequired
    };
    if let Some(response) = quota_denied_response(&decision, &entitlement) {
        return Err(response);
    }
    if auto_start {
        let decision = check_start(&entitlement, usage, false);
        if let Some(response) = quota_denied_response(&decision, &entitlement) {
            return Err(response);
        }
    }
    let cap = neuron_cap(&entitlement);
    if cap == 0 {
        let decision = QuotaDecision::Exceeded {
            quota: "max_neurons_per_network",
            limit: 0,
            used: 0,
        };
        return Err(quota_denied_response(&decision, &entitlement)
            .expect("an exceeded decision always has a response"));
    }
    Ok((
        WorkspaceLimits {
            max_total_neurons: cap,
        },
        Some(entitlement),
    ))
}

/// The owner of a workspace an AER call addresses: the caller's own, or one
/// whose owner granted the caller (a device principal) peripheral access.
async fn resolve_peripheral_workspace_owner(
    state: &AppState,
    user: &AuthUser,
    workspace_id: &str,
    requested_owner: Option<&str>,
) -> Result<String, axum::response::Response> {
    let owner = requested_owner.unwrap_or_default().trim();
    if owner.is_empty() || owner.eq_ignore_ascii_case(user.username.trim()) {
        return Ok(user.username.clone());
    }
    if user.is_admin && owner.eq_ignore_ascii_case("system") {
        return Ok("system".to_string());
    }
    if state
        .runtime
        .workspace_grants_principal(owner, workspace_id, &user.username)
        .await
    {
        return Ok(owner.to_string());
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "workspace owner access denied" })),
    )
        .into_response())
}

#[derive(Deserialize, Default)]
struct RuntimeWorkspaceAerOutputQuery {
    owner: Option<String>,
    since_step: Option<u64>,
}

async fn runtime_workspace_aer_inject(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
    Json(payload): Json<WorkspaceAerInjectRequest>,
) -> axum::response::Response {
    let owner = match resolve_peripheral_workspace_owner(
        &state,
        &user,
        &workspace_id,
        query.owner.as_deref(),
    )
    .await
    {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    // Quotas belong to the brain's owner, whoever sends the frame.
    match tenancy_entitlement(&state, &user, &owner).await {
        Err(response) => return response,
        Ok(Some(entitlement)) if !entitlement.active => {
            if let Some(response) =
                quota_denied_response(&QuotaDecision::SubscriptionRequired, &entitlement)
            {
                return response;
            }
        }
        Ok(_) => {}
    }
    let num_sensory = match state
        .runtime
        .workspace_sensory_len(&owner, &workspace_id)
        .await
    {
        Ok(len) => len,
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let aer_payload = match decode_hex_payload(payload.aer_payload_hex) {
        Ok(bytes) => bytes,
        Err(response) => return response.into_response(),
    };
    let spike_indices = payload.spike_indices.unwrap_or_default();
    if aer_payload.is_empty() && spike_indices.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "provide spike_indices or aer_payload_hex" })),
        )
            .into_response();
    }
    if let Some(index) = spike_indices
        .iter()
        .copied()
        .find(|index| *index as usize >= num_sensory)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "spike index {index} is outside the workspace's {num_sensory} sensory neurons"
                )
            })),
        )
            .into_response();
    }
    let frame = match spikes_from_transport(
        &aer_payload,
        payload.aer_base.unwrap_or(0),
        &spike_indices,
        num_sensory,
    ) {
        Ok(frame) => frame,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };
    match state
        .runtime
        .queue_workspace_sensory(&owner, &workspace_id, frame)
        .await
    {
        Ok(response) => (StatusCode::ACCEPTED, Json(response)).into_response(),
        Err(err) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn runtime_workspace_aer_output(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceAerOutputQuery>,
) -> axum::response::Response {
    let owner = match resolve_peripheral_workspace_owner(
        &state,
        &user,
        &workspace_id,
        query.owner.as_deref(),
    )
    .await
    {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state
        .runtime
        .workspace_aer_output(&owner, &workspace_id, query.since_step)
        .await
    {
        Ok(output) => Json(output).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn runtime_workspace_peripheral_grants(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state
        .runtime
        .workspace_peripheral_principals(&owner, &workspace_id)
        .await
    {
        Ok(grants) => Json(grants).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn grant_runtime_workspace_peripheral(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
    Json(payload): Json<WorkspacePeripheralGrantRequest>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    let principal = payload.principal.trim().to_string();
    if principal.eq_ignore_ascii_case(owner.trim()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "the owner already has access; grant a device principal" })),
        )
            .into_response();
    }
    if let Err(response) = state
        .runtime
        .workspace_peripheral_principals(&owner, &workspace_id)
        .await
        .map_err(|err| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response()
        })
    {
        return response;
    }
    match tenancy_entitlement(&state, &user, &owner).await {
        Err(response) => return response,
        Ok(Some(entitlement)) => {
            let usage = match tenant_usage(&state, &owner).await {
                Ok(usage) => usage,
                Err(err) => return tenancy_usage_error_response(err),
            };
            let already_counted = match state.runtime.owner_peripheral_principals(&owner).await {
                Ok(principals) => principals
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&principal)),
                Err(err) => return tenancy_usage_error_response(err),
            };
            let decision = check_device_grant(&entitlement, usage, already_counted);
            if let Some(response) = quota_denied_response(&decision, &entitlement) {
                return response;
            }
        }
        Ok(None) => {}
    }
    match state
        .runtime
        .grant_workspace_principal(&owner, &workspace_id, &principal)
        .await
    {
        Ok(grants) => (StatusCode::CREATED, Json(grants)).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn revoke_runtime_workspace_peripheral(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path((workspace_id, principal)): Path<(String, String)>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state
        .runtime
        .revoke_workspace_principal(&owner, &workspace_id, &principal)
        .await
    {
        Ok(grants) => Json(grants).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn runtime_tenancy_status(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> axum::response::Response {
    let owner = user.username.clone();
    let usage = match tenant_usage(&state, &owner).await {
        Ok(usage) => usage,
        Err(err) => return tenancy_usage_error_response(err),
    };
    let entitlement = match tenancy_entitlement(&state, &user, &owner).await {
        Ok(entitlement) => entitlement,
        Err(response) => return response,
    };
    Json(json!({
        "enabled": state.tenancy.is_some(),
        "owner": owner,
        "quotas_apply": entitlement.is_some(),
        "entitlement": entitlement,
        "usage": usage,
    }))
    .into_response()
}

async fn runtime_workspace_detail(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state.runtime.workspace_detail(&owner, &workspace_id).await {
        Ok(mut detail) => {
            enrich_workspace_summaries_with_distribution(
                state.as_ref(),
                std::slice::from_mut(&mut detail.summary),
            )
            .await;
            Json(detail).into_response()
        }
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn delete_runtime_workspace(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state.runtime.delete_workspace(&owner, &workspace_id).await {
        Ok(resp) => Json(resp).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn runtime_workspace_snapshot(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceSnapshotQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    if query.projection.as_deref() == Some("display") {
        let region = match resolve_display_region(
            query.region_min_x,
            query.region_min_y,
            query.region_min_z,
            query.region_max_x,
            query.region_max_y,
            query.region_max_z,
        ) {
            Ok(region) => region,
            Err(error) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
            }
        };
        let requested_mode = match query.display_mode.as_deref() {
            None | Some("") => None,
            Some("anatomical") => Some(DisplayMode::Anatomical),
            Some("synthetic_columns") => Some(DisplayMode::SyntheticColumns),
            Some(_) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "error": "unsupported display mode" })),
                )
                    .into_response();
            }
        };
        return match state
            .runtime
            .workspace_display_projection(
                &owner,
                &workspace_id,
                query.if_saved_after_ms,
                requested_mode,
                query.max_nodes.unwrap_or(512),
                query.max_edges.unwrap_or(4096),
                region,
            )
            .await
        {
            Ok(Some(projection)) => Json(json!({
                "workspace_id": projection.workspace_id,
                "saved_at_ms": projection.saved_at_ms,
                "snapshot_json": projection.snapshot_json,
                "snapshot_projection": "dashboard-v1",
                "snapshot_bytes": projection.snapshot_bytes,
                "display_snapshots": projection.display_snapshots,
            }))
            .into_response(),
            Ok(None) => StatusCode::NO_CONTENT.into_response(),
            Err(err)
                if err
                    .downcast_ref::<WorkspaceDisplayProjectionBusy>()
                    .is_some() =>
            {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": err.to_string(), "retryable": true })),
                )
                    .into_response()
            }
            Err(err) => (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response(),
        };
    }
    match state
        .runtime
        .workspace_saved_snapshot(&owner, &workspace_id, query.if_saved_after_ms)
        .await
    {
        Ok(Some(snapshot)) => Json(snapshot).into_response(),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn runtime_workspace_activity(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state
        .runtime
        .workspace_activity(&owner, &workspace_id)
        .await
    {
        Ok(activity) => Json(activity).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn runtime_workspace_topology(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceTopologyQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state
        .runtime
        .workspace_topology(
            &owner,
            &workspace_id,
            query.max_nodes.unwrap_or(512),
            query.max_edges.unwrap_or(4096),
        )
        .await
    {
        Ok(topology) => Json(topology).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn control_runtime_workspace(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
    Json(payload): Json<WorkspaceControlRequest>,
) -> axum::response::Response {
    let requirement =
        tenancy_workspace_control_requirement(state.tenancy.is_some(), payload.action);
    if !user.can_access(requirement) {
        return insufficient_service_access_response(&user, requirement);
    }
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    if matches!(
        payload.action,
        WorkspaceControlAction::Start
            | WorkspaceControlAction::Repeat
            | WorkspaceControlAction::Step
    ) {
        match tenancy_entitlement(&state, &user, &owner).await {
            Err(response) => return response,
            Ok(Some(entitlement)) => {
                let decision = if payload.action == WorkspaceControlAction::Step {
                    if entitlement.active {
                        QuotaDecision::Allowed
                    } else {
                        QuotaDecision::SubscriptionRequired
                    }
                } else {
                    let usage = match tenant_usage(&state, &owner).await {
                        Ok(usage) => usage,
                        Err(err) => return tenancy_usage_error_response(err),
                    };
                    let already_running = state
                        .runtime
                        .workspace_detail(&owner, &workspace_id)
                        .await
                        .map(|detail| detail.summary.running)
                        .unwrap_or(false);
                    check_start(&entitlement, usage, already_running)
                };
                if let Some(response) = quota_denied_response(&decision, &entitlement) {
                    return response;
                }
            }
            Ok(None) => {}
        }
    }
    let cost = state.token_pricing.control_cost(payload.action);
    if let Err(err) = ensure_token_budget(&state, &user, cost).await {
        return (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({ "error": err.to_string(), "required_tokens": cost })),
        )
            .into_response();
    }
    let action_name = control_action_label(payload.action);
    let debit_request_id = format!(
        "aarnn:control:{}:{}:{}:{}:{}",
        user.username.trim(),
        owner.trim(),
        workspace_id.trim(),
        action_name,
        now_ts()
    );
    if let Err(err) = debit_tokens(
        &state,
        &user,
        cost,
        debit_request_id.clone(),
        json!({
            "operation": "control_workspace",
            "workspace_owner": owner,
            "workspace_id": workspace_id,
            "action": action_name,
            "source": "aarnn_web_ui",
        }),
    )
    .await
    {
        return (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({ "error": err.to_string(), "required_tokens": cost })),
        )
            .into_response();
    }
    match state
        .runtime
        .control_workspace(&owner, &workspace_id, payload.action)
        .await
    {
        Ok(detail) => Json(detail).into_response(),
        Err(err) => {
            refund_tokens(
                &state,
                &user,
                cost,
                format!("refund:{}", debit_request_id),
                json!({
                    "operation": "control_workspace_refund",
                    "workspace_owner": owner,
                    "workspace_id": workspace_id,
                    "action": action_name,
                    "source": "aarnn_web_ui",
                }),
            )
            .await;
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response()
        }
    }
}

/// Cancel the snapshot import being prepared for a workspace. The running
/// network is not affected; the import request returns its cancellation.
async fn cancel_runtime_workspace_import(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    match state
        .runtime
        .cancel_workspace_import(&owner, &workspace_id)
        .await
    {
        Ok(cancelled) => Json(json!({ "cancelled": cancelled })).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn import_runtime_workspace(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<RuntimeWorkspaceOwnerQuery>,
    Json(payload): Json<WorkspaceImportRequest>,
) -> axum::response::Response {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    let (limits, entitlement) = match tenancy_workspace_limits(
        &state,
        &user,
        &owner,
        false,
        payload.auto_start.unwrap_or(false),
    )
    .await
    {
        Ok(gate) => gate,
        Err(response) => return response,
    };
    let cost = state.token_pricing.import_workspace;
    if let Err(err) = ensure_token_budget(&state, &user, cost).await {
        return (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({ "error": err.to_string(), "required_tokens": cost })),
        )
            .into_response();
    }
    let charge: Option<Arc<dyn aarnn_rust::runtime::ImportCharge>> = (cost > 0).then(|| {
        Arc::new(WorkspaceImportTokens {
            state: state.clone(),
            user: user.clone(),
            owner: owner.clone(),
            workspace_id: workspace_id.clone(),
            cost,
        }) as Arc<dyn aarnn_rust::runtime::ImportCharge>
    });
    match state
        .runtime
        .import_workspace_json_charged(&owner, &workspace_id, payload, limits, charge)
        .await
    {
        Ok(detail) => Json(detail).into_response(),
        Err(err) if err.is::<aarnn_rust::runtime::ImportChargeFailed>() => (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({ "error": err.to_string(), "required_tokens": cost })),
        )
            .into_response(),
        Err(err) => neuron_cap_error_response(&err, entitlement.as_ref())
            .or_else(|| sonata_error_response(&err))
            .unwrap_or_else(|| {
                (
                    import_error_status(&err),
                    Json(json!({ "error": err.to_string() })),
                )
                    .into_response()
            }),
    }
}

/// Tokens for a workspace import, charged by the import job when the
/// import commits (not when this request answers), with the job id in the
/// billing request id so that a repeated debit for the same job is not
/// charged twice.
struct WorkspaceImportTokens {
    state: Arc<AppState>,
    user: AuthUser,
    owner: String,
    workspace_id: String,
    cost: i64,
}

impl WorkspaceImportTokens {
    fn request_id(&self, job_id: &str) -> String {
        format!(
            "aarnn:import:{}:{}:{}:{}",
            self.user.username.trim(),
            self.owner.trim(),
            self.workspace_id.trim(),
            job_id
        )
    }

    fn meta(&self, job_id: &str) -> Value {
        json!({
            "operation": "import_workspace",
            "workspace_owner": self.owner,
            "workspace_id": self.workspace_id,
            "network_id": self.workspace_id,
            "import_job_id": job_id,
            "source": "aarnn_web_ui",
        })
    }
}

impl aarnn_rust::runtime::ImportCharge for WorkspaceImportTokens {
    fn charge(&self, job_id: &str) -> futures_util::future::BoxFuture<'static, anyhow::Result<()>> {
        let (state, user, cost) = (self.state.clone(), self.user.clone(), self.cost);
        let (request_id, meta) = (self.request_id(job_id), self.meta(job_id));
        Box::pin(async move { debit_tokens(&state, &user, cost, request_id, meta).await })
    }

    fn refund(&self, job_id: &str) -> futures_util::future::BoxFuture<'static, ()> {
        let (state, user, cost) = (self.state.clone(), self.user.clone(), self.cost);
        let (request_id, meta) = (self.request_id(job_id), self.meta(job_id));
        Box::pin(async move { refund_tokens(&state, &user, cost, request_id, meta).await })
    }
}

/// HTTP status of a failed workspace import: a cancelled import or one that
/// lost a race with another change is a conflict, a deleted workspace is
/// gone, no memory for the new engine is a temporary refusal.
fn import_error_status(err: &anyhow::Error) -> StatusCode {
    if err.is::<aarnn_rust::runner::ImportCancelled>()
        || err.is::<aarnn_rust::runtime::WorkspaceImportConflict>()
    {
        StatusCode::CONFLICT
    } else if err.is::<aarnn_rust::runtime::WorkspaceDeleted>() {
        StatusCode::GONE
    } else if err.is::<aarnn_rust::runtime::ImportMemoryRefused>() {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_REQUEST
    }
}

/// A SONATA import failure as a structured response (`kind`, `message`,
/// `hint`, `path`, `retryable`) that clients and agents can act on.
fn sonata_error_response(err: &anyhow::Error) -> Option<axum::response::Response> {
    use aarnn_rust::sonata::{ErrorKind, SonataError};
    let e = err.downcast_ref::<SonataError>()?;
    let status = match e.kind {
        ErrorKind::NotFound | ErrorKind::NodeSetNotFound | ErrorKind::PopulationNotFound => {
            StatusCode::NOT_FOUND
        }
        ErrorKind::OutsideRoot => StatusCode::FORBIDDEN,
        ErrorKind::Disabled => StatusCode::SERVICE_UNAVAILABLE,
        ErrorKind::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorKind::Internal | ErrorKind::Io => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    // Server paths stay on the server.
    let mut public = e.clone();
    public.path = None;
    Some(
        (
            status,
            Json(json!({ "error": public.to_string(), "sonata": public })),
        )
            .into_response(),
    )
}

#[derive(Deserialize)]
struct OidcCallbackQuery {
    code: String,
    state: String,
}

async fn oidc_login(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let oidc = match state.auth.oidc.as_ref() {
        Some(oidc) => oidc.clone(),
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "oidc disabled" })),
            )
                .into_response();
        }
    };
    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
    let (auth_url, csrf_state, nonce) = oidc
        .client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("openid".to_string()))
        .add_scope(Scope::new("profile".to_string()))
        .add_scope(Scope::new("email".to_string()))
        .set_pkce_challenge(pkce_challenge)
        .url();
    let state_key = csrf_state.secret().to_string();
    if let Err(err) = oidc
        .pending
        .put(
            &state_key,
            &OidcPendingRecord {
                nonce: nonce.secret().to_string(),
                pkce_verifier: pkce_verifier.secret().to_string(),
            },
        )
        .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to persist oidc state: {}", err) })),
        )
            .into_response();
    }
    Redirect::to(auth_url.as_str()).into_response()
}

async fn oidc_callback(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Query(query): Query<OidcCallbackQuery>,
) -> impl IntoResponse {
    let oidc = match state.auth.oidc.as_ref() {
        Some(oidc) => oidc.clone(),
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "oidc disabled" })),
            )
                .into_response();
        }
    };
    let pending = oidc.pending.take(&query.state).await;
    let pending = match pending {
        Ok(pending) => pending,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to load oidc state: {}", err) })),
            )
                .into_response();
        }
    };
    let pending = match pending {
        Some(p) => p,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid state" })),
            )
                .into_response();
        }
    };
    let pending_nonce = Nonce::new(pending.nonce);
    let pending_pkce_verifier = PkceCodeVerifier::new(pending.pkce_verifier);

    let token_req = match oidc
        .client
        .exchange_code(AuthorizationCode::new(query.code))
    {
        Ok(req) => req,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("token endpoint unavailable: {}", e) })),
            )
                .into_response();
        }
    };
    let token_resp = match token_req
        .set_pkce_verifier(pending_pkce_verifier)
        .request_async(&oidc.http_client)
        .await
    {
        Ok(resp) => resp,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("token exchange failed: {}", e) })),
            )
                .into_response();
        }
    };

    let id_token = match token_resp.id_token() {
        Some(token) => token,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "missing id_token" })),
            )
                .into_response();
        }
    };
    let raw_id_token = id_token.to_string();
    let claims = match oidc.sign_in_claims(&raw_id_token, &pending_nonce) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid id_token: {}", e) })),
            )
                .into_response();
        }
    };
    let subject = claims.subject().as_str().to_string();
    let email = claims.email().map(|e| e.as_str().to_string());
    let raw_access_token = token_resp.access_token().secret().to_string();

    if let Some(central) = state.auth.central.as_ref() {
        let response = match central
            .oidc_exchange(&raw_id_token, Some(raw_access_token.as_str()))
            .await
        {
            Ok(response) => response,
            Err(err) => {
                return (
                    StatusCode::from_u16(err.status.unwrap_or(502))
                        .unwrap_or(StatusCode::BAD_GATEWAY),
                    Json(json!({
                        "error": err
                            .payload
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("central_auth_failed"),
                        "details": err
                            .payload
                            .get("details")
                            .and_then(Value::as_str)
                            .unwrap_or(err.message.as_str()),
                    })),
                )
                    .into_response();
            }
        };
        let fallback_username = email
            .as_deref()
            .and_then(|value| value.split('@').next())
            .unwrap_or("oidc");
        let access_token = match response
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => Some(value.to_string()),
            None => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "central_auth_invalid", "details": "central auth did not return an access token" })),
                )
                    .into_response();
            }
        };
        let Some(auth_user) =
            AuthUser::from_central_login(&response, fallback_username, access_token)
        else {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": "central_auth_invalid", "details": "central auth did not return a username" })),
            )
                .into_response();
        };
        let (jar, session_id) = match store_browser_session(&state, jar, &auth_user).await {
            Ok(result) => result,
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("failed to persist session: {}", err) })),
                )
                    .into_response();
            }
        };
        chain_sync_identity_best_effort(
            &state,
            &auth_user,
            "oidc",
            Some(subject.clone()),
            "oidc_callback",
        )
        .await;
        chain_record_login_best_effort(
            &state,
            &auth_user.username,
            "oidc",
            Some(session_id),
            "oidc_callback",
        )
        .await;
        return (jar, Redirect::to("/")).into_response();
    }

    let username = match modify_users(&state, |users| {
        let username = if let Some(rec) = users.find_by_oidc_mut(&oidc.issuer, &subject) {
            if rec.email.is_none() {
                rec.email = email.clone();
            }
            rec.username.clone()
        } else {
            let base = email
                .as_deref()
                .and_then(|e| e.split('@').next())
                .unwrap_or("oidc");
            let username = users.ensure_unique_username(base);
            users.users.push(UserRecord {
                username: username.clone(),
                password_hash: None,
                oidc_subject: Some(subject.clone()),
                oidc_issuer: Some(oidc.issuer.clone()),
                email: email.clone(),
                created_at: now_ts(),
                config: None,
            });
            username
        };
        Ok(username)
    })
    .await
    {
        Ok(username) => username,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to persist user: {}", err) })),
            )
                .into_response();
        }
    };

    let auth_user = AuthUser::local_with_email(username.clone(), email.clone());
    let (jar, session_id) = match store_browser_session(&state, jar, &auth_user).await {
        Ok(result) => result,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to persist session: {}", err) })),
            )
                .into_response();
        }
    };
    chain_sync_identity_best_effort(
        &state,
        &auth_user,
        "oidc",
        Some(subject.clone()),
        "oidc_callback",
    )
    .await;
    chain_record_login_best_effort(
        &state,
        &auth_user.username,
        "oidc",
        Some(session_id),
        "oidc_callback",
    )
    .await;
    (jar, Redirect::to("/")).into_response()
}

async fn oidc_exchange(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Form(payload): Form<OidcExchangePayload>,
) -> impl IntoResponse {
    if state.auth.mode != AuthMode::Oidc {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "oidc disabled" })),
        )
            .into_response();
    }
    let oidc = match state.auth.oidc.as_ref() {
        Some(oidc) => oidc.clone(),
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "oidc disabled" })),
            )
                .into_response();
        }
    };
    let next_path = safe_next_path(payload.next);

    let mut subject: Option<String> = None;
    let mut email: Option<String> = None;
    let mut preferred_username: Option<String> = None;

    if let Some(token) = payload
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let access_token = AccessToken::new(token.to_string());
        let userinfo = match oidc.client.user_info(access_token, None) {
            Ok(req) => req.request_async(&oidc.http_client).await.ok(),
            Err(_) => None,
        };
        let userinfo: Option<CoreUserInfoClaims> = userinfo;
        if let Some(info) = userinfo {
            subject = Some(info.subject().as_str().to_string());
            email = info.email().map(|e| e.as_str().to_string());
            preferred_username = info.preferred_username().map(|u| u.as_str().to_string());
        }
    }

    if subject.is_none() {
        if let Some(raw) = payload
            .id_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            let claims = match oidc.sign_in_claims(raw, |_: Option<&Nonce>| Ok(())) {
                Ok(claims) => claims,
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "invalid id_token" })),
                    )
                        .into_response();
                }
            };
            subject = Some(claims.subject().as_str().to_string());
            email = claims.email().map(|e| e.as_str().to_string());
            preferred_username = claims.preferred_username().map(|u| u.as_str().to_string());
        }
    }

    let subject = match subject {
        Some(subject) => subject,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "missing token claims" })),
            )
                .into_response();
        }
    };

    if let Some(central) = state.auth.central.as_ref() {
        let raw_id_token = match payload
            .id_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => value,
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "id_token required" })),
                )
                    .into_response();
            }
        };
        let response = match central
            .oidc_exchange(
                raw_id_token,
                payload
                    .access_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty()),
            )
            .await
        {
            Ok(response) => response,
            Err(err) => {
                return (
                    StatusCode::from_u16(err.status.unwrap_or(502))
                        .unwrap_or(StatusCode::BAD_GATEWAY),
                    Json(json!({
                        "error": err
                            .payload
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("central_auth_failed"),
                        "details": err
                            .payload
                            .get("details")
                            .and_then(Value::as_str)
                            .unwrap_or(err.message.as_str()),
                    })),
                )
                    .into_response();
            }
        };
        let fallback_username = preferred_username
            .clone()
            .or_else(|| {
                email
                    .as_ref()
                    .and_then(|value| value.split('@').next().map(|part| part.to_string()))
            })
            .unwrap_or_else(|| "oidc".to_string());
        let access_token = match response
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => Some(value.to_string()),
            None => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": "central_auth_invalid", "details": "central auth did not return an access token" })),
                )
                    .into_response();
            }
        };
        let Some(auth_user) =
            AuthUser::from_central_login(&response, &fallback_username, access_token)
        else {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": "central_auth_invalid", "details": "central auth did not return a username" })),
            )
                .into_response();
        };
        let (jar, session_id) = match store_browser_session(&state, jar, &auth_user).await {
            Ok(result) => result,
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("failed to persist session: {}", err) })),
                )
                    .into_response();
            }
        };
        chain_sync_identity_best_effort(
            &state,
            &auth_user,
            "oidc",
            Some(subject.clone()),
            "oidc_exchange",
        )
        .await;
        chain_record_login_best_effort(
            &state,
            &auth_user.username,
            "oidc",
            Some(session_id),
            "oidc_exchange",
        )
        .await;
        return (jar, Redirect::to(&next_path)).into_response();
    }

    let username = match modify_users(&state, |users| {
        let username = if let Some(rec) = users.find_by_oidc_mut(&oidc.issuer, &subject) {
            if rec.email.is_none() {
                rec.email = email.clone();
            }
            rec.username.clone()
        } else {
            let base = preferred_username
                .clone()
                .or_else(|| {
                    email
                        .as_ref()
                        .and_then(|e| e.split('@').next().map(|s| s.to_string()))
                })
                .unwrap_or_else(|| "oidc".to_string());
            let username = users.ensure_unique_username(&base);
            users.users.push(UserRecord {
                username: username.clone(),
                password_hash: None,
                oidc_subject: Some(subject.clone()),
                oidc_issuer: Some(oidc.issuer.clone()),
                email: email.clone(),
                created_at: now_ts(),
                config: None,
            });
            username
        };
        Ok(username)
    })
    .await
    {
        Ok(username) => username,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to persist user: {}", err) })),
            )
                .into_response();
        }
    };

    let auth_user = AuthUser::local_with_email(username.clone(), email.clone());
    let (jar, session_id) = match store_browser_session(&state, jar, &auth_user).await {
        Ok(result) => result,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to persist session: {}", err) })),
            )
                .into_response();
        }
    };
    chain_sync_identity_best_effort(
        &state,
        &auth_user,
        "oidc",
        Some(subject.clone()),
        "oidc_exchange",
    )
    .await;
    chain_record_login_best_effort(
        &state,
        &auth_user.username,
        "oidc",
        Some(session_id),
        "oidc_exchange",
    )
    .await;
    (jar, Redirect::to(&next_path)).into_response()
}

async fn session_auth_user(state: &AppState, jar: &CookieJar) -> Option<AuthUser> {
    let session_id = jar.get("nm_session")?.value().to_string();
    let session = match state.session_store.get(&session_id).await {
        Ok(session) => session,
        Err(_) => return None,
    }?;
    if session.expires_at > now_ts() {
        return Some(AuthUser::from_session_record(session));
    }
    let _ = state.session_store.delete(&session_id).await;
    None
}

async fn bearer_auth_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<AuthUser>, CentralApiError> {
    let Some(central) = state.auth.central.as_ref() else {
        return Ok(None);
    };
    let Some(access_token) = extract_bearer_token(headers) else {
        return Ok(None);
    };
    let session = match central.session(&access_token).await {
        Ok(session) => session,
        Err(error) if error.status == Some(StatusCode::UNAUTHORIZED.as_u16()) => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !session.authenticated {
        return Ok(None);
    }
    Ok(AuthUser::from_central_session(&session, Some(access_token)))
}

fn central_auth_unavailable_response() -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "authentication_service_unavailable"})),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    response
}

fn fpv_error_response(error: FpvRenderError) -> Response {
    let message = error.to_string();
    let status = match &error {
        FpvRenderError::Invalid(message) if message.contains("not found") => StatusCode::NOT_FOUND,
        FpvRenderError::Invalid(_) => StatusCode::BAD_REQUEST,
        FpvRenderError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
        FpvRenderError::Render(_) | FpvRenderError::Encode(_) => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, Json(json!({"error": message}))).into_response()
}

async fn fpv_list_jobs(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Response {
    let root = state.fpv_job_root.clone();
    let owner = user.username;
    match tokio::task::spawn_blocking(move || fpv_jobs::list_jobs(&root, &owner)).await {
        Ok(Ok(jobs)) => Json(json!({"jobs": jobs})).into_response(),
        Ok(Err(error)) => fpv_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn fpv_submit_job(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(request): Json<FpvRenderRequest>,
) -> Response {
    let root = state.fpv_job_root.clone();
    let owner = user.username;
    match tokio::task::spawn_blocking(move || fpv_jobs::submit_job(&root, &owner, request)).await {
        Ok(Ok(job)) => (StatusCode::CREATED, Json(job)).into_response(),
        Ok(Err(error)) => fpv_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn fpv_get_job(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(job_id): Path<String>,
) -> Response {
    let root = state.fpv_job_root.clone();
    let owner = user.username;
    match tokio::task::spawn_blocking(move || fpv_jobs::get_job_status(&root, &job_id, &owner))
        .await
    {
        Ok(Ok(job)) => Json(job).into_response(),
        Ok(Err(error)) => fpv_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn fpv_cancel_job(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(job_id): Path<String>,
) -> Response {
    let root = state.fpv_job_root.clone();
    let owner = user.username;
    match tokio::task::spawn_blocking(move || fpv_jobs::cancel_job(&root, &job_id, &owner)).await {
        Ok(Ok(job)) => Json(job).into_response(),
        Ok(Err(error)) => fpv_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn fpv_retry_job(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(job_id): Path<String>,
) -> Response {
    let root = state.fpv_job_root.clone();
    let owner = user.username;
    match tokio::task::spawn_blocking(move || fpv_jobs::retry_job(&root, &job_id, &owner)).await {
        Ok(Ok(job)) => Json(job).into_response(),
        Ok(Err(error)) => fpv_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error.to_string()})),
        )
            .into_response(),
    }
}

async fn fpv_download_video(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(job_id): Path<String>,
) -> Response {
    let root = state.fpv_job_root.clone();
    let owner = user.username;
    let download_name = job_id.clone();
    let path =
        match tokio::task::spawn_blocking(move || fpv_jobs::video_path(&root, &job_id, &owner))
            .await
        {
            Ok(Ok(path)) => path,
            Ok(Err(error)) => return fpv_error_response(error),
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": error.to_string()})),
                )
                    .into_response();
            }
        };
    let file = match fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error.to_string()})),
            )
                .into_response();
        }
    };
    let content_length = match file.metadata().await {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error.to_string()})),
            )
                .into_response();
        }
    };
    let stream = async_stream::stream! {
        let mut file = file;
        let mut buffer = vec![0u8; fpv_jobs::FPV_RENDER_FRAME_CHUNK_BYTES];
        loop {
            match file.read(&mut buffer).await {
                Ok(0) => break,
                Ok(count) => yield Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&buffer[..count])),
                Err(error) => {
                    yield Err(error);
                    break;
                }
            }
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CONTENT_LENGTH, content_length)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{download_name}.mp4\""),
        )
        .body(Body::from_stream(stream))
        .unwrap_or_else(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error.to_string()})),
            )
                .into_response()
        })
}

async fn status(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<StatusQuery>,
) -> impl IntoResponse {
    if let Err(response) =
        authorize_tenant_cluster_route(&state, &user, ClusterRouteScope::ClusterWide).await
    {
        return response;
    }
    // AARNN_RUST-G02: only allow-listed orchestrators are dialled.
    let addr = match state.cluster_targets.resolve(query.addr.as_deref()) {
        Ok(addr) => addr,
        Err(error) => return error.into_response(),
    };

    let mut client = match connect_cluster_client(addr.clone()).await {
        Ok(client) => client,
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("connect failed: {}", e) })),
            )
                .into_response();
        }
    };

    let resp = match client
        .get_system_status(authenticated_grpc_request(StatusRequest {}))
        .await
    {
        Ok(resp) => resp.into_inner(),
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("status failed: {}", e) })),
            )
                .into_response();
        }
    };

    let nodes = resp
        .nodes
        .iter()
        .map(|n| {
            let res = n.resources.as_ref();
            json!({
                "node_id": n.node_id,
                "address": n.address,
                "active_networks": n.active_networks,
                "cpu_usage": res.map(|r| r.cpu_usage).unwrap_or(0.0),
                "total_ram": res.map(|r| r.total_ram).unwrap_or(0),
                "available_ram": res.map(|r| r.available_ram).unwrap_or(0),
                "num_gpus": res.map(|r| r.num_gpus).unwrap_or(0),
                "num_tpus": res.map(|r| r.num_tpus).unwrap_or(0),
                "num_fpgas": res.map(|r| r.num_fpgas).unwrap_or(0),
                "capacity_score": res.map(|r| r.capacity_score).unwrap_or(0.0),
                "desired_dt": res.map(|r| r.desired_dt).unwrap_or(0.0),
                "num_neurons": res.map(|r| r.num_neurons).unwrap_or(0),
                "redundant_neurons": res.map(|r| r.redundant_neurons).unwrap_or(0),
                "current_aarnn_depth": res.map(|r| r.current_aarnn_depth).unwrap_or(0),
                "desired_aarnn_depth": res.map(|r| r.desired_aarnn_depth).unwrap_or(0),
                "avg_step_time_ms": res.map(|r| r.avg_step_time_ms).unwrap_or(0.0),
                "temperature_c": res.map(|r| r.temperature_c).unwrap_or(-1.0),
                "ga_running": res.map(|r| r.ga_running).unwrap_or(false),
                "ga_generation": res.map(|r| r.ga_generation).unwrap_or(0),
                "ga_best_fitness": res.map(|r| r.ga_best_fitness).unwrap_or(0.0),
                "ga_best_config_json": res.map(|r| r.ga_best_config_json.clone()).unwrap_or_default(),
                "ga_pacing": res.map(|r| r.ga_pacing).unwrap_or(false),
                "ga_pacing_reason": res.map(|r| r.ga_pacing_reason.clone()).unwrap_or_default(),
                "ga_evaluating": res.map(|r| r.ga_evaluating).unwrap_or(false),
                "ga_eval_progress": res.map(|r| r.ga_eval_progress).unwrap_or(0.0),
                "ga_total_evaluations": res.map(|r| r.ga_total_evaluations).unwrap_or(0),
                "ga_active_eval_seed": res.map(|r| r.ga_active_eval_seed).unwrap_or(0),
                "ga_ramp_active": res.map(|r| r.ga_ramp_active).unwrap_or(false),
                "ga_ramp_population": res.map(|r| r.ga_ramp_population).unwrap_or(0),
                "ga_ramp_worker_cap": res.map(|r| r.ga_ramp_worker_cap).unwrap_or(0),
                "ga_ramp_sim_time_ms": res.map(|r| r.ga_ramp_sim_time_ms).unwrap_or(0.0),
                "ga_ramp_eval_ms": res.map(|r| r.ga_ramp_eval_ms).unwrap_or(0),
                "ga_ramp_eval_neurons": res.map(|r| r.ga_ramp_eval_neurons).unwrap_or(0),
                "ga_ramp_eval_conns": res.map(|r| r.ga_ramp_eval_conns).unwrap_or(0),
                "comm_protocol": res.map(|r| r.comm_protocol.clone()).unwrap_or_else(|| "unknown".to_string()),
                "telemetry_source": res.map(|r| r.telemetry_source.clone()).unwrap_or_default(),
                "telemetry_ts_ms": res.map(|r| r.telemetry_ts_ms).unwrap_or(0),
                "telemetry_cpu_usage_pct": res.map(|r| r.telemetry_cpu_usage_pct).unwrap_or(0.0),
                "telemetry_mem_used_pct": res.map(|r| r.telemetry_mem_used_pct).unwrap_or(0.0),
                "telemetry_net_rx_bps": res.map(|r| r.telemetry_net_rx_bps).unwrap_or(0.0),
                "telemetry_net_tx_bps": res.map(|r| r.telemetry_net_tx_bps).unwrap_or(0.0),
                "telemetry_disk_used_pct": res.map(|r| r.telemetry_disk_used_pct).unwrap_or(0.0),
                "telemetry_disk_read_bps": res.map(|r| r.telemetry_disk_read_bps).unwrap_or(0.0),
                "telemetry_disk_write_bps": res.map(|r| r.telemetry_disk_write_bps).unwrap_or(0.0),
                "telemetry_gpu_util_pct": res.map(|r| r.telemetry_gpu_util_pct).unwrap_or(0.0),
                "telemetry_gpu_temp_c": res.map(|r| r.telemetry_gpu_temp_c).unwrap_or(0.0),
                "telemetry_gpu_power_w": res.map(|r| r.telemetry_gpu_power_w).unwrap_or(0.0),
                "telemetry_gpu_mem_used_pct": res.map(|r| r.telemetry_gpu_mem_used_pct).unwrap_or(0.0),
                "telemetry_recent_action_count": res.map(|r| r.telemetry_recent_action_count).unwrap_or(0),
                "peer_comm_protocols": res.map(|r| r.peer_comm_protocols.clone()).unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();

    let networks = resp
        .networks
        .iter()
        .map(|n| {
            let distribution = n
                .distribution
                .iter()
                .map(|(k, v)| {
                    json!({
                        "node_id": k,
                        "layers": v.layers,
                        "layer_neuron_counts": v.layer_neuron_counts,
                        "backup_layers": v.backup_layers,
                    })
                })
                .collect::<Vec<_>>();
            let shard_movements = n
                .shard_movements
                .iter()
                .map(|movement| {
                    json!({
                        "shard_id": movement.shard_id,
                        "source_node": movement.source_node,
                        "destination_node": movement.destination_node,
                        "role": movement.role,
                        "phase": movement.phase,
                        "progress_milli": movement.progress_milli,
                        "reason": movement.reason,
                        "updated_at_ms": movement.updated_at_ms,
                    })
                })
                .collect::<Vec<_>>();
            let hierarchical_shards = n
                .hierarchical_shards
                .iter()
                .map(|shard| {
                    json!({
                        "shard_id": shard.shard_id,
                        "network_id": shard.network_id,
                        "group_id": shard.group_id,
                        "area_id": shard.area_id,
                        "area_label": shard.area_label,
                        "active_node": shard.active_node,
                        "role": shard.role,
                        "total_work_units": shard.total_work_units,
                        "total_state_bytes": shard.total_state_bytes,
                        "latency_to_group_anchor_us": shard.latency_to_group_anchor_us,
                        "source": shard.source,
                        "layers": shard.layers.iter().map(|layer| json!({
                            "layer": layer.layer,
                            "neuron_count": layer.neuron_count,
                            "sub_shard_ids": layer.sub_shard_ids,
                        })).collect::<Vec<_>>(),
                        "sub_shards": shard.sub_shards.iter().map(|sub_shard| json!({
                            "sub_shard_id": sub_shard.sub_shard_id,
                            "parent_shard_id": sub_shard.parent_shard_id,
                            "layer": sub_shard.layer,
                            "active_node": sub_shard.active_node,
                            "neuron_count": sub_shard.neuron_count,
                            "work_units": sub_shard.work_units,
                            "state_bytes": sub_shard.state_bytes,
                            "latency_to_group_anchor_us": sub_shard.latency_to_group_anchor_us,
                            "role": sub_shard.role,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>();
            json!({
                "network_id": n.network_id,
                "current_dt": n.current_dt,
                "total_neurons": n.total_neurons,
                "num_layers": n.num_layers,
                "desired_aarnn_depth": n.desired_aarnn_depth,
                "playing": n.playing,
                "neuron_model": n.neuron_model,
                "learning_rule": n.learning_rule,
                "deployment_modes": n.deployment_modes,
                "deployment_scope": n.deployment_scope,
                "live_transition_allowed": n.live_transition_allowed,
                "autonomous_transition_enabled": n.autonomous_transition_enabled,
                "last_transition_reason": n.last_transition_reason,
                "last_transition_ts_ms": n.last_transition_ts_ms,
                "last_transition_source": n.last_transition_source,
                "shard_movements": shard_movements,
                "hierarchical_shards": hierarchical_shards,
                "distribution": distribution,
            })
        })
        .collect::<Vec<_>>();

    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    (
        StatusCode::OK,
        Json(json!({
            "orchestrator": addr,
            "nodes": nodes,
            "networks": networks,
            "timestamp_ms": timestamp_ms,
        })),
    )
        .into_response()
}

async fn snapshot(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<SnapshotQuery>,
) -> impl IntoResponse {
    let requested_region = if query.projection.as_deref() == Some("display") {
        match resolve_display_region(
            query.region_min_x,
            query.region_min_y,
            query.region_min_z,
            query.region_max_x,
            query.region_max_y,
            query.region_max_z,
        ) {
            Ok(region) => region,
            Err(error) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
            }
        }
    } else {
        None
    };
    let Some(network_id) = query.network_id.clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing network_id" })),
        )
            .into_response();
    };
    if let Err(response) =
        authorize_tenant_cluster_route(&state, &user, ClusterRouteScope::ReadNetwork(&network_id))
            .await
    {
        return response;
    }
    // AARNN_RUST-G02: only allow-listed orchestrators are dialled.
    let addr = match state.cluster_targets.resolve(query.addr.as_deref()) {
        Ok(addr) => addr,
        Err(error) => return error.into_response(),
    };

    let target_addrs =
        match resolve_network_addrs(addr.clone(), &network_id, query.node_id.clone()).await {
            Ok(addrs) => addrs,
            Err(resp) => return resp.into_response(),
        };

    let mut last_error = String::from("no candidate target attempted");
    for target_addr in target_addrs {
        let mut client = match connect_cluster_stream_client(target_addr.clone()).await {
            Ok(client) => client,
            Err(e) => {
                last_error = format!("connect failed via {}: {}", target_addr, e);
                continue;
            }
        };

        if query.projection.as_deref() == Some("display") {
            let mut request = authenticated_grpc_request(DisplayProjectionRequest {
                network_id: network_id.clone(),
                max_nodes: query.max_nodes.unwrap_or(512).clamp(1, 4096) as u32,
                max_edges: query.max_edges.unwrap_or(4096).clamp(1, 32_768) as u32,
                display_mode: query.display_mode.clone().unwrap_or_default(),
                region: requested_region.map(|region| {
                    aarnn_rust::distributed::proto::DisplayRegion {
                        min_x_mm: region.min.x,
                        min_y_mm: region.min.y,
                        min_z_mm: region.min.z,
                        max_x_mm: region.max.x,
                        max_y_mm: region.max.y,
                        max_z_mm: region.max.z,
                    }
                }),
            });
            request.set_timeout(Duration::from_secs(60));
            match client.get_display_projection(request).await {
                Ok(response) => {
                    let response = response.into_inner();
                    let network_summary: Value =
                        match serde_json::from_str(&response.network_summary_json) {
                            Ok(summary) => summary,
                            Err(error) => {
                                last_error = format!(
                                    "network summary decode failed via {}: {}",
                                    target_addr, error
                                );
                                continue;
                            }
                        };
                    let display_snapshots: Value =
                        match serde_json::from_str(&response.display_snapshots_json) {
                            Ok(snapshots) => snapshots,
                            Err(error) => {
                                last_error = format!(
                                    "display projection decode failed via {}: {}",
                                    target_addr, error
                                );
                                continue;
                            }
                        };
                    let snapshot_json = json!({
                        "net": network_summary,
                        "t": response.step,
                        "t_ms": f64::from_bits(response.sim_time_ms_bits),
                    })
                    .to_string();
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "network_id": response.network_id,
                            "snapshot_json": snapshot_json,
                            "snapshot_projection": "dashboard-v1",
                            "source": target_addr,
                            "display_snapshots": display_snapshots,
                        })),
                    )
                        .into_response();
                }
                Err(error) => {
                    last_error =
                        format!("display projection failed via {}: {}", target_addr, error);
                    continue;
                }
            }
        }

        let response = fetch_streamed_network_snapshot(
            &mut client,
            authenticated_grpc_request(NetworkSnapshotRequest {
                network_id: network_id.clone(),
                cut_epoch: 0,
                compact_json: false,
                ..Default::default()
            }),
        )
        .await;
        match response {
            Ok(resp) => {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "network_id": resp.network_id,
                        "snapshot_json": resp.snapshot_json,
                        "source": target_addr,
                    })),
                )
                    .into_response();
            }
            Err(e) => {
                last_error = format!("snapshot failed via {}: {}", target_addr, e);
            }
        }
    }

    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": last_error })),
    )
        .into_response()
}

fn display_projection_for_snapshot_json(
    snapshot_json: &str,
    max_nodes: usize,
    max_edges: usize,
    requested_mode: Option<&str>,
    region: Option<AxisAlignedBox>,
) -> Result<(String, BTreeMap<String, DisplaySnapshot>), String> {
    let metadata = decode_snapshot_metadata_with_profile_backfill(snapshot_json)
        .map_err(|error| format!("invalid network snapshot: {error}"))?;
    let mut engine = RunnerEngine::new(EngineSpec::default())
        .map_err(|error| format!("could not initialize display projection: {error}"))?;
    engine
        .import_snapshot_json(snapshot_json)
        .map_err(|error| format!("could not import snapshot for display: {error}"))?;
    let sequence = engine.status().step.saturating_add(1);
    let view_modes: Vec<(&str, DisplayMode)> = match requested_mode.unwrap_or_default() {
        "" => vec![
            ("synthetic_columns", DisplayMode::SyntheticColumns),
            ("anatomical", DisplayMode::Anatomical),
        ],
        "synthetic_columns" => vec![("synthetic_columns", DisplayMode::SyntheticColumns)],
        "anatomical" => vec![("anatomical", DisplayMode::Anatomical)],
        _ => return Err("unsupported display mode".to_owned()),
    };
    let mut display_snapshots = BTreeMap::new();
    for (key, mode) in view_modes {
        let display_snapshot = engine
            .display_snapshot_in_region(mode, sequence, max_nodes, max_edges, region)
            .map_err(|error| format!("{key} display projection failed: {error}"))?;
        display_snapshots.insert(key.to_owned(), display_snapshot);
    }
    if display_snapshots
        .values()
        .all(|display_snapshot| display_snapshot.nodes.is_empty())
    {
        return Err("snapshot produced no visible neurons".to_owned());
    }
    let projection = serde_json::to_string(&json!({
        "net": metadata.net,
        "t": metadata.t,
        "t_ms": metadata.t_ms,
    }))
    .map_err(|error| format!("dashboard projection encoding failed: {error}"))?;
    Ok((projection, display_snapshots))
}

async fn cluster_snapshot(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<SnapshotQuery>,
) -> impl IntoResponse {
    let Some(network_id) = query.network_id else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing network_id" })),
        )
            .into_response();
    };
    if let Err(response) =
        authorize_tenant_cluster_route(&state, &user, ClusterRouteScope::ReadNetwork(&network_id))
            .await
    {
        return response;
    }
    // AARNN_RUST-G02: only allow-listed orchestrators are dialled.
    let addr = match state.cluster_targets.resolve(query.addr.as_deref()) {
        Ok(addr) => addr,
        Err(error) => return error.into_response(),
    };

    let mut client = match connect_cluster_client(addr.clone()).await {
        Ok(client) => client,
        Err(error) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("connect failed: {error}") })),
            )
                .into_response();
        }
    };
    match client
        .get_cluster_network_snapshot(authenticated_grpc_request(ClusterNetworkSnapshotRequest {
            network_id,
        }))
        .await
    {
        Ok(response) => (StatusCode::OK, {
            let snapshot = response.into_inner();
            Json(json!({
                "source": addr,
                "cluster_snapshot": {
                    "network_id": snapshot.network_id,
                    "schema_version": snapshot.schema_version,
                    "cut_tick": snapshot.cut_tick,
                    "cut_microstep": snapshot.cut_microstep,
                    "cluster_digest": snapshot.cluster_digest,
                    "shards": snapshot.shards.into_iter().map(|shard| json!({
                        "node_id": shard.node_id,
                        "layers": shard.layers,
                        "snapshot_json": shard.snapshot_json,
                        "step": shard.step,
                        "sim_time_ms_bits": shard.sim_time_ms_bits,
                        "state_digest": shard.state_digest,
                        "channel_state_json": shard.channel_state_json,
                        "channel_state_digest": shard.channel_state_digest,
                    })).collect::<Vec<_>>(),
                },
            }))
        })
            .into_response(),
        Err(error) => (
            grpc_status_to_http(&error),
            Json(json!({ "error": error.message() })),
        )
            .into_response(),
    }
}

fn management_operation_kind(value: &Value) -> Option<OperationKind> {
    if let Some(number) = value.as_u64() {
        return match number {
            1 => Some(OperationKind::Start),
            2 => Some(OperationKind::Stop),
            3 => Some(OperationKind::Reset),
            4 => Some(OperationKind::Export),
            _ => None,
        };
    }
    match value.as_str()?.trim().to_ascii_uppercase().as_str() {
        "START" => Some(OperationKind::Start),
        "STOP" => Some(OperationKind::Stop),
        "RESET" => Some(OperationKind::Reset),
        "EXPORT" => Some(OperationKind::Export),
        _ => None,
    }
}

fn management_operation_state(state: &OperationState) -> (&'static str, String) {
    match state {
        OperationState::Pending => ("pending", String::new()),
        OperationState::Running => ("running", String::new()),
        OperationState::Succeeded => ("succeeded", String::new()),
        OperationState::Cancelled => ("cancelled", String::new()),
        OperationState::Failed { code } => ("failed", code.clone()),
    }
}

fn management_operation_json(
    operation: &Operation,
    resource_version: u64,
    leader_term: u64,
) -> Value {
    let (state, error_code) = management_operation_state(&operation.state);
    json!({
        "schema_version": 1,
        "operation_id": operation.id.raw(),
        "brain_id": operation.brain_id,
        "state": state,
        "resource_version": resource_version,
        "leader_term": leader_term,
        "error_code": error_code,
    })
}

fn management_http_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

async fn execute_http_management_operation(
    state: Arc<AppState>,
    operation: Operation,
    user: String,
) {
    let Some(management) = state.management.as_ref().cloned() else {
        return;
    };
    let term = match management.lock() {
        Ok(mut orchestrator) => {
            if orchestrator.refresh().is_err() {
                return;
            }
            orchestrator.state().leader_term()
        }
        Err(_) => return,
    };
    let claimed = match management.lock() {
        Ok(mut orchestrator) => orchestrator
            .claim_pending(operation.id, term)
            .unwrap_or(false),
        Err(_) => false,
    };
    if !claimed {
        return;
    }

    let result = match operation.kind {
        OperationKind::Start => state
            .runtime
            .control_workspace(&user, &operation.brain_id, WorkspaceControlAction::Start)
            .await
            .map(|_| ()),
        OperationKind::Stop => state
            .runtime
            .control_workspace(&user, &operation.brain_id, WorkspaceControlAction::Stop)
            .await
            .map(|_| ()),
        OperationKind::Reset => state
            .runtime
            .control_workspace(&user, &operation.brain_id, WorkspaceControlAction::Reset)
            .await
            .map(|_| ()),
        OperationKind::Export => state
            .runtime
            .workspace_saved_snapshot(&user, &operation.brain_id, None)
            .await
            .and_then(|snapshot| {
                snapshot
                    .map(|_| ())
                    .ok_or_else(|| anyhow::anyhow!("workspace has no published snapshot"))
            }),
        // A cluster network is retired through the orchestrator's management
        // API or its RETIRE control, never through a workspace.
        OperationKind::Retire => Err(anyhow::anyhow!(
            "retire is an orchestrator operation (--cluster-control-action retire)"
        )),
    };
    let final_state = match result {
        Ok(()) => OperationState::Succeeded,
        Err(error) => OperationState::Failed {
            code: error.to_string(),
        },
    };
    if let Ok(mut orchestrator) = management.lock() {
        let _ = orchestrator.transition(operation.id, term, final_state);
    }
}

async fn management_http_status(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<ManagementHttpStatusQuery>,
) -> Response {
    if query.brain_id.trim().is_empty() {
        return management_http_error(StatusCode::BAD_REQUEST, "brain_id is required");
    }
    let Some(management) = state.management.as_ref().cloned() else {
        return management_http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persisted management orchestrator is not configured",
        );
    };
    let Ok(mut orchestrator) = management.lock() else {
        return management_http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "management lock poisoned",
        );
    };
    if let Err(error) = orchestrator.refresh() {
        return management_http_error(StatusCode::CONFLICT, error.to_string());
    }
    if !orchestrator.state().allows_for_brain(
        &Principal {
            id: user.username.clone(),
        },
        &query.brain_id,
        &ManagementCapability::Read,
    ) {
        return management_http_error(StatusCode::FORBIDDEN, "principal cannot read this brain");
    }
    Json(json!({
        "schema_version": 1,
        "brain_id": query.brain_id,
        "resource_version": orchestrator.state().resource_version(),
        "leader_term": orchestrator.state().leader_term().raw(),
        "execution_state": "managed",
        "durability_state": "persisted",
    }))
    .into_response()
}

async fn management_http_submit(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<ManagementHttpOperationRequest>,
) -> Response {
    if payload.brain_id.trim().is_empty()
        || payload.context.request_id.trim().is_empty()
        || payload.context.idempotency_key.trim().is_empty()
    {
        return management_http_error(
            StatusCode::BAD_REQUEST,
            "brain_id, request_id and idempotency_key are required",
        );
    }
    if payload.principal_id != user.username {
        return management_http_error(
            StatusCode::FORBIDDEN,
            "request principal does not match the authenticated session",
        );
    }
    let Some(kind) = management_operation_kind(&payload.kind) else {
        return management_http_error(StatusCode::BAD_REQUEST, "operation kind is invalid");
    };
    let capability = match kind {
        OperationKind::Reset => ManagementCapability::Reset,
        OperationKind::Export => ManagementCapability::Export,
        OperationKind::Start | OperationKind::Stop => ManagementCapability::Operate,
        OperationKind::Retire => ManagementCapability::Retire,
    };
    let Some(management) = state.management.as_ref().cloned() else {
        return management_http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persisted management orchestrator is not configured",
        );
    };
    let operation = {
        let Ok(mut orchestrator) = management.lock() else {
            return management_http_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "management lock poisoned",
            );
        };
        let context = MutationContext {
            observed_leader_term: match aarnn_rust::deterministic::LeaseTerm::new(
                payload.context.observed_leader_term,
            ) {
                Ok(term) => term,
                Err(error) => {
                    return management_http_error(StatusCode::BAD_REQUEST, error.to_string());
                }
            },
            expected_version: payload.context.expected_resource_version,
            idempotency_key: payload.context.idempotency_key,
            request_id: payload.context.request_id,
        };
        match orchestrator.submit_for_brain(
            Principal {
                id: user.username.clone(),
            },
            capability,
            context,
            kind.clone(),
            payload.brain_id,
        ) {
            Ok(operation) => operation,
            Err(PersistedAuthorityError::Management(error)) => {
                let status = match &error {
                    ManagementError::Forbidden { .. } => StatusCode::FORBIDDEN,
                    ManagementError::StaleLeader { .. }
                    | ManagementError::VersionConflict { .. }
                    | ManagementError::IdempotencyConflict(_) => StatusCode::CONFLICT,
                    _ => StatusCode::BAD_REQUEST,
                };
                return management_http_error(status, error.to_string());
            }
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        }
    };
    let response = {
        let Ok(orchestrator) = management.lock() else {
            return management_http_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "management lock poisoned",
            );
        };
        management_operation_json(
            &operation,
            orchestrator.state().resource_version(),
            orchestrator.state().leader_term().raw(),
        )
    };
    tokio::spawn(execute_http_management_operation(
        state,
        operation,
        user.username,
    ));
    Json(response).into_response()
}

async fn management_http_operation(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(operation_id): Path<u64>,
    Query(query): Query<ManagementHttpOperationQuery>,
) -> Response {
    if query.brain_id.trim().is_empty() {
        return management_http_error(StatusCode::BAD_REQUEST, "brain_id is required");
    }
    let id = match aarnn_rust::deterministic::EventId::new(operation_id) {
        Ok(id) => id,
        Err(error) => return management_http_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let Some(management) = state.management.as_ref().cloned() else {
        return management_http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persisted management orchestrator is not configured",
        );
    };
    let Ok(mut orchestrator) = management.lock() else {
        return management_http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "management lock poisoned",
        );
    };
    if let Err(error) = orchestrator.refresh() {
        return management_http_error(StatusCode::CONFLICT, error.to_string());
    }
    let Ok(term) = aarnn_rust::deterministic::LeaseTerm::new(query.observed_leader_term) else {
        return management_http_error(StatusCode::BAD_REQUEST, "invalid leader term");
    };
    if term != orchestrator.state().leader_term() {
        return management_http_error(StatusCode::CONFLICT, "stale leader term");
    }
    let Some(operation) = orchestrator.operation(id).cloned() else {
        return management_http_error(StatusCode::NOT_FOUND, "operation not found");
    };
    if operation.brain_id != query.brain_id || operation.principal.id != user.username {
        return management_http_error(
            StatusCode::FORBIDDEN,
            "operation is outside the session scope",
        );
    }
    Json(management_operation_json(
        &operation,
        orchestrator.state().resource_version(),
        orchestrator.state().leader_term().raw(),
    ))
    .into_response()
}

const MAX_MIGRATION_HTTP_JSON_BYTES: usize = 1024 * 1024;

fn migration_journal_path(brain_id: BrainId) -> Option<PathBuf> {
    std::env::var("NM_MIGRATION_JOURNAL_DIR")
        .ok()
        .map(|root| PathBuf::from(root).join(format!("brain-{}.json", brain_id.raw())))
}

fn migration_authorize(
    state: &AppState,
    user: &AuthUser,
    brain_id: BrainId,
    observed_leader_term: u64,
    capability: ManagementCapability,
) -> Result<LeaseTerm, Response> {
    let Some(management) = state.management.as_ref() else {
        return Err(management_http_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persisted management orchestrator is not configured",
        ));
    };
    let Ok(mut orchestrator) = management.lock() else {
        return Err(management_http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "management lock poisoned",
        ));
    };
    if let Err(error) = orchestrator.refresh() {
        return Err(management_http_error(
            StatusCode::CONFLICT,
            error.to_string(),
        ));
    }
    let term = match LeaseTerm::new(observed_leader_term) {
        Ok(term) => term,
        Err(error) => {
            return Err(management_http_error(
                StatusCode::BAD_REQUEST,
                error.to_string(),
            ));
        }
    };
    if term != orchestrator.state().leader_term() {
        return Err(management_http_error(
            StatusCode::CONFLICT,
            "stale leader term",
        ));
    }
    if !orchestrator.state().allows_for_brain(
        &Principal {
            id: user.username.clone(),
        },
        &brain_id.to_string(),
        &capability,
    ) {
        return Err(management_http_error(
            StatusCode::FORBIDDEN,
            "principal is not authorised for this brain",
        ));
    }
    Ok(term)
}

fn migration_http_response(operation: &MigrationOperation, journal: &MigrationJournal) -> Response {
    Json(json!({
        "schema_version": MIGRATION_OPERATION_SCHEMA_VERSION,
        "operation": operation,
        "journal": journal,
        "error_code": ""
    }))
    .into_response()
}

async fn management_http_submit_migration(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<ManagementHttpMigrationCommand>,
) -> Response {
    if payload.principal_id != user.username {
        return management_http_error(
            StatusCode::FORBIDDEN,
            "request principal does not match the authenticated session",
        );
    }
    if payload.command_json.len() > MAX_MIGRATION_HTTP_JSON_BYTES {
        return management_http_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "migration command is too large",
        );
    }
    let migration: MigrationRequest = match serde_json::from_str(&payload.command_json) {
        Ok(migration) => migration,
        Err(error) => return management_http_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    if let Err(response) = migration_authorize(
        state.as_ref(),
        &user,
        migration.brain_id,
        migration.observed_leader_term.raw(),
        ManagementCapability::Operate,
    ) {
        return response;
    }
    if let Some(path) = migration_journal_path(migration.brain_id) {
        let mut journal = match PersistedMigrationJournal::open(
            path,
            migration.brain_id,
            migration.observed_leader_term,
        ) {
            Ok(journal) => journal,
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        };
        let operation = match journal.submit(migration) {
            Ok(operation) => operation,
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        };
        return migration_http_response(&operation, journal.journal());
    }
    let Ok(mut journals) = state.migration_journals.lock() else {
        return management_http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "migration journal lock poisoned",
        );
    };
    let journal = journals.entry(migration.brain_id).or_insert_with(|| {
        MigrationJournal::new(migration.brain_id, migration.observed_leader_term)
    });
    match journal.submit(migration) {
        Ok(operation) => migration_http_response(&operation, journal),
        Err(error) => management_http_error(StatusCode::CONFLICT, error.to_string()),
    }
}

async fn management_http_advance_migration(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<ManagementHttpMigrationAdvance>,
) -> Response {
    if payload.principal_id != user.username {
        return management_http_error(
            StatusCode::FORBIDDEN,
            "request principal does not match the authenticated session",
        );
    }
    if payload.transition_json.len() > MAX_MIGRATION_HTTP_JSON_BYTES {
        return management_http_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "migration transition is too large",
        );
    }
    let brain_id = match BrainId::new(payload.brain_id) {
        Ok(brain_id) => brain_id,
        Err(error) => return management_http_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let transition: MigrationTransition = match serde_json::from_str(&payload.transition_json) {
        Ok(transition) => transition,
        Err(error) => return management_http_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    if let Err(response) = migration_authorize(
        state.as_ref(),
        &user,
        brain_id,
        transition.observed_leader_term.raw(),
        ManagementCapability::Operate,
    ) {
        return response;
    }
    if let Some(path) = migration_journal_path(brain_id) {
        let mut journal = match PersistedMigrationJournal::open(
            path,
            brain_id,
            transition.observed_leader_term,
        ) {
            Ok(journal) => journal,
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        };
        let operation = match journal.transition(transition) {
            Ok(operation) => operation,
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        };
        return migration_http_response(&operation, journal.journal());
    }
    let Ok(mut journals) = state.migration_journals.lock() else {
        return management_http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "migration journal lock poisoned",
        );
    };
    let Some(journal) = journals.get_mut(&brain_id) else {
        return management_http_error(StatusCode::NOT_FOUND, "migration brain not found");
    };
    match journal.transition(transition) {
        Ok(operation) => migration_http_response(&operation, journal),
        Err(error) => management_http_error(StatusCode::CONFLICT, error.to_string()),
    }
}

async fn management_http_cancel_migration(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<ManagementHttpMigrationCancel>,
) -> Response {
    if payload.principal_id != user.username {
        return management_http_error(
            StatusCode::FORBIDDEN,
            "request principal does not match the authenticated session",
        );
    }
    if payload.reason.trim().is_empty() || payload.reason.len() > 1024 {
        return management_http_error(
            StatusCode::BAD_REQUEST,
            "cancellation reason must be present and bounded",
        );
    }
    let brain_id = match BrainId::new(payload.brain_id) {
        Ok(brain_id) => brain_id,
        Err(error) => return management_http_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let term = match migration_authorize(
        state.as_ref(),
        &user,
        brain_id,
        payload.observed_leader_term,
        ManagementCapability::Operate,
    ) {
        Ok(term) => term,
        Err(response) => return response,
    };
    if let Some(path) = migration_journal_path(brain_id) {
        let mut journal = match PersistedMigrationJournal::open(path, brain_id, term) {
            Ok(journal) => journal,
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        };
        let operation = match journal.cancel(
            payload.operation_id,
            term,
            payload.expected_resource_version,
            payload.reason,
        ) {
            Ok(operation) => operation,
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        };
        return migration_http_response(&operation, journal.journal());
    }
    let Ok(mut journals) = state.migration_journals.lock() else {
        return management_http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "migration journal lock poisoned",
        );
    };
    let Some(journal) = journals.get_mut(&brain_id) else {
        return management_http_error(StatusCode::NOT_FOUND, "migration brain not found");
    };
    match journal.cancel(
        payload.operation_id,
        term,
        payload.expected_resource_version,
        payload.reason,
    ) {
        Ok(operation) => migration_http_response(&operation, journal),
        Err(error) => management_http_error(StatusCode::CONFLICT, error.to_string()),
    }
}

async fn management_http_get_migration(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(operation_id): Path<u64>,
    Query(query): Query<ManagementHttpMigrationQuery>,
) -> Response {
    let brain_id = match BrainId::new(query.brain_id) {
        Ok(brain_id) => brain_id,
        Err(error) => return management_http_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let term = match migration_authorize(
        state.as_ref(),
        &user,
        brain_id,
        query.observed_leader_term,
        ManagementCapability::Read,
    ) {
        Ok(term) => term,
        Err(response) => return response,
    };
    if let Some(path) = migration_journal_path(brain_id) {
        let journal = match PersistedMigrationJournal::open(path, brain_id, term) {
            Ok(journal) => journal,
            Err(error) => return management_http_error(StatusCode::CONFLICT, error.to_string()),
        };
        let Some(operation) = journal.journal().operation(operation_id) else {
            return management_http_error(StatusCode::NOT_FOUND, "migration operation not found");
        };
        return migration_http_response(operation, journal.journal());
    }
    let Ok(journals) = state.migration_journals.lock() else {
        return management_http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "migration journal lock poisoned",
        );
    };
    let Some(journal) = journals.get(&brain_id) else {
        return management_http_error(StatusCode::NOT_FOUND, "migration brain not found");
    };
    let Some(operation) = journal.operation(operation_id) else {
        return management_http_error(StatusCode::NOT_FOUND, "migration operation not found");
    };
    migration_http_response(operation, journal)
}

async fn activity(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<ActivityQuery>,
) -> impl IntoResponse {
    let Some(network_id) = query.network_id.clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing network_id" })),
        )
            .into_response();
    };
    if let Err(response) =
        authorize_tenant_cluster_route(&state, &user, ClusterRouteScope::ReadNetwork(&network_id))
            .await
    {
        return response;
    }
    // AARNN_RUST-G02: only allow-listed orchestrators are dialled.
    let addr = match state.cluster_targets.resolve(query.addr.as_deref()) {
        Ok(addr) => addr,
        Err(error) => return error.into_response(),
    };

    // The mirror state (which may read peer gateways) is gathered alongside
    // the worker reads rather than after them.
    let mirror_status = llm_mirror_status(&state, &network_id);
    let worker_scan = async {
        // Candidate workers come from the orchestrator's full system status,
        // which takes it seconds to build; reuse them briefly. Every read
        // below still checks which worker owns which stage.
        let targets_key = (addr.clone(), network_id.clone(), query.node_id.clone());
        let target_addrs = state
            .activity_targets
            .get_or_try_fetch(&targets_key, || async {
                resolve_network_addrs(addr.clone(), &network_id, query.node_id.clone())
                    .await
                    .map(Arc::new)
            })
            .await?;
        let require_output_owner = query.node_id.is_none();
        let (candidates, last_error) = scan_activity_candidates(
            &target_addrs,
            require_output_owner,
            ACTIVITY_SCAN_CONCURRENCY,
            |target_addr| fetch_candidate_activity(target_addr, network_id.clone()),
        )
        .await;
        if network_activity_candidate_index(&candidates, require_output_owner).is_none() {
            // Placement may have moved to a worker the cached list lacks.
            state.activity_targets.invalidate(&targets_key);
        }
        Ok::<_, ApiError>((candidates, last_error))
    };
    let (scan, llm_mirror) = tokio::join!(worker_scan, mirror_status);
    let (mut activity_candidates, last_error) = match scan {
        Ok(scan) => scan,
        Err(resp) => return resp.into_response(),
    };
    let require_output_owner = query.node_id.is_none();
    let mut last_error =
        last_error.unwrap_or_else(|| String::from("no candidate target attempted"));

    if let Some(candidate_index) =
        network_activity_candidate_index(&activity_candidates, require_output_owner)
    {
        let sensory_owner = network_sensory_owner_index(&activity_candidates)
            .and_then(|index| activity_candidates.get(index));
        let sensory = sensory_owner
            .and_then(|(_, response)| response.sensory.as_ref())
            .map(|frame| frame.indices.clone())
            .unwrap_or_default();
        let sensory_history = sensory_owner
            .map(|(_, response)| {
                response
                    .sensory_history
                    .iter()
                    .enumerate()
                    .map(|(offset, frame)| {
                        json!({
                            "step": response.sim_step.saturating_sub(offset as u64),
                            "indices": frame.indices,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let sensory_source = sensory_owner.map(|(addr, _)| addr.clone());
        let sensory_target_layer = sensory_owner.map(|(_, response)| response.sensory_target_layer);
        let (target_addr, resp) = activity_candidates.swap_remove(candidate_index);
        let sim_step = resp.sim_step;
        let hidden: Vec<Vec<u32>> = resp.hidden.into_iter().map(|h| h.indices).collect();
        let output = resp.output.map(|o| o.indices).unwrap_or_default();
        let output_history = resp
            .output_history
            .into_iter()
            .enumerate()
            .map(|(offset, frame)| {
                json!({
                    "step": sim_step.saturating_sub(offset as u64),
                    "indices": frame.indices,
                })
            })
            .collect::<Vec<_>>();
        return (StatusCode::OK, Json(json!({
            "network_id": resp.network_id,
            "sim_step": sim_step,
            "sim_time_ms": resp.sim_time_ms,
            "sensory": { "indices": sensory },
            "sensory_history": sensory_history,
            "sensory_target_layer": sensory_target_layer,
            "sensory_source": sensory_source,
            "hidden": hidden.into_iter().map(|indices| json!({ "indices": indices })).collect::<Vec<_>>(),
            "output": { "indices": output },
            "output_history": output_history,
            "output_source_layer": resp.output_source_layer,
            "output_stage_assigned": resp.output_stage_assigned,
            "llm_mirror": llm_mirror,
            "neuromod": resp.neuromod.as_ref().map(|n| json!({
                "t_ms": n.t_ms,
                "depth": n.depth,
                "dopamine": n.dopamine,
                "serotonin": n.serotonin,
                "noradrenaline": n.noradrenaline,
                "acetylcholine": n.acetylcholine,
                "stimuli": n.stimuli,
                "synapse_drive": n.synapse_drive,
                "synapse_energy": n.synapse_energy,
                "synapse_stimuli": n.synapse_stimuli,
                "efficacy": n.efficacy,
                "release_factor": n.release_factor,
                "drives": {
                    "reward": n.drive_reward, "food": n.drive_food, "light": n.drive_light,
                    "heat": n.drive_heat, "noxious": n.drive_noxious, "energy": n.drive_energy,
                    "activity": n.drive_activity, "novelty": n.drive_novelty,
                },
            })),
            "source": target_addr,
        }))).into_response();
    }

    if require_output_owner && !activity_candidates.is_empty() {
        last_error = no_output_owner_error(&activity_candidates);
    }

    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": last_error })),
    )
        .into_response()
}

async fn update_network(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<UpdateNetworkPayload>,
) -> impl IntoResponse {
    if let Err(response) =
        authorize_tenant_cluster_route(&state, &user, ClusterRouteScope::MutateNetwork).await
    {
        return response;
    }
    // AARNN_RUST-G02: only allow-listed orchestrators are dialled.
    let addr = match state.cluster_targets.resolve(payload.addr.as_deref()) {
        Ok(addr) => addr,
        Err(error) => return error.into_response(),
    };

    let mut client = match connect_cluster_client(addr.clone()).await {
        Ok(client) => client,
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("connect failed: {}", e) })),
            )
                .into_response();
        }
    };

    let update = network_update_request::Update::Config(ConfigUpdate {
        config_json: payload.config_json.unwrap_or_default().as_bytes().to_vec(),
        neuron_model: payload.neuron_model.unwrap_or_default(),
        learning_rule: payload.learning_rule.unwrap_or_default(),
    });

    let resp = match client
        .update_network(authenticated_grpc_request(NetworkUpdateRequest {
            network_id: payload.network_id,
            update: Some(update),
        }))
        .await
    {
        Ok(resp) => resp.into_inner(),
        Err(e) => {
            return (
                grpc_status_to_http(&e),
                Json(json!({ "error": format!("update failed: {}", e) })),
            )
                .into_response();
        }
    };

    (StatusCode::OK, Json(json!({ "success": resp.success }))).into_response()
}

async fn control_network(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<ControlNetworkPayload>,
) -> impl IntoResponse {
    if let Err(response) =
        authorize_tenant_cluster_route(&state, &user, ClusterRouteScope::MutateNetwork).await
    {
        return response;
    }
    // AARNN_RUST-G02: only allow-listed orchestrators are dialled.
    let addr = match state.cluster_targets.resolve(payload.addr.as_deref()) {
        Ok(addr) => addr,
        Err(error) => return error.into_response(),
    };

    let action = match payload.action.to_lowercase().as_str() {
        "start" => control_update::Action::Start,
        "stop" => control_update::Action::Stop,
        "repeat" => control_update::Action::Repeat,
        "reset" => control_update::Action::Reset,
        "new" => control_update::Action::New,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid action" })),
            )
                .into_response();
        }
    };

    let mut client = match connect_cluster_client(addr.clone()).await {
        Ok(client) => client,
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("connect failed: {}", e) })),
            )
                .into_response();
        }
    };

    let update = network_update_request::Update::Control(ControlUpdate {
        action: action as i32,
        reason: String::new(),
    });

    let resp = match client
        .update_network(authenticated_grpc_request(NetworkUpdateRequest {
            network_id: payload.network_id,
            update: Some(update),
        }))
        .await
    {
        Ok(resp) => resp.into_inner(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("update failed: {}", e) })),
            )
                .into_response();
        }
    };

    (StatusCode::OK, Json(json!({ "success": resp.success }))).into_response()
}

async fn export_snapshot_payload(
    network_id: String,
    snapshot_json: String,
    format: String,
) -> axum::response::Response {
    if matches!(format.as_str(), "biox6" | "biox6-preview") {
        return export_biox6_snapshot_payload(network_id, snapshot_json, format == "biox6-preview");
    }

    let (script, arg_in, arg_out, ext) = match format.as_str() {
        "neuroml" => ("export_neuroml.py", "--in-network", "--out-neuroml", "nml"),
        "pynn" => ("export_pynn.py", "--in-network", "--out-pynn", "py"),
        "nir" => ("export_nir.py", "--in-network", "--out-nir", "nir"),
        "onnx" => ("export_onnx.py", "--in", "--out", "onnx"),
        "tflite" => ("export_tflite.py", "--in", "--out", "tflite"),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "unsupported format" })),
            )
                .into_response();
        }
    };

    let tmp_in = std::env::temp_dir().join(format!("network_{}.json", network_id));
    let tmp_out = std::env::temp_dir().join(format!("exported_{}.{}", network_id, ext));

    if let Err(e) = fs::write(&tmp_in, snapshot_json).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("write temp failed: {}", e) })),
        )
            .into_response();
    }

    let script_path = {
        let direct = std::path::PathBuf::from(format!("tools/{}", script));
        if direct.exists() {
            direct
        } else {
            std::path::PathBuf::from(format!("tools/{}c", script))
        }
    };

    let status = tokio::process::Command::new("python3")
        .arg(script_path)
        .arg(arg_in)
        .arg(&tmp_in)
        .arg(arg_out)
        .arg(&tmp_out)
        .status()
        .await;

    match status {
        Ok(s) if s.success() => match fs::read(&tmp_out).await {
            Ok(content) => {
                let mut headers = axum::http::HeaderMap::new();
                headers.insert(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                headers.insert(
                    axum::http::header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&format!(
                        "attachment; filename=\"exported_{}.{}\"",
                        network_id, ext
                    ))
                    .unwrap(),
                );
                (StatusCode::OK, headers, content).into_response()
            }
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("read output failed: {}", e) })),
            )
                .into_response(),
        },
        Ok(s) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("export tool failed with status {}", s) })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to run export tool: {}", e) })),
        )
            .into_response(),
    }
}

fn export_biox6_snapshot_payload(
    network_id: String,
    snapshot_json: String,
    preview_only: bool,
) -> axum::response::Response {
    let result = if preview_only {
        aarnn_biox6_exporter::preview_html_with_defaults(&snapshot_json, Some(&network_id))
            .map(|(html, _plan)| (true, html.into_bytes()))
    } else {
        aarnn_biox6_exporter::zip_export_with_defaults(&snapshot_json, Some(&network_id))
            .map(|(zip, _bundle)| (false, zip))
    };

    match result {
        Ok((true, content)) => {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            (StatusCode::OK, headers, content).into_response()
        }
        Ok((false, content)) => {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("application/zip"),
            );
            let filename = format!("{}_biox6.zip", safe_download_name(&network_id));
            headers.insert(
                axum::http::header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")).unwrap(),
            );
            (StatusCode::OK, headers, content).into_response()
        }
        Err(err) if preview_only => {
            let html = biox6_failure_html(&network_id, &err.to_string());
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            (StatusCode::OK, headers, html.into_bytes()).into_response()
        }
        Err(err) => {
            let message = format!("BIO X6 export failed for {network_id}: {err}");
            let artifact = aarnn_biox6_exporter::ExportArtifact {
                relative_path: "README-ERROR.txt".to_string(),
                content_type: "text/plain".to_string(),
                bytes: format!("{message}\n\nNo printer-ready BIO X6 job was generated because the physical non-overlap validation gate failed.\n").into_bytes(),
            };
            match aarnn_biox6_exporter::zip_artifacts(&[artifact]) {
                Ok(content) => {
                    let mut headers = axum::http::HeaderMap::new();
                    headers.insert(
                        axum::http::header::CONTENT_TYPE,
                        HeaderValue::from_static("application/zip"),
                    );
                    let filename = format!("{}_biox6-error.zip", safe_download_name(&network_id));
                    headers.insert(
                        axum::http::header::CONTENT_DISPOSITION,
                        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                            .unwrap(),
                    );
                    (StatusCode::OK, headers, content).into_response()
                }
                Err(zip_err) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("BIO X6 export failed: {}; diagnostic ZIP failed: {}", err, zip_err) })),
                )
                    .into_response(),
            }
        }
    }
}

fn biox6_failure_html(network_id: &str, error: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>BIO X6 Export Failed</title><style>body{{font-family:system-ui,sans-serif;margin:32px;line-height:1.5;color:#182017}}pre{{white-space:pre-wrap;background:#f6f8f3;border:1px solid #d8e0d1;border-radius:8px;padding:16px}}</style></head><body><h1>BIO X6 Export Failed</h1><p>No printer-ready BIO X6 preview was generated because the physical non-overlap validation gate failed.</p><pre>Network: {}\nError: {}</pre></body></html>",
        html_escape(&safe_download_name(network_id)),
        html_escape(error)
    )
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn safe_download_name(raw: &str) -> String {
    let name = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if name.is_empty() {
        "network".to_string()
    } else {
        name
    }
}

async fn export(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<ExportQuery>,
) -> impl IntoResponse {
    let Some(network_id) = query.network_id.clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing network_id" })),
        )
            .into_response();
    };
    if let Err(response) =
        authorize_tenant_cluster_route(&state, &user, ClusterRouteScope::ReadNetwork(&network_id))
            .await
    {
        return response;
    }
    // AARNN_RUST-G02: only allow-listed orchestrators are dialled.
    let addr = match state.cluster_targets.resolve(query.addr.as_deref()) {
        Ok(addr) => addr,
        Err(error) => return error.into_response(),
    };

    let target_addrs = match resolve_network_addrs(addr.clone(), &network_id, None).await {
        Ok(addrs) => addrs,
        Err(resp) => return resp.into_response(),
    };

    let mut snapshot_json: Option<String> = None;
    let mut last_error = String::from("no candidate target attempted");
    for target_addr in target_addrs {
        let mut client = match connect_cluster_stream_client(target_addr.clone()).await {
            Ok(client) => client,
            Err(e) => {
                last_error = format!("connect failed via {}: {}", target_addr, e);
                continue;
            }
        };

        match fetch_streamed_network_snapshot(
            &mut client,
            authenticated_grpc_request(NetworkSnapshotRequest {
                network_id: network_id.clone(),
                cut_epoch: 0,
                compact_json: false,
                ..Default::default()
            }),
        )
        .await
        {
            Ok(resp) => {
                snapshot_json = Some(resp.snapshot_json);
                break;
            }
            Err(e) => {
                last_error = format!("snapshot failed via {}: {}", target_addr, e);
            }
        }
    }

    let Some(snapshot_json) = snapshot_json else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": last_error })),
        )
            .into_response();
    };

    export_snapshot_payload(network_id, snapshot_json, query.format.to_lowercase()).await
}

async fn export_runtime_workspace(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(workspace_id): Path<String>,
    Query(query): Query<ExportQuery>,
) -> impl IntoResponse {
    let owner = match resolve_runtime_workspace_owner(&user, query.owner.as_deref()) {
        Ok(owner) => owner,
        Err(response) => return response,
    };
    let snapshot = match state
        .runtime
        .workspace_snapshot(&owner, &workspace_id)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(err) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    export_snapshot_payload(
        snapshot.workspace_id,
        snapshot.snapshot_json,
        query.format.to_lowercase(),
    )
    .await
}

fn runtime_workspace_scope_owners(user: &AuthUser) -> Vec<String> {
    let mut owners = vec![user.username.clone()];
    if user.is_admin
        && !owners
            .iter()
            .any(|owner| owner.eq_ignore_ascii_case("system"))
    {
        owners.push("system".to_string());
    }
    owners
}

fn resolve_runtime_workspace_owner(
    user: &AuthUser,
    requested_owner: Option<&str>,
) -> Result<String, axum::response::Response> {
    let owner = requested_owner.unwrap_or_default().trim();
    if owner.is_empty() || owner.eq_ignore_ascii_case(user.username.trim()) {
        return Ok(user.username.clone());
    }
    if user.is_admin && owner.eq_ignore_ascii_case("system") {
        return Ok("system".to_string());
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "workspace owner access denied" })),
    )
        .into_response())
}

fn apply_workspace_distribution_metadata(
    workspaces: &mut [WorkspaceSummary],
    distribution_by_network: &HashMap<String, Vec<WorkspaceDistributionEntry>>,
) {
    for workspace in workspaces {
        workspace.distributed_node_count = 0;
        workspace.distributed_node_ids.clear();
        workspace.distributed_distribution.clear();
        let network_id = workspace.network_id.trim();
        if network_id.is_empty() {
            continue;
        }
        if let Some(entries) = distribution_by_network.get(network_id) {
            let mut node_ids = entries
                .iter()
                .map(|entry| entry.node_id.trim().to_string())
                .filter(|node_id| !node_id.is_empty())
                .collect::<Vec<_>>();
            node_ids.sort();
            node_ids.dedup();
            workspace.distributed_node_count = node_ids.len();
            workspace.distributed_node_ids = node_ids;
            workspace.distributed_distribution = entries.clone();
        }
    }
}

fn apply_workspace_distribution_autoscaler_fallback(
    workspaces: &mut [WorkspaceSummary],
    autoscaler: &AutoscalerReport,
) {
    if !autoscaler.enabled {
        return;
    }

    // Distribution metadata can be empty when orchestrator mapping is temporarily
    // unavailable; derive a conservative fallback from autoscaler state so the UI
    // still reflects active multi-node execution.
    let inferred_node_count = autoscaler
        .cluster_nodes
        .unwrap_or_else(|| autoscaler.active_remote_nodes.saturating_add(1));
    if inferred_node_count <= 1 {
        return;
    }

    let mut remote_host_ids = autoscaler
        .active_remote_host_ids
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    remote_host_ids.sort();
    remote_host_ids.dedup();

    let mut fallback_node_ids = Vec::with_capacity(inferred_node_count);
    fallback_node_ids.push("local".to_string());
    for host_id in remote_host_ids {
        if fallback_node_ids.len() >= inferred_node_count {
            break;
        }
        fallback_node_ids.push(host_id);
    }
    while fallback_node_ids.len() < inferred_node_count {
        fallback_node_ids.push(format!("remote-{}", fallback_node_ids.len()));
    }

    for workspace in workspaces.iter_mut().filter(|workspace| workspace.running) {
        if workspace.distributed_node_count > 0
            || !workspace.distributed_node_ids.is_empty()
            || !workspace.distributed_distribution.is_empty()
        {
            continue;
        }
        workspace.distributed_node_count = inferred_node_count;
        workspace.distributed_node_ids = fallback_node_ids.clone();
    }
}

async fn fetch_workspace_distribution_by_network(
    state: &AppState,
) -> Option<HashMap<String, Vec<WorkspaceDistributionEntry>>> {
    let orchestrator = state.default_orchestrator.as_deref()?;
    let target_addr = normalize_target_addr(orchestrator);
    let mut client = connect_cluster_client(target_addr).await.ok()?;
    let status = client
        .get_system_status(authenticated_grpc_request(StatusRequest {}))
        .await
        .ok()?
        .into_inner();

    let mut active_nodes_by_network: HashMap<String, HashSet<String>> = HashMap::new();
    for node in &status.nodes {
        let node_id = node.node_id.trim();
        if node_id.is_empty() {
            continue;
        }
        for network_id in &node.active_networks {
            let network_id = network_id.trim();
            if network_id.is_empty() {
                continue;
            }
            active_nodes_by_network
                .entry(network_id.to_string())
                .or_default()
                .insert(node_id.to_string());
        }
    }

    let mut distribution_by_network: HashMap<String, Vec<WorkspaceDistributionEntry>> =
        HashMap::new();
    for network in &status.networks {
        let network_id = network.network_id.trim();
        if network_id.is_empty() {
            continue;
        }
        let entries = network
            .distribution
            .iter()
            .filter_map(|(node_id, range)| {
                let node_id = node_id.trim();
                (!node_id.is_empty()).then(|| WorkspaceDistributionEntry {
                    node_id: node_id.to_string(),
                    layers: range.layers.clone(),
                    layer_neuron_counts: range.layer_neuron_counts.clone(),
                    backup_layers: range.backup_layers.clone(),
                })
            })
            .collect::<Vec<_>>();
        if !entries.is_empty() {
            distribution_by_network.insert(network_id.to_string(), entries);
        } else if let Some(active_nodes) = active_nodes_by_network.get(network_id) {
            distribution_by_network.insert(
                network_id.to_string(),
                active_nodes
                    .iter()
                    .map(|node_id| WorkspaceDistributionEntry {
                        node_id: node_id.clone(),
                        ..WorkspaceDistributionEntry::default()
                    })
                    .collect(),
            );
        }
    }
    for (network_id, node_ids) in active_nodes_by_network {
        distribution_by_network
            .entry(network_id)
            .or_insert_with(|| {
                node_ids
                    .into_iter()
                    .map(|node_id| WorkspaceDistributionEntry {
                        node_id,
                        ..WorkspaceDistributionEntry::default()
                    })
                    .collect()
            });
    }

    for entries in distribution_by_network.values_mut() {
        entries.sort_by(|left, right| left.node_id.cmp(&right.node_id));
    }
    Some(distribution_by_network)
}

async fn enrich_workspace_summaries_with_distribution(
    state: &AppState,
    workspaces: &mut [WorkspaceSummary],
) {
    if workspaces.is_empty() {
        return;
    }
    if let Some(distribution) = fetch_workspace_distribution_by_network(state).await {
        apply_workspace_distribution_metadata(workspaces, &distribution);
    }
    let autoscaler = state.runtime.autoscaler_report().await;
    apply_workspace_distribution_autoscaler_fallback(workspaces, &autoscaler);
}

type ApiError = (StatusCode, Json<serde_json::Value>);

fn normalize_target_addr(raw: &str) -> String {
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("http://{}", raw)
    }
}

fn decode_hex_payload(raw: Option<String>) -> Result<Vec<u8>, ApiError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    decode_spike_hex_payload(trimmed).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
    })
}

async fn fetch_network_config(
    target_addr: &str,
    network_id: &str,
) -> Result<NetworkConfig, ApiError> {
    let mut client = connect_cluster_stream_client(target_addr.to_string())
        .await
        .map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("connect failed: {}", e) })),
            )
        })?;
    let response = fetch_streamed_network_snapshot(
        &mut client,
        authenticated_grpc_request(NetworkSnapshotRequest {
            network_id: network_id.to_string(),
            cut_epoch: 0,
            compact_json: false,
            ..Default::default()
        }),
    )
    .await
    .map_err(|e| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": format!("snapshot failed: {}", e) })),
        )
    })?;
    let snapshot_json = response.snapshot_json;

    if let Ok(snapshot) = decode_snapshot_with_profile_backfill(&snapshot_json) {
        Ok(snapshot.net)
    } else {
        aarnn_rust::aarnn::nmda_retune::network_config_from_json_str(&snapshot_json).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("failed to parse network snapshot: {}", e) })),
            )
        })
    }
}

async fn build_aer_batch(
    target_addr: &str,
    network_id: String,
    step_index: i64,
    time_ms: Option<f32>,
    dt_ms: Option<f32>,
    aer_base: u32,
    is_backward: bool,
    aer_payload_hex: Option<String>,
    spike_indices: Option<Vec<u32>>,
    input_values: Option<Vec<f32>>,
    spike_io: Option<SpikeIoConfig>,
) -> Result<SpikeBatch, ApiError> {
    let aer_payload = decode_hex_payload(aer_payload_hex)?;
    let spike_indices = spike_indices.unwrap_or_default();
    let has_input_values = input_values
        .as_ref()
        .map(|values| !values.is_empty())
        .unwrap_or(false);
    if aer_payload.is_empty() && spike_indices.is_empty() && !has_input_values {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "provide aer_payload_hex, spike_indices, or input_values"
            })),
        ));
    }

    if has_input_values {
        let net_cfg = fetch_network_config(target_addr, &network_id).await?;
        let mut combined = spikes_from_transport(
            &aer_payload,
            aer_base,
            &spike_indices,
            net_cfg.num_sensory_neurons,
        )
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
        let mut encoded = vec![0i8; net_cfg.num_sensory_neurons];
        let dt_ms = dt_ms.unwrap_or(1.0).max(0.001);
        let time_ms = time_ms.unwrap_or_else(|| step_index.max(0) as f32 * dt_ms);
        let io_cfg = spike_io.unwrap_or_else(|| net_cfg.spike_io.clone());
        encode_network_inputs_with(
            &io_cfg,
            net_cfg.num_sensory_neurons,
            net_cfg.num_output_neurons,
            input_values.as_deref().unwrap_or(&[]),
            &mut encoded,
            fastrand::f32,
            TemporalEncodingContext {
                step_index: step_index.max(0) as usize,
                time_ms,
                dt_ms,
            },
        );
        for (dst, src) in combined.iter_mut().zip(encoded.iter()) {
            if *src != 0 {
                *dst = 1;
            }
        }
        let exchange = encode_exchange((time_ms.max(0.0) * 1000.0) as u64, aer_base, &combined);
        return Ok(SpikeBatch {
            network_id,
            layer_index: EXTERNAL_SENSORY_LAYER_INDEX,
            step_index,
            spike_indices: exchange.spike_indices,
            is_backward,
            aer_payload: exchange.aer_payload,
            aer_base: exchange.aer_base,
            membrane_v: Vec::new(),
        });
    }

    Ok(SpikeBatch {
        network_id,
        layer_index: EXTERNAL_SENSORY_LAYER_INDEX,
        step_index,
        spike_indices,
        is_backward,
        aer_payload,
        aer_base,
        membrane_v: Vec::new(),
    })
}

async fn send_aer_batches(
    target_addr: String,
    batches: Vec<SpikeBatch>,
) -> Result<usize, ApiError> {
    if batches.is_empty() {
        return Ok(0);
    }
    let mut client = connect_cluster_client(target_addr.clone())
        .await
        .map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("connect failed: {}", e) })),
            )
        })?;

    let (tx, rx) = mpsc::channel::<SpikeBatch>(batches.len().clamp(1, 256));
    let outbound = ReceiverStream::new(rx);
    let response = client
        .stream_spikes(authenticated_grpc_request(outbound))
        .await
        .map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("stream_spikes failed: {}", e) })),
            )
        })?;
    let mut inbound = response.into_inner();
    let drain = tokio::spawn(async move { while let Ok(Some(_msg)) = inbound.message().await {} });

    let mut accepted = 0usize;
    for batch in batches {
        tx.send(batch).await.map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("stream send failed: {}", e) })),
            )
        })?;
        accepted += 1;
    }
    drop(tx);
    let _ = drain.await;
    Ok(accepted)
}

#[derive(Default)]
struct MirrorInferenceOutput {
    accepted_batches: usize,
    output_step_index: Option<u64>,
    output_spike_indices: Vec<u32>,
    output_aer_payload_hex: Option<String>,
    /// A candidate reported owning the output stage. When none did, the
    /// candidate list may be stale.
    output_owner_found: bool,
    output_window: Option<OutputWindowSummary>,
    timings: InferencePhaseTimings,
}

/// Where the time of one sensory-frame inference went.
#[derive(Clone, Copy, Debug, Default)]
struct InferencePhaseTimings {
    /// Streaming the frame until the receiving node finished handling it
    /// (the orchestrator forwards it to every worker first).
    send: Duration,
    /// Finding the output-stage owner after the frame was accepted.
    owner_read: Duration,
    /// Reading the response window, bounded by the inference timeout.
    output_wait: Duration,
}

/// Bound on streaming one frame to the orchestrator, which answers only
/// after forwarding it to every worker. That forward has its own per-worker
/// timeouts, but a stalled orchestrator previously held the exchange, and
/// the robot paused behind it, indefinitely.
const INFERENCE_SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on one activity read: the same as `/api/activity`'s. A read waits
/// for the owner's current step, and production output owners take up to a
/// second for one; the former 500 ms bound dropped the owner and ended the
/// exchange without output.
const INFERENCE_ACTIVITY_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Pause between attempts to find the output owner.
const INFERENCE_OWNER_RETRY: Duration = Duration::from_millis(50);
/// Candidates read at once while looking for the output-stage owner: the
/// production shared network's whole list (seven workers and the
/// orchestrator) in one round. The scan runs once per exchange, and again
/// only if the owner stops answering as the owner.
const INFERENCE_OWNER_SCAN_CONCURRENCY: usize = 8;

/// Inject one sensory frame and wait asynchronously for a later simulator
/// step. `GetNetworkActivity` is the authoritative output surface; the gRPC
/// spike stream itself is transport-only and must not be mistaken for neural
/// inference output.
async fn send_aer_inference(
    target_addr: String,
    activity_target_addrs: Vec<String>,
    batch: SpikeBatch,
    requested_timeout_ms: Option<u64>,
) -> Result<MirrorInferenceOutput, ApiError> {
    let network_id = batch.network_id.clone();
    let mut timings = InferencePhaseTimings::default();
    // Connect to the activity readers while the frame is in flight, each
    // connect bounded: one at a time and unbounded, an unreachable worker
    // could hold the exchange for minutes.
    let connect_readers = futures_util::future::join_all(activity_target_addrs.into_iter().map(
        |address| async move {
            let connect = connect_cluster_client(address);
            match tokio::time::timeout(ACTIVITY_CANDIDATE_TIMEOUT, connect).await {
                Ok(Ok(client)) => Some(client),
                _ => None,
            }
        },
    ));
    let send_started = tokio::time::Instant::now();
    let send = tokio::time::timeout(
        INFERENCE_SEND_TIMEOUT,
        send_aer_batches(target_addr.clone(), vec![batch]),
    );
    let (readers, sent) = tokio::join!(connect_readers, send);
    timings.send = send_started.elapsed();
    let accepted_batches = sent.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": format!(
                    "stream_spikes via {} timed out after {} ms",
                    target_addr,
                    INFERENCE_SEND_TIMEOUT.as_millis()
                )
            })),
        )
    })??;
    let mut owner = OutputOwnerReader::new(readers.into_iter().flatten().collect());
    let timeout_ms = requested_timeout_ms
        .or_else(|| {
            env_opt("AARNN_LLM_INFERENCE_TIMEOUT_MS").and_then(|value| value.parse::<u64>().ok())
        })
        .unwrap_or(5_000)
        .clamp(50, 60_000);
    let owner_started = tokio::time::Instant::now();
    let deadline = owner_started + Duration::from_millis(timeout_ms);
    // Capture the simulator position only after the transport handler accepted
    // the sensory frame. Returning a later step avoids mislabelling unrelated
    // output that happened while the frame was still in transit. The output
    // owner can be a different worker from the sensory ingress target. A read
    // that misses the owner (its step held the network) is retried until the
    // deadline instead of ending the exchange.
    let first_read = loop {
        if let Ok(Some(activity)) = tokio::time::timeout_at(deadline, owner.read(&network_id)).await
        {
            break Some(activity);
        }
        if tokio::time::Instant::now() + INFERENCE_OWNER_RETRY >= deadline {
            break None;
        }
        tokio::time::sleep(INFERENCE_OWNER_RETRY).await;
    };
    timings.owner_read = owner_started.elapsed();
    let Some(first_read) = first_read else {
        return Ok(MirrorInferenceOutput {
            accepted_batches,
            timings,
            ..MirrorInferenceOutput::default()
        });
    };

    // Collect the response window: every output frame of the configured
    // number of steps after the injection, read until the window is complete
    // or the deadline passes.
    let wait_started = tokio::time::Instant::now();
    let mut window = ResponseWindow::new(first_read.sim_step, response_window_steps());
    while !window.complete() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
        // A read in progress at the deadline no longer holds the exchange
        // past it.
        if let Ok(Some(activity)) = tokio::time::timeout_at(deadline, owner.read(&network_id)).await
        {
            window.observe(&activity);
        }
    }
    timings.output_wait = wait_started.elapsed();
    Ok(MirrorInferenceOutput {
        accepted_batches,
        output_step_index: window.first_output_step(),
        output_spike_indices: window.spike_indices(),
        output_aer_payload_hex: window.aer_payload().map(hex::encode),
        output_owner_found: true,
        output_window: Some(window.summary()),
        timings,
    })
}

type ActivityClient = DistributedNeuromorphicClient<tonic::transport::Channel>;

/// Reads the network's activity from whichever candidate owns its output
/// stage. The first owner in candidate order is chosen, as the former
/// one-at-a-time scan chose it, but the scan's reads overlap; once found,
/// the owner is read first, so a poll costs one read instead of a read of
/// every candidate ahead of it.
struct OutputOwnerReader {
    /// In candidate order, except that a found owner is moved to the front.
    candidates: Vec<ActivityClient>,
    owner_first: bool,
}

impl OutputOwnerReader {
    fn new(candidates: Vec<ActivityClient>) -> Self {
        Self {
            candidates,
            owner_first: false,
        }
    }

    async fn read(&mut self, network_id: &str) -> Option<NetworkActivityResponse> {
        if self.owner_first {
            if let Some(client) = self.candidates.first()
                && let Some(activity) = read_output_owner(client.clone(), network_id).await
            {
                return Some(activity);
            }
            self.owner_first = false;
        }
        let (index, activity) = scan_output_owner(
            self.candidates.clone(),
            INFERENCE_OWNER_SCAN_CONCURRENCY,
            |client| read_output_owner(client, network_id),
        )
        .await?;
        self.candidates[..=index].rotate_right(1);
        self.owner_first = true;
        Some(activity)
    }
}

/// The candidate's activity if it owns the output stage.
async fn read_output_owner(
    mut client: ActivityClient,
    network_id: &str,
) -> Option<NetworkActivityResponse> {
    let mut request = authenticated_grpc_request(NetworkActivityRequest {
        network_id: network_id.to_owned(),
    });
    request.set_timeout(INFERENCE_ACTIVITY_READ_TIMEOUT);
    let activity = client
        .get_network_activity(request)
        .await
        .ok()?
        .into_inner();
    activity.output_stage_assigned.then_some(activity)
}

/// Reads `candidates` in order, `concurrency` at a time, and returns the
/// index and answer of the first one that owns the output stage. Reads
/// still pending then are dropped.
async fn scan_output_owner<C, F, Fut>(
    candidates: Vec<C>,
    concurrency: usize,
    read: F,
) -> Option<(usize, NetworkActivityResponse)>
where
    F: Fn(C) -> Fut,
    Fut: std::future::Future<Output = Option<NetworkActivityResponse>>,
{
    let mut reads = futures_util::stream::iter(candidates.into_iter().enumerate())
        .map(|(index, candidate)| {
            let read = read(candidate);
            async move { (index, read.await) }
        })
        .buffered(concurrency.max(1));
    while let Some((index, activity)) = reads.next().await {
        if let Some(activity) = activity {
            return Some((index, activity));
        }
    }
    None
}

/// Browser/WebGL inference adapter. The browser sends sensory values or an
/// already encoded AER frame to this bounded HTTP gateway; the gateway keeps
/// target resolution, admission, logical-time assignment, and output history
/// on the same distributed path used by the native simulators.
fn peripheral_failure(status: StatusCode, message: impl ToString) -> Response {
    (status, Json(json!({ "error": message.to_string() }))).into_response()
}

fn has_explicit_peripheral_input_grant(
    state: &AppState,
    principal_id: &str,
    brain_id: &str,
) -> bool {
    let Some(management) = &state.management else {
        return has_configured_peripheral_input_grant(
            &state.configured_peripheral_input_grants,
            principal_id,
            brain_id,
        );
    };
    let Ok(management) = management.lock() else {
        return false;
    };
    management.state().allows_explicitly_for_brain(
        &Principal {
            id: principal_id.to_owned(),
        },
        brain_id,
        &ManagementCapability::PeripheralInput,
    )
}

fn has_configured_peripheral_input_grant(
    grants: &HashSet<(String, String)>,
    principal_id: &str,
    brain_id: &str,
) -> bool {
    grants.contains(&(principal_id.to_owned(), brain_id.to_owned()))
}

async fn create_peripheral_session(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(payload): Json<PeripheralSessionCreatePayload>,
) -> Response {
    if state.auth.mode == AuthMode::None {
        return peripheral_failure(
            StatusCode::FORBIDDEN,
            "peripheral access is disabled when web authentication is set to none",
        );
    }
    if payload.ttl_secs == 0 || payload.ttl_secs > MAX_PERIPHERAL_SESSION_TTL_SECS {
        return peripheral_failure(
            StatusCode::BAD_REQUEST,
            format!("ttl_secs must be between 1 and {MAX_PERIPHERAL_SESSION_TTL_SECS}"),
        );
    }
    let brain_id = payload.brain_id.trim();
    if !has_explicit_peripheral_input_grant(&state, &user.username, brain_id) {
        return peripheral_failure(
            StatusCode::FORBIDDEN,
            "no peripheral-input grant exists for this principal and brain",
        );
    }
    let id = CsrfToken::new_random().secret().to_owned();
    let mut registry = match state.peripheral_sessions.lock() {
        Ok(registry) => registry,
        Err(_) => {
            return peripheral_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "peripheral authorization state is unavailable",
            );
        }
    };
    let session = match registry.create(
        id,
        user.username,
        brain_id.to_owned(),
        ChannelKind::Aer,
        Direction::Input,
        now_ts(),
        payload.ttl_secs,
        payload.local_consent,
    ) {
        Ok(session) => session,
        Err(error) => {
            let status = match &error {
                aarnn_rust::peripheral::PeripheralError::PeripheralConsentRequired => {
                    StatusCode::BAD_REQUEST
                }
                aarnn_rust::peripheral::PeripheralError::PeripheralSessionCapacityExceeded => {
                    StatusCode::SERVICE_UNAVAILABLE
                }
                _ => StatusCode::BAD_REQUEST,
            };
            return peripheral_failure(status, error);
        }
    };
    let mut response = (
        StatusCode::CREATED,
        Json(json!({
            "session_id": session.id,
            "brain_id": session.brain_id,
            "channel": "aer",
            "direction": "input",
            "created_at_unix_secs": session.created_at_unix_secs,
            "expires_at_unix_secs": session.expires_at_unix_secs,
            "local_consent_at_unix_secs": session.local_consent_at_unix_secs,
            "indicator_active": session.indicator_active(now_ts()),
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn get_peripheral_session(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
) -> Response {
    if state.auth.mode == AuthMode::None {
        return peripheral_failure(StatusCode::FORBIDDEN, "authentication is required");
    }
    let session_id = match peripheral_session_token(&headers) {
        Ok(session_id) => session_id,
        Err(response) => return response,
    };
    let registry = match state.peripheral_sessions.lock() {
        Ok(registry) => registry,
        Err(_) => {
            return peripheral_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "peripheral authorization state is unavailable",
            );
        }
    };
    let Some(session) = registry.get(session_id) else {
        return peripheral_failure(StatusCode::NOT_FOUND, "peripheral session was not found");
    };
    if session.principal != user.username {
        return peripheral_failure(StatusCode::FORBIDDEN, "peripheral session owner mismatch");
    }
    Json(json!({
        "brain_id": session.brain_id.clone(),
        "channel": "aer",
        "direction": "input",
        "created_at_unix_secs": session.created_at_unix_secs,
        "expires_at_unix_secs": session.expires_at_unix_secs,
        "local_consent_at_unix_secs": session.local_consent_at_unix_secs,
        "revoked_at_unix_secs": session.revoked_at_unix_secs,
        "indicator_active": session.indicator_active(now_ts()),
    }))
    .into_response()
}

async fn revoke_peripheral_session(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
) -> Response {
    if state.auth.mode == AuthMode::None {
        return peripheral_failure(StatusCode::FORBIDDEN, "authentication is required");
    }
    let session_id = match peripheral_session_token(&headers) {
        Ok(session_id) => session_id,
        Err(response) => return response,
    };
    let mut registry = match state.peripheral_sessions.lock() {
        Ok(registry) => registry,
        Err(_) => {
            return peripheral_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "peripheral authorization state is unavailable",
            );
        }
    };
    match registry.revoke(session_id, &user.username, now_ts()) {
        Ok(session) => Json(json!({
            "revoked": true,
            "brain_id": session.brain_id,
            "channel": "aer",
            "direction": "input",
            "revoked_at_unix_secs": session.revoked_at_unix_secs,
            "indicator_active": false,
        }))
        .into_response(),
        Err(aarnn_rust::peripheral::PeripheralError::PeripheralSessionNotFound) => {
            peripheral_failure(StatusCode::NOT_FOUND, "peripheral session was not found")
        }
        Err(error) => peripheral_failure(StatusCode::FORBIDDEN, error),
    }
}

fn peripheral_session_token(headers: &HeaderMap) -> Result<&str, Response> {
    headers
        .get("x-aarnn-peripheral-session")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            peripheral_failure(
                StatusCode::FORBIDDEN,
                "an active peripheral session is required",
            )
        })
}

fn authorize_peripheral_aer_input(
    state: &AppState,
    user: &AuthUser,
    headers: &HeaderMap,
    brain_id: &str,
) -> Result<(), Response> {
    if state.auth.mode == AuthMode::None {
        return Err(peripheral_failure(
            StatusCode::FORBIDDEN,
            "peripheral access is disabled when web authentication is set to none",
        ));
    }
    if !has_explicit_peripheral_input_grant(state, &user.username, brain_id.trim()) {
        return Err(peripheral_failure(
            StatusCode::FORBIDDEN,
            "the principal no longer has a peripheral-input grant for this brain",
        ));
    }
    let session_id = peripheral_session_token(headers)?;
    let registry = state.peripheral_sessions.lock().map_err(|_| {
        peripheral_failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "peripheral authorization state is unavailable",
        )
    })?;
    registry
        .authorize(
            session_id,
            &user.username,
            brain_id.trim(),
            ChannelKind::Aer,
            Direction::Input,
            now_ts(),
        )
        .map_err(|error| peripheral_failure(StatusCode::FORBIDDEN, error))
}

fn authorize_simulation_aer_input(
    state: &AppState,
    user: &AuthUser,
    brain_id: &str,
) -> Result<(), Response> {
    let allowlisted_service =
        is_simulation_ingress_principal(user, &state.simulation_ingress_principals);
    let has_brain_grant = allowlisted_service
        && has_explicit_peripheral_input_grant(state, &user.username, brain_id.trim());
    if let Some(message) =
        simulation_aer_input_denial(state.auth.mode, allowlisted_service, has_brain_grant)
    {
        return Err(peripheral_failure(StatusCode::FORBIDDEN, message));
    }
    Ok(())
}

fn simulation_aer_input_denial(
    auth_mode: AuthMode,
    allowlisted_service: bool,
    has_brain_grant: bool,
) -> Option<&'static str> {
    if auth_mode == AuthMode::None {
        Some("simulation ingress is disabled when web authentication is set to none")
    } else if !allowlisted_service {
        Some("an allow-listed simulation service identity is required")
    } else if !has_brain_grant {
        Some("the simulation service has no exact input grant for this brain")
    } else {
        None
    }
}

fn validate_simulation_aer_frame_metadata(
    session_id: Option<&str>,
    step_index: Option<i64>,
    has_address_override: bool,
    has_node_override: bool,
) -> Result<(), &'static str> {
    if has_address_override || has_node_override {
        return Err("simulation ingress does not accept target address or node overrides");
    }
    match session_id.map(str::trim).filter(|value| !value.is_empty()) {
        None => return Err("stable producer session_id is required for simulation ingress"),
        Some(value) if value.len() > 128 => {
            return Err("simulation producer session_id must be at most 128 bytes");
        }
        Some(_) => {}
    }
    match step_index {
        Some(step) if step >= 0 => Ok(()),
        Some(_) => Err("simulation step_index must be non-negative"),
        None => Err("shared-world step_index is required for simulation ingress"),
    }
}

async fn aer_infer(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
    Json(payload): Json<AerInferencePayload>,
) -> impl IntoResponse {
    if payload.network_id.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "network_id is required" })),
        )
            .into_response();
    }
    if let Err(response) =
        authorize_peripheral_aer_input(&state, &user, &headers, &payload.network_id)
    {
        return response;
    }
    if payload
        .input_values
        .as_ref()
        .is_some_and(|values| values.len() > 8192)
    {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "WebGL sensory frame exceeds the 8192-value bound" })),
        )
            .into_response();
    }

    let orchestrator_addr = match state.cluster_targets.resolve(None) {
        Ok(addr) => addr,
        Err(err) => return err.into_response(),
    };
    let activity_target_addrs = match resolve_network_addrs(
        orchestrator_addr,
        &payload.network_id,
        payload.node_id.clone(),
    )
    .await
    {
        Ok(addrs) => addrs,
        Err(err) => return err.into_response(),
    };
    let Some(target_addr) = activity_target_addrs.first().cloned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "no candidate target address resolved" })),
        )
            .into_response();
    };

    let batch = match build_aer_batch(
        &target_addr,
        payload.network_id.clone(),
        payload.step_index.unwrap_or(0),
        payload.time_ms,
        payload.dt_ms,
        payload.aer_base.unwrap_or(0),
        payload.is_backward.unwrap_or(false),
        payload.aer_payload_hex,
        payload.spike_indices,
        payload.input_values,
        payload.spike_io,
    )
    .await
    {
        Ok(batch) => batch,
        Err(err) => return err.into_response(),
    };

    match send_aer_inference(
        target_addr.clone(),
        activity_target_addrs,
        batch,
        payload.timeout_ms,
    )
    .await
    {
        Ok(output) => (
            StatusCode::OK,
            Json(json!({
                "accepted_batches": output.accepted_batches,
                "target": target_addr,
                "network_id": payload.network_id,
                "output_step_index": output.output_step_index,
                "output_spike_indices": output.output_spike_indices,
                "output_aer_payload_hex": output.output_aer_payload_hex,
                "output_window": output.output_window,
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// Default length, in simulation steps, of the response window read after an
/// injected sensory frame (`AARNN_LLM_RESPONSE_WINDOW_STEPS`). The slowest
/// production output owner steps about five times a second, so 20 steps fit
/// the default 5 s inference timeout with room to find the owner first.
const DEFAULT_RESPONSE_WINDOW_STEPS: u64 = 20;
const MAX_RESPONSE_WINDOW_STEPS: u64 = 4096;

fn response_window_steps() -> u64 {
    env_opt("AARNN_LLM_RESPONSE_WINDOW_STEPS")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_RESPONSE_WINDOW_STEPS)
        .clamp(1, MAX_RESPONSE_WINDOW_STEPS)
}

/// One output frame of a response window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct OutputFrame {
    step: u64,
    indices: Vec<u32>,
}

/// What the network's output owner showed over the response window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct OutputWindowSummary {
    /// The owner's step when the frame had been accepted; the window holds
    /// the steps after it.
    after_step: u64,
    /// Steps the window asked for (`AARNN_LLM_RESPONSE_WINDOW_STEPS`).
    steps: u64,
    /// Steps of the window whose output frame was read. Less than `steps`
    /// when the inference timeout ended the window early.
    observed_steps: u64,
    /// Steps inside the observed range that fell out of the owner's activity
    /// history between two reads, so their output is unknown.
    missed_steps: u64,
    complete: bool,
    /// Every non-empty output frame in the window, oldest first.
    frames: Vec<OutputFrame>,
}

/// The output spikes evoked over a bounded window of simulation steps after
/// an injected sensory frame.
///
/// The mirror used to return the first non-empty output frame it saw, a
/// single step. With output layers that fire sparsely most single steps are
/// empty, so the answer depended on which step a read happened to land on.
/// The window instead collects every output frame of the `steps` steps after
/// the injection from the owner's activity history (newest first, one frame
/// per step), across as many reads as it takes.
#[derive(Clone, Debug)]
struct ResponseWindow {
    after_step: u64,
    steps: u64,
    /// Highest window step whose frame has been read; `after_step` until the
    /// first one.
    observed_through: u64,
    missed_steps: u64,
    frames: BTreeMap<u64, Vec<u32>>,
}

impl ResponseWindow {
    fn new(after_step: u64, steps: u64) -> Self {
        Self {
            after_step,
            steps: steps.max(1),
            observed_through: after_step,
            missed_steps: 0,
            frames: BTreeMap::new(),
        }
    }

    fn last_step(&self) -> u64 {
        self.after_step.saturating_add(self.steps)
    }

    /// Takes the window's frames from one read of the output owner. Reads
    /// that do not come from the output owner are ignored.
    fn observe(&mut self, activity: &NetworkActivityResponse) {
        if !activity.output_stage_assigned || activity.sim_step <= self.observed_through {
            return;
        }
        let newest = activity.sim_step;
        // Frame `offset` of the newest-first history is step `newest - offset`.
        // A read without history still carries the current frame.
        let mut frames = activity
            .output_history
            .iter()
            .enumerate()
            .map(|(offset, frame)| (newest.saturating_sub(offset as u64), frame))
            .collect::<Vec<_>>();
        if frames.is_empty()
            && let Some(current) = activity.output.as_ref()
        {
            frames.push((newest, current));
        }
        let Some(oldest) = frames.last().map(|(step, _)| *step) else {
            return;
        };
        let through = newest.min(self.last_step());
        // Steps between the previous read and the oldest frame of this one
        // left the history unseen.
        let first_unseen = self.observed_through.saturating_add(1);
        if oldest > first_unseen {
            self.missed_steps += oldest.min(through.saturating_add(1)) - first_unseen;
        }
        for (step, frame) in frames {
            if step > self.observed_through && step <= through && !frame.indices.is_empty() {
                self.frames.insert(step, frame.indices.clone());
            }
        }
        self.observed_through = through;
    }

    fn complete(&self) -> bool {
        self.observed_through >= self.last_step()
    }

    fn first_output_step(&self) -> Option<u64> {
        self.frames.keys().next().copied()
    }

    /// Output neurons that fired in the window, each once, in the order they
    /// first fired (ties by index).
    fn spike_indices(&self) -> Vec<u32> {
        let mut seen = HashSet::new();
        let mut indices = Vec::new();
        for frame in self.frames.values() {
            let mut step_indices = frame.clone();
            step_indices.sort_unstable();
            for index in step_indices {
                if seen.insert(index) {
                    indices.push(index);
                }
            }
        }
        indices
    }

    /// The window's output as one AER frame: each neuron that fired, once.
    fn aer_payload(&self) -> Option<Vec<u8>> {
        let indices = self.spike_indices();
        let width = indices.iter().max().map(|max| *max as usize + 1)?;
        let mut dense = vec![0i8; width];
        for index in indices {
            dense[index as usize] = 1;
        }
        Some(encode_exchange(0, 0, &dense).aer_payload)
    }

    fn summary(&self) -> OutputWindowSummary {
        OutputWindowSummary {
            after_step: self.after_step,
            steps: self.steps,
            observed_steps: self.observed_through - self.after_step,
            missed_steps: self.missed_steps,
            complete: self.complete(),
            frames: self
                .frames
                .iter()
                .map(|(step, indices)| OutputFrame {
                    step: *step,
                    indices: indices.clone(),
                })
                .collect(),
        }
    }
}

const LLM_MIRROR_MAX_TEXT_CHARS: usize = 8192;
const LLM_MIRROR_MAX_SPIKES: usize = 4096;
const LLM_MIRROR_DEFAULT_SPIKES: usize = 128;

async fn llm_mirror(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
    Json(payload): Json<LlmMirrorPayload>,
) -> impl IntoResponse {
    if let Some(network_id) = payload
        .network_id
        .as_deref()
        .map(str::trim)
        .filter(|network_id| !network_id.is_empty())
    {
        if let Err(response) = authorize_peripheral_aer_input(&state, &user, &headers, network_id) {
            return response;
        }
    }
    let request_id = payload.request_id.trim().to_string();
    if request_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "request_id is required" })),
        )
            .into_response();
    }
    let conversation_id = payload
        .conversation_id
        .trim()
        .to_string()
        .chars()
        .take(256)
        .collect::<String>();
    if conversation_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "conversation_id is required" })),
        )
            .into_response();
    }
    let workflow = payload.workflow.trim().to_string();
    if workflow.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "workflow is required" })),
        )
            .into_response();
    }
    let role = payload.role.trim().to_string();
    if role.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "role is required" })),
        )
            .into_response();
    }
    let text = truncate_mirror_text(&compact_mirror_text(payload.text.as_str()));
    if text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "text is required" })),
        )
            .into_response();
    }
    let system = payload
        .system
        .as_deref()
        .map(compact_mirror_text)
        .map(|value| truncate_mirror_text(&value))
        .filter(|value| !value.is_empty());
    let prompt_text = payload
        .prompt_text
        .as_deref()
        .map(compact_mirror_text)
        .map(|value| truncate_mirror_text(&value))
        .filter(|value| !value.is_empty());
    let provider = normalize_optional_text(payload.provider.as_deref());
    let model = normalize_optional_text(payload.model.as_deref());
    let request_category = normalize_optional_text(payload.request_category.as_deref());
    let sensory_spikes = normalise_mirror_spikes(
        payload.sensory_spikes.clone(),
        payload.aer_base,
        payload.aer_payload_hex.as_str(),
        text.as_str(),
    );
    let exchange_spikes = sensory_spikes
        .iter()
        .map(|value| if *value > 0 { 1i8 } else { 0i8 })
        .collect::<Vec<_>>();
    let exchange = encode_exchange(
        mirror_now_ms().saturating_mul(1000),
        payload.aer_base,
        &exchange_spikes,
    );
    let aer_payload_hex = hex::encode(&exchange.aer_payload);
    let spike_count = exchange.spike_indices.len();
    // Embodied simulation input for this network waits while the exchange is
    // stimulated and its output read, and for the configured hold after.
    let mirror_guard = payload
        .network_id
        .as_deref()
        .map(str::trim)
        .filter(|network_id| !network_id.is_empty())
        .map(|network_id| state.llm_mirror_activity.begin(network_id));
    let stimulation =
        stimulate_llm_mirror(state.as_ref(), &payload, aer_payload_hex.as_str()).await;
    drop(mirror_guard);
    // Decode before teaching.  Learning from `text` before decoding this same
    // exchange leaks the LLM target into the SNN candidate and inflates the
    // paired score.  The current observation may only affect later samples.
    let mut decoder = state.llm_output_vocab.write().await;
    let candidate = build_llm_mirror_candidate(
        &payload.direction,
        payload.request_candidate_reply,
        &stimulation,
        &decoder,
    );
    learn_dynamic_output_decoder(&mut decoder, &text, &stimulation.output_spike_indices);
    drop(decoder);
    let record = LlmMirrorRecord {
        recorded_at: mirror_now_ms(),
        actor: user.username.clone(),
        actor_role: user.role.clone(),
        actor_groups: user.groups.clone(),
        request_id: request_id.clone(),
        conversation_id: conversation_id.clone(),
        workflow,
        role,
        direction: payload.direction,
        provider,
        model,
        request_category,
        system,
        prompt_text,
        text: text.clone(),
        message_roles: payload.message_roles,
        aer_base: payload.aer_base,
        output_base: payload.output_base,
        aer_payload_hex: aer_payload_hex.clone(),
        sensory_spikes: sensory_spikes.clone(),
        stimulation: LlmMirrorStimulusResponse {
            attempted: stimulation.attempted,
            accepted_batches: stimulation.accepted_batches,
            target: stimulation.target.clone(),
            network_id: stimulation.network_id.clone(),
            error: stimulation.error.clone(),
            output_step_index: stimulation.output_step_index,
            output_spike_indices: stimulation.output_spike_indices.clone(),
            output_aer_payload_hex: stimulation.output_aer_payload_hex.clone(),
            output_window: stimulation.output_window.clone(),
        },
        candidate: candidate.as_ref().map(clone_llm_mirror_candidate),
    };
    if let Err(error) = persist_llm_mirror_record(
        state.runtime.root_dir().to_path_buf(),
        conversation_id.as_str(),
        request_id.as_str(),
        payload.direction,
        record,
    )
    .await
    {
        eprintln!(
            "[warn] failed to persist mirrored LLM exchange request_id={} error={}",
            request_id, error
        );
    }

    (
        StatusCode::OK,
        Json(LlmMirrorResponseBody {
            accepted: true,
            request_id,
            conversation_id,
            direction: payload.direction,
            text_chars: text.chars().count(),
            spike_count,
            aer_payload_hex,
            candidate,
            stimulation: Some(stimulation),
        }),
    )
        .into_response()
}

fn compact_mirror_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_mirror_text(value: &str) -> String {
    value.chars().take(LLM_MIRROR_MAX_TEXT_CHARS).collect()
}

fn normalize_optional_text(value: Option<&str>) -> Option<String> {
    value
        .map(compact_mirror_text)
        .map(|value| truncate_mirror_text(&value))
        .filter(|value| !value.is_empty())
}

fn dynamic_decoder_path() -> PathBuf {
    env_opt("AARNN_LLM_OUTPUT_DECODER_PATH")
        .or_else(|| env_opt("AARNN_LLM_OUTPUT_VOCAB_PATH"))
        .map(PathBuf::from)
        .or_else(|| {
            env_opt("NM_WEB_UI_RUNTIME_ROOT")
                .map(|root| PathBuf::from(root).join("llm_output_decoder.json"))
        })
        .unwrap_or_else(|| PathBuf::from("data/runtime/llm_output_decoder.json"))
}

fn load_dynamic_output_decoder() -> DynamicOutputDecoder {
    let path = dynamic_decoder_path();
    let raw =
        env_opt("AARNN_LLM_OUTPUT_DECODER_JSON").or_else(|| std::fs::read_to_string(&path).ok());
    let Some(raw) = raw else {
        return DynamicOutputDecoder::default();
    };
    if let Ok(decoder) = serde_json::from_str::<DynamicOutputDecoder>(&raw) {
        return decoder;
    }
    // Preserve compatibility with the original static {\"neuron\":\"token\"}
    // vocabulary while upgrading it to learned/versioned state.
    serde_json::from_str::<HashMap<String, String>>(&raw)
        .map(|legacy| DynamicOutputDecoder {
            mappings: legacy
                .into_iter()
                .filter_map(|(index, text)| {
                    Some((
                        index.parse().ok()?,
                        DecoderEntry {
                            text,
                            observations: 1,
                        },
                    ))
                })
                .collect(),
            ..DynamicOutputDecoder::default()
        })
        .unwrap_or_else(|error| {
            eprintln!("[warn] invalid AARNN output decoder state: {error}");
            DynamicOutputDecoder::default()
        })
}

fn learn_dynamic_output_decoder(
    decoder: &mut DynamicOutputDecoder,
    teacher_text: &str,
    output_spikes: &[u32],
) {
    if output_spikes.is_empty() || teacher_text.trim().is_empty() {
        return;
    }
    let words = teacher_text.split_whitespace().collect::<Vec<_>>();
    let chunks = if output_spikes.len() == 1 {
        vec![teacher_text.trim().to_string()]
    } else {
        output_spikes
            .iter()
            .enumerate()
            .map(|(position, _)| {
                let start = position * words.len() / output_spikes.len();
                let end = ((position + 1) * words.len() / output_spikes.len())
                    .max(start + 1)
                    .min(words.len());
                words[start..end].join(" ")
            })
            .collect()
    };
    for (index, text) in output_spikes.iter().copied().zip(chunks) {
        if text.is_empty() {
            continue;
        }
        let entry = decoder.mappings.entry(index).or_default();
        if entry.text != text {
            entry.text = text;
            entry.observations = 0;
        }
        entry.observations = entry.observations.saturating_add(1);
        decoder.network_neurons = decoder.network_neurons.max(u64::from(index) + 1);
    }
    decoder.version = decoder.version.saturating_add(1);
    decoder.updated_at = mirror_now_ms();
    if let Err(error) = write_json_pretty(&dynamic_decoder_path(), decoder) {
        eprintln!("[warn] failed to persist dynamic AARNN output decoder: {error}");
    }
}

fn normalise_mirror_spikes(
    spikes: Vec<u8>,
    aer_base: u32,
    aer_payload_hex: &str,
    text: &str,
) -> Vec<u8> {
    let sanitized = spikes
        .into_iter()
        .take(LLM_MIRROR_MAX_SPIKES)
        .map(|value| if value > 0 { 1u8 } else { 0u8 })
        .collect::<Vec<_>>();
    if sanitized.iter().any(|value| *value > 0) {
        sanitized
    } else {
        if let Ok(aer_payload) = decode_spike_hex_payload(aer_payload_hex) {
            if let Ok(decoded) =
                spikes_from_transport(&aer_payload, aer_base, &[], LLM_MIRROR_DEFAULT_SPIKES)
            {
                let decoded = decoded
                    .into_iter()
                    .map(|value| if value > 0 { 1u8 } else { 0u8 })
                    .collect::<Vec<_>>();
                if decoded.iter().any(|value| *value > 0) {
                    return decoded;
                }
            }
        }
        text_to_mirror_spikes(text, LLM_MIRROR_DEFAULT_SPIKES)
    }
}

fn text_to_mirror_spikes(text: &str, sensory_size: usize) -> Vec<u8> {
    let sensory_size = sensory_size.clamp(32, LLM_MIRROR_MAX_SPIKES);
    let mut spikes = vec![0u8; sensory_size];
    let compact = compact_mirror_text(text).to_ascii_lowercase();
    let bytes = compact.as_bytes();
    if bytes.is_empty() {
        return spikes;
    }
    let target = (sensory_size / 4).clamp(2, 64).min(sensory_size);
    let mut ranked = (0..bytes.len())
        .map(|index| {
            let end = (index + 5).min(bytes.len());
            let mut hash = 0xcbf29ce484222325u64;
            for byte in &bytes[index..end] {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            hash ^= (index as u64).wrapping_mul(0x9e3779b97f4a7c15);
            (hash, (hash as usize) % sensory_size)
        })
        .collect::<Vec<_>>();
    ranked.sort_unstable();
    let mut active = 0usize;
    for (_, neuron) in ranked {
        if spikes[neuron] == 0 {
            spikes[neuron] = 1;
            active += 1;
        }
        if active >= target {
            break;
        }
    }
    spikes
}

fn build_llm_mirror_candidate(
    direction: &LlmMirrorDirection,
    request_candidate_reply: bool,
    stimulation: &LlmMirrorStimulusResponse,
    output_vocab: &DynamicOutputDecoder,
) -> Option<LlmMirrorCandidateResponse> {
    if !request_candidate_reply || !matches!(direction, LlmMirrorDirection::Output) {
        return None;
    }
    let reply_text = decode_llm_output_tokens(&stimulation.output_spike_indices, output_vocab);
    let mapped = stimulation
        .output_spike_indices
        .iter()
        .filter(|index| output_vocab.mappings.contains_key(index))
        .count();
    let coverage = mapped as f64 / stimulation.output_spike_indices.len().max(1) as f64;
    let confidence = reply_text.as_ref().map(|_| {
        let observations = stimulation
            .output_spike_indices
            .iter()
            .filter_map(|index| output_vocab.mappings.get(index))
            .map(|entry| entry.observations)
            .min()
            .unwrap_or(0) as f64;
        let maturity = (observations / 20.0).clamp(0.0, 1.0);
        (0.5 + coverage * 0.25 + maturity * 0.24).clamp(0.5, 0.99)
    });
    let source = if reply_text.is_some() {
        "network_output_decoder"
    } else if stimulation.output_step_index.is_some() {
        "network_output_unmapped"
    } else {
        "network_output_unavailable"
    };
    Some(LlmMirrorCandidateResponse {
        usable: reply_text.is_some(),
        reply_text,
        confidence: confidence.map(|value| (value * 1000.0).round() / 1000.0),
        source: Some(source.to_string()),
        output_spike_indices: stimulation.output_spike_indices.clone(),
        output_aer_payload_hex: stimulation.output_aer_payload_hex.clone(),
        decoder_version: output_vocab.version,
        decoder_mapped_neurons: output_vocab.mappings.len(),
        network_neurons: output_vocab.network_neurons,
    })
}

fn decode_llm_output_tokens(
    spike_indices: &[u32],
    output_vocab: &DynamicOutputDecoder,
) -> Option<String> {
    let mut tokens = spike_indices
        .iter()
        .filter_map(|index| output_vocab.mappings.get(index))
        .map(|entry| entry.text.trim())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    tokens.dedup();
    let decoded = tokens.join(" ");
    (!decoded.is_empty()).then_some(decoded)
}

fn clone_llm_mirror_candidate(
    candidate: &LlmMirrorCandidateResponse,
) -> LlmMirrorCandidateResponse {
    LlmMirrorCandidateResponse {
        reply_text: candidate.reply_text.clone(),
        confidence: candidate.confidence,
        usable: candidate.usable,
        source: candidate.source.clone(),
        output_spike_indices: candidate.output_spike_indices.clone(),
        output_aer_payload_hex: candidate.output_aer_payload_hex.clone(),
        decoder_version: candidate.decoder_version,
        decoder_mapped_neurons: candidate.decoder_mapped_neurons,
        network_neurons: candidate.network_neurons,
    }
}

async fn stimulate_llm_mirror(
    state: &AppState,
    payload: &LlmMirrorPayload,
    aer_payload_hex: &str,
) -> LlmMirrorStimulusResponse {
    let network_id = payload
        .network_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let Some(network_id) = network_id else {
        return LlmMirrorStimulusResponse {
            attempted: false,
            accepted_batches: 0,
            target: None,
            network_id: None,
            error: None,
            output_step_index: None,
            output_spike_indices: Vec::new(),
            output_aer_payload_hex: None,
            output_window: None,
        };
    };

    let mut response = LlmMirrorStimulusResponse {
        attempted: true,
        accepted_batches: 0,
        target: None,
        network_id: Some(network_id.clone()),
        error: None,
        output_step_index: None,
        output_spike_indices: Vec::new(),
        output_aer_payload_hex: None,
        output_window: None,
    };

    let exchange_started = tokio::time::Instant::now();
    let orchestrator_addr = match state.cluster_targets.resolve(None) {
        Ok(addr) => addr,
        Err(err) => {
            response.error = Some(api_error_message(err));
            return response;
        }
    };

    let node_id = payload
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    // The candidate output readers come from the orchestrator's full system
    // status. Every exchange used to ask for it afresh, which took the
    // production orchestrator seconds per exchange; reuse the list briefly,
    // as /api/activity does. Each read still checks which candidate owns
    // the output stage, and the entry is dropped when none does.
    let targets_key = (
        orchestrator_addr.clone(),
        network_id.clone(),
        node_id.clone(),
    );
    let resolved = state
        .activity_targets
        .get_or_try_fetch(&targets_key, || async {
            tokio::time::timeout(
                MIRROR_RESOLVE_TIMEOUT,
                resolve_network_addrs(orchestrator_addr.clone(), &network_id, node_id.clone()),
            )
            .await
            .unwrap_or_else(|_| {
                Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "orchestrator status timed out" })),
                ))
            })
            .map(Arc::new)
        })
        .await;
    let activity_target_addrs = match resolved {
        Ok(addrs) => addrs.as_ref().clone(),
        Err(err) if node_id.is_some() => {
            response.error = Some(api_error_message(err));
            return response;
        }
        Err(_) => vec![orchestrator_addr.clone()],
    };
    let resolve_elapsed = exchange_started.elapsed();
    let candidate_count = activity_target_addrs.len();
    let target_addr = if node_id.is_some() {
        activity_target_addrs
            .first()
            .cloned()
            .unwrap_or_else(|| orchestrator_addr.clone())
    } else {
        orchestrator_addr
    };
    response.target = Some(target_addr.clone());

    let batch = match build_aer_batch(
        &target_addr,
        network_id.clone(),
        0,
        None,
        None,
        payload.aer_base,
        matches!(payload.direction, LlmMirrorDirection::Output),
        Some(aer_payload_hex.to_string()),
        None,
        None,
        None,
    )
    .await
    {
        Ok(batch) => batch,
        Err(err) => {
            response.error = Some(api_error_message(err));
            return response;
        }
    };

    let inference = send_aer_inference(target_addr, activity_target_addrs, batch, None).await;
    let timings = inference
        .as_ref()
        .map(|inference| inference.timings)
        .unwrap_or_default();
    if inference
        .as_ref()
        .is_ok_and(|inference| !inference.output_owner_found)
    {
        // Placement may have moved to a worker the cached list lacks.
        state.activity_targets.invalidate(&targets_key);
    }
    let total = exchange_started.elapsed();
    let window = inference
        .as_ref()
        .ok()
        .and_then(|inference| inference.output_window.as_ref());
    let reason = if inference.is_err() {
        Some("error")
    } else if window.is_none() {
        Some("no-output-owner")
    } else if window.is_some_and(|window| !window.complete) {
        Some("partial-window")
    } else if total.saturating_sub(timings.output_wait) >= MIRROR_SLOW_PHASES {
        Some("slow")
    } else {
        None
    };
    if let Some(reason) = reason {
        eprintln!(
            "[llm-mirror] exchange reason={} network={} candidates={} window_steps={}/{} missed_steps={} output_frames={} output_spikes={} resolve_ms={} send_ms={} owner_read_ms={} output_wait_ms={} total_ms={}",
            reason,
            network_id,
            candidate_count,
            window.map_or(0, |window| window.observed_steps),
            window.map_or(0, |window| window.steps),
            window.map_or(0, |window| window.missed_steps),
            window.map_or(0, |window| window.frames.len()),
            window.map_or(0, |window| window
                .frames
                .iter()
                .map(|frame| frame.indices.len())
                .sum::<usize>()),
            resolve_elapsed.as_millis(),
            timings.send.as_millis(),
            timings.owner_read.as_millis(),
            timings.output_wait.as_millis(),
            total.as_millis(),
        );
    }
    match inference {
        Ok(inference) => {
            response.accepted_batches = inference.accepted_batches;
            response.output_step_index = inference.output_step_index;
            response.output_spike_indices = inference.output_spike_indices;
            response.output_aer_payload_hex = inference.output_aer_payload_hex;
            response.output_window = inference.output_window;
            response
        }
        Err(err) => {
            response.error = Some(api_error_message(err));
            response
        }
    }
}

/// Bound on resolving the output readers for a mirrored exchange. On timeout
/// an exchange without a selected node reads only the orchestrator, as when
/// resolution fails.
const MIRROR_RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// An exchange whose transport phases (everything but reading the response
/// window) take this long is logged with its phase timings, as is one that
/// found no output owner or ended its window early.
const MIRROR_SLOW_PHASES: Duration = Duration::from_secs(1);

async fn persist_llm_mirror_record(
    runtime_root: PathBuf,
    conversation_id: &str,
    request_id: &str,
    direction: LlmMirrorDirection,
    record: LlmMirrorRecord,
) -> anyhow::Result<()> {
    let safe_conversation = sanitize_mirror_segment(conversation_id, "conversation");
    let safe_request = sanitize_mirror_segment(request_id, "request");
    let path = runtime_root
        .join("llm_mirror")
        .join(safe_conversation)
        .join(format!(
            "{}-{}-{}.json",
            mirror_now_ms(),
            safe_request,
            mirror_direction_label(direction)
        ));
    tokio::task::spawn_blocking(move || write_json_pretty(&path, &record))
        .await
        .context("llm mirror persistence task failed")?
}

fn sanitize_mirror_segment(raw: &str, fallback: &str) -> String {
    let sanitized = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches(|ch| ch == '-' || ch == '.')
        .to_ascii_lowercase();
    if sanitized.is_empty() {
        fallback.to_string()
    } else {
        sanitized
    }
}

fn mirror_direction_label(direction: LlmMirrorDirection) -> &'static str {
    match direction {
        LlmMirrorDirection::Input => "input",
        LlmMirrorDirection::Output => "output",
    }
}

fn mirror_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn api_error_message(error: ApiError) -> String {
    let (status, Json(payload)) = error;
    payload
        .get("error")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            payload
                .get("details")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| status.to_string())
}

async fn aer_inject(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
    Json(payload): Json<AerInjectPayload>,
) -> Response {
    aer_inject_with_authority(state, user, headers, payload, false).await
}

async fn aer_simulation_inject(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
    Json(payload): Json<AerInjectPayload>,
) -> Response {
    aer_inject_with_authority(state, user, headers, payload, true).await
}

async fn aer_inject_with_authority(
    state: Arc<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    payload: AerInjectPayload,
    simulation_ingress: bool,
) -> Response {
    if payload.network_id.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "network_id is required" })),
        )
            .into_response();
    }
    let authorization = if simulation_ingress {
        authorize_simulation_aer_input(&state, &user, &payload.network_id)
    } else {
        authorize_peripheral_aer_input(&state, &user, &headers, &payload.network_id)
    };
    if let Err(response) = authorization {
        return response;
    }
    if simulation_ingress {
        if let Err(message) = validate_simulation_aer_frame_metadata(
            payload.session_id.as_deref(),
            payload.step_index,
            payload.addr.is_some(),
            payload.node_id.is_some(),
        ) {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response();
        }
        // A mirrored LLM exchange has priority over embodied exploration:
        // the frame is not injected, and the robot is told when to retry.
        // 202 keeps older controllers, which treat any 2xx as admitted,
        // from backing off.
        // Gail may mirror through another gateway process (the control API),
        // so the state merges in any configured peers; see `mirror_peers`.
        let mirror = llm_mirror_status(&state, payload.network_id.trim()).await;
        if mirror.active {
            return (
                StatusCode::ACCEPTED,
                Json(json!({
                    "status": "deferred",
                    "reason": "llm_mirror_active",
                    "retry_after_ms": mirror.retry_after_ms,
                    "llm_mirror": mirror,
                })),
            )
                .into_response();
        }
    }
    let orchestrator_addr = match state.cluster_targets.resolve(payload.addr.as_deref()) {
        Ok(addr) => addr,
        Err(err) => return err.into_response(),
    };

    let target_addr = if payload.node_id.is_some() {
        match resolve_network_addr(
            orchestrator_addr.clone(),
            &payload.network_id,
            payload.node_id.clone(),
        )
        .await
        {
            Ok(addr) => addr,
            Err(err) => return err.into_response(),
        }
    } else {
        orchestrator_addr
    };

    // Sparse external sensory input must enter through the orchestrator's
    // placement-aware prepare/commit path. The HTTP route above has checked
    // either the workstation's active local session or the explicitly
    // allow-listed simulation service identity and exact brain grant.
    if payload.node_id.is_none()
        && payload
            .aer_payload_hex
            .as_ref()
            .is_none_or(|value| value.trim().is_empty())
        && payload.input_values.as_ref().is_none_or(Vec::is_empty)
        && payload.spike_indices.is_some()
    {
        let step_index = payload.step_index.unwrap_or(0);
        if step_index < 0 {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "step_index must be non-negative for external sensory input" })),
            )
                .into_response();
        }
        let session_id = match payload
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(session_id) if session_id.len() <= 128 => session_id.to_owned(),
            Some(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "session_id must be at most 128 bytes" })),
                )
                    .into_response();
            }
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "stable session_id is required for retry-safe external sensory input" })),
                )
                    .into_response();
            }
        };
        let mut client = match connect_cluster_client(target_addr.clone()).await {
            Ok(client) => client,
            Err(error) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": format!("connect failed: {error}") })),
                )
                    .into_response();
            }
        };
        let mut request = authenticated_grpc_request(SensoryInputFrame {
            schema_version: aarnn_rust::distributed::SENSORY_INPUT_FRAME_SCHEMA_VERSION,
            network_id: payload.network_id.clone(),
            source_node_id: String::new(),
            session_id,
            frame_sequence: step_index as u64,
            step_index,
            spikes: Vec::new(),
            active_spike_indices: payload.spike_indices.unwrap_or_default(),
            active_spike_indices_present: true,
        });
        request.set_timeout(Duration::from_secs(20));
        return match client.inject_external_sensory_frame(request).await {
            Ok(response)
                if response.get_ref().accepted
                    && response.get_ref().frame_sequence == step_index as u64 =>
            {
                (
                    StatusCode::OK,
                    Json(json!({
                        "accepted": 1,
                        "target": target_addr,
                        "network_id": payload.network_id,
                        "frame_sequence": step_index,
                        "mode": "placement-aware-sensory-ingress",
                    })),
                )
                    .into_response()
            }
            Ok(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "orchestrator returned a mismatched sensory-frame acknowledgement" })),
            )
                .into_response(),
            Err(error) => (
                grpc_status_to_http(&error),
                Json(json!({ "error": format!("sensory input admission failed: {error}") })),
            )
                .into_response(),
        };
    }

    let batch = match build_aer_batch(
        &target_addr,
        payload.network_id.clone(),
        payload.step_index.unwrap_or(0),
        payload.time_ms,
        payload.dt_ms,
        payload.aer_base.unwrap_or(0),
        payload.is_backward.unwrap_or(false),
        payload.aer_payload_hex,
        payload.spike_indices,
        payload.input_values,
        payload.spike_io,
    )
    .await
    {
        Ok(batch) => batch,
        Err(err) => return err.into_response(),
    };

    match send_aer_batches(target_addr.clone(), vec![batch]).await {
        Ok(accepted) => (
            StatusCode::OK,
            Json(json!({
                "accepted": accepted,
                "target": target_addr,
                "network_id": payload.network_id,
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

async fn aer_stream(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(query): Query<AerStreamQuery>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> impl IntoResponse {
    if state.auth.mode == AuthMode::None {
        return peripheral_failure(
            StatusCode::FORBIDDEN,
            "peripheral access is disabled when web authentication is set to none",
        );
    }
    if let Err(response) = peripheral_session_token(&headers) {
        return response;
    }
    let orchestrator_addr = match state.cluster_targets.resolve(query.addr.as_deref()) {
        Ok(addr) => addr,
        Err(err) => return err.into_response(),
    };

    let query_network_id = query
        .network_id
        .clone()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());

    // Authorise before reading the body: from the query when it names the
    // network, otherwise from the first frame (read up to
    // `AER_STREAM_PREAUTH_BYTES`). Every later frame must name the same
    // network, so one decision covers the stream.
    let mut authorised = false;
    if let Some(network_id) = query_network_id.as_deref() {
        if let Err(response) = authorize_peripheral_aer_input(&state, &user, &headers, network_id) {
            return response;
        }
        authorised = true;
    }
    // `DefaultBodyLimit` does not bound a streamed body; count it here.
    let body_limit = data_body_limit();
    let mut body_bytes = 0usize;

    let mut stream = body.into_data_stream();
    let mut buffer = Vec::<u8>::new();
    // Leading bytes of `buffer` already searched for a newline: each byte is
    // searched once, however long a frame is.
    let mut scanned = 0usize;
    let mut parsed_lines = 0usize;
    let mut queued = Vec::<SpikeBatch>::new();
    let mut stream_network_id = query_network_id.clone();

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("failed reading stream body: {}", e) })),
                )
                    .into_response();
            }
        };
        body_bytes = body_bytes.saturating_add(chunk.len());
        if body_bytes > body_limit {
            return payload_too_large(format!("AER stream body exceeds {body_limit} bytes"));
        }
        buffer.extend_from_slice(&chunk);

        while let Some(pos) = buffer[scanned..]
            .iter()
            .position(|b| *b == b'\n')
            .map(|offset| scanned + offset)
        {
            scanned = 0;
            let line_bytes: Vec<u8> = buffer.drain(..=pos).collect();
            let line = match std::str::from_utf8(&line_bytes) {
                Ok(s) => s.trim(),
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "stream line is not valid UTF-8" })),
                    )
                        .into_response();
                }
            };
            if line.is_empty() {
                continue;
            }
            parsed_lines += 1;
            let frame: AerStreamFrame = match serde_json::from_str(line) {
                Ok(f) => f,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": format!("invalid NDJSON frame on line {}: {}", parsed_lines, e) })),
                    )
                        .into_response()
                }
            };

            let frame_network_id = frame
                .network_id
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .or_else(|| query_network_id.clone())
                .unwrap_or_default();
            if frame_network_id.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("missing network_id on frame line {}", parsed_lines) })),
                )
                    .into_response();
            }
            if let Some(expected) = &stream_network_id {
                if frame_network_id != *expected {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": format!("frame line {} network_id '{}' differs from stream network_id '{}'", parsed_lines, frame_network_id, expected) })),
                    )
                        .into_response();
                }
            } else {
                stream_network_id = Some(frame_network_id.clone());
            }
            if frame.node_id.is_some() && frame.node_id != query.node_id {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("frame line {} node_id override is not supported for a single stream target", parsed_lines) })),
                )
                    .into_response();
            }
            if !authorised {
                if let Err(response) =
                    authorize_peripheral_aer_input(&state, &user, &headers, &frame_network_id)
                {
                    return response;
                }
                authorised = true;
            }
            let batch = match build_aer_batch(
                &orchestrator_addr,
                frame_network_id,
                frame.step_index.or(query.step_index).unwrap_or(0),
                frame.time_ms,
                frame.dt_ms,
                frame.aer_base.or(query.aer_base).unwrap_or(0),
                frame.is_backward.or(query.is_backward).unwrap_or(false),
                frame.aer_payload_hex,
                frame.spike_indices,
                frame.input_values,
                frame.spike_io,
            )
            .await
            {
                Ok(batch) => batch,
                Err(err) => return err.into_response(),
            };
            queued.push(batch);
        }
        scanned = buffer.len();
        if !authorised && buffer.len() > AER_STREAM_PREAUTH_BYTES {
            return payload_too_large(format!(
                "the first AER frame must fit in {AER_STREAM_PREAUTH_BYTES} bytes, or name network_id in the query"
            ));
        }
    }

    if !buffer.is_empty() {
        let line = match std::str::from_utf8(&buffer) {
            Ok(s) => s.trim(),
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "stream tail is not valid UTF-8" })),
                )
                    .into_response();
            }
        };
        if !line.is_empty() {
            parsed_lines += 1;
            let frame: AerStreamFrame = match serde_json::from_str(line) {
                Ok(f) => f,
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": format!("invalid NDJSON frame on final line {}: {}", parsed_lines, e) })),
                    )
                        .into_response()
                }
            };
            let frame_network_id = frame
                .network_id
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .or_else(|| query_network_id.clone())
                .unwrap_or_default();
            if frame_network_id.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("missing network_id on final line {}", parsed_lines) })),
                )
                    .into_response();
            }
            if let Some(expected) = &stream_network_id {
                if frame_network_id != *expected {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": format!("final line network_id '{}' differs from stream network_id '{}'", frame_network_id, expected) })),
                    )
                        .into_response();
                }
            } else {
                stream_network_id = Some(frame_network_id.clone());
            }
            if frame.node_id.is_some() && frame.node_id != query.node_id {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("final line node_id override is not supported for a single stream target") })),
                )
                    .into_response();
            }
            if !authorised {
                if let Err(response) =
                    authorize_peripheral_aer_input(&state, &user, &headers, &frame_network_id)
                {
                    return response;
                }
                authorised = true;
            }
            let batch = match build_aer_batch(
                &orchestrator_addr,
                frame_network_id,
                frame.step_index.or(query.step_index).unwrap_or(0),
                frame.time_ms,
                frame.dt_ms,
                frame.aer_base.or(query.aer_base).unwrap_or(0),
                frame.is_backward.or(query.is_backward).unwrap_or(false),
                frame.aer_payload_hex,
                frame.spike_indices,
                frame.input_values,
                frame.spike_io,
            )
            .await
            {
                Ok(batch) => batch,
                Err(err) => return err.into_response(),
            };
            queued.push(batch);
        }
    }

    if queued.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "stream did not contain any AER frames" })),
        )
            .into_response();
    }

    let resolved_network_id = match stream_network_id {
        Some(id) => id,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "missing network_id (query or per-frame)" })),
            )
                .into_response();
        }
    };

    // Authorised above, before the first batch was built: every frame
    // names `resolved_network_id`.
    debug_assert!(authorised);

    let target_addr = if query.node_id.is_some() {
        match resolve_network_addr(
            orchestrator_addr.clone(),
            &resolved_network_id,
            query.node_id.clone(),
        )
        .await
        {
            Ok(addr) => addr,
            Err(err) => return err.into_response(),
        }
    } else {
        orchestrator_addr
    };

    match send_aer_batches(target_addr.clone(), queued).await {
        Ok(accepted) => (
            StatusCode::OK,
            Json(json!({
                "accepted": accepted,
                "frames": parsed_lines,
                "target": target_addr,
                "network_id": resolved_network_id,
                "mode": "ndjson-stream",
            })),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

async fn resolve_network_addrs(
    orchestrator_addr: String,
    network_id: &str,
    node_id: Option<String>,
) -> Result<Vec<String>, ApiError> {
    let mut client = connect_cluster_client(orchestrator_addr.clone())
        .await
        .map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("connect failed: {}", e) })),
            )
        })?;

    let status = client
        .get_system_status(authenticated_grpc_request(StatusRequest {}))
        .await
        .map_err(|e| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": format!("status failed: {}", e) })),
            )
        })?
        .into_inner();

    let normalize_addr = |addr: &str| -> String {
        if addr.starts_with("http://") || addr.starts_with("https://") {
            addr.to_string()
        } else {
            format!("http://{}", addr)
        }
    };

    let mut candidates: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_candidate = |addr: String| {
        let normalized = normalize_addr(&addr);
        if seen.insert(normalized.clone()) {
            candidates.push(normalized);
        }
    };

    // Honor an explicitly selected node first (if it currently advertises the network).
    if let Some(req_node_id) = node_id {
        if let Some(node) = status.nodes.iter().find(|n| {
            n.node_id == req_node_id && n.active_networks.iter().any(|id| id == network_id)
        }) {
            push_candidate(node.address.clone());
        }
    }

    // Prefer the node that currently reports the largest shard for this network.
    if let Some(net) = status.networks.iter().find(|n| n.network_id == network_id) {
        let mut ranked = net
            .distribution
            .iter()
            .map(|(nid, range)| {
                let covered_layers = range.layers.len();
                let covered_neurons = range
                    .layer_neuron_counts
                    .values()
                    .copied()
                    .map(u64::from)
                    .sum::<u64>();
                (covered_layers, covered_neurons, nid.clone())
            })
            .collect::<Vec<_>>();

        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        for (_, _, nid) in ranked {
            if let Some(node) = status
                .nodes
                .iter()
                .find(|n| n.node_id == nid && n.active_networks.iter().any(|id| id == network_id))
            {
                push_candidate(node.address.clone());
            }
        }
    }

    // Fall back to the most capable currently-active node.
    let mut active_nodes = status
        .nodes
        .iter()
        .filter(|n| n.active_networks.iter().any(|id| id == network_id))
        .collect::<Vec<_>>();
    active_nodes.sort_by(|a, b| {
        let a_neurons = a.resources.as_ref().map(|r| r.num_neurons).unwrap_or(0);
        let b_neurons = b.resources.as_ref().map(|r| r.num_neurons).unwrap_or(0);
        let a_capacity = a
            .resources
            .as_ref()
            .map(|r| r.capacity_score)
            .unwrap_or(0.0);
        let b_capacity = b
            .resources
            .as_ref()
            .map(|r| r.capacity_score)
            .unwrap_or(0.0);

        b_neurons
            .cmp(&a_neurons)
            .then_with(|| {
                b_capacity
                    .partial_cmp(&a_capacity)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    for node in active_nodes {
        push_candidate(node.address.clone());
    }

    push_candidate(orchestrator_addr);

    if candidates.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "no available node address for requested network" })),
        ));
    }
    Ok(candidates)
}

async fn resolve_network_addr(
    orchestrator_addr: String,
    network_id: &str,
    node_id: Option<String>,
) -> Result<String, ApiError> {
    let targets = resolve_network_addrs(orchestrator_addr, network_id, node_id).await?;
    match targets.first() {
        Some(addr) => Ok(addr.clone()),
        None => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "no candidate target address resolved" })),
        )),
    }
}

fn network_sensory_owner_index(candidates: &[(String, NetworkActivityResponse)]) -> Option<usize> {
    candidates
        .iter()
        .position(|(_, response)| response.sensory_stage_assigned)
}

/// Explain a missing output owner. Workers that disagree on the output-source
/// layer have diverged from the shared placement topology, and retrying will
/// not help, so name each worker's view.
fn no_output_owner_error(candidates: &[(String, NetworkActivityResponse)]) -> String {
    let first = candidates
        .first()
        .map(|(_, response)| response.output_source_layer)
        .unwrap_or_default();
    if candidates
        .iter()
        .all(|(_, response)| response.output_source_layer == first)
    {
        return format!(
            "no available active worker owns output-source layer {first}; retry activity later"
        );
    }
    let views = candidates
        .iter()
        .map(|(addr, response)| format!("{addr}={}", response.output_source_layer))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "no available active worker owns the output stage; workers disagree on the output-source layer ({views}), so their topologies have diverged from the placement"
    )
}

fn network_activity_candidate_index(
    candidates: &[(String, NetworkActivityResponse)],
    require_output_owner: bool,
) -> Option<usize> {
    if require_output_owner {
        candidates
            .iter()
            .position(|(_, response)| response.output_stage_assigned)
    } else if candidates.is_empty() {
        None
    } else {
        Some(0)
    }
}

/// Cache of `/api/activity` candidate workers, keyed by orchestrator,
/// network and requested node.
type ActivityTargetsCache = SingleFlightCache<(String, String, Option<String>), Arc<Vec<String>>>;

/// How long `/api/activity` reuses the candidate workers it resolved from the
/// orchestrator. Answering `GetSystemStatus` took the production
/// orchestrator 1.8-3.9 s (it re-reads every network's stored snapshot),
/// and the robot and browsers poll activity continuously. Ownership is still
/// checked on every read, and a scan that finds no output owner drops the
/// entry, so a stale list can at worst miss a newly joined worker for this
/// long.
const ACTIVITY_TARGETS_TTL: Duration = Duration::from_secs(10);
const ACTIVITY_TARGETS_MAX_ENTRIES: usize = 256;
/// Candidate workers `/api/activity` reads at once. Stage owners rank first
/// among the candidates; on the production shared network (input, middle
/// and output stages on three workers) a scan makes the same three reads as
/// the former one-at-a-time loop, now overlapped.
const ACTIVITY_SCAN_CONCURRENCY: usize = 3;
/// Bound on one candidate read, connection included: connecting to an
/// unreachable worker had no timeout of its own.
const ACTIVITY_CANDIDATE_TIMEOUT: Duration = Duration::from_millis(2_500);

/// Reads one candidate worker's view of `network_id`.
async fn fetch_candidate_activity(
    target_addr: String,
    network_id: String,
) -> Result<NetworkActivityResponse, String> {
    let read = async {
        let mut client = connect_cluster_client(target_addr.clone())
            .await
            .map_err(|e| format!("connect failed via {}: {}", target_addr, e))?;
        let mut request = authenticated_grpc_request(NetworkActivityRequest { network_id });
        request.set_timeout(Duration::from_secs(2));
        client
            .get_network_activity(request)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|e| format!("activity failed via {}: {}", target_addr, e))
    };
    tokio::time::timeout(ACTIVITY_CANDIDATE_TIMEOUT, read)
        .await
        .unwrap_or_else(|_| Err(format!("activity timed out via {}", target_addr)))
}

/// Reads candidate workers in order, up to `concurrency` at a time, until an
/// output owner (when required) and a sensory owner have answered; reads
/// still pending then are dropped. Answers are taken in candidate order, so
/// the owner chosen is the first in that order, exactly as the former
/// one-at-a-time scan chose it, but the reads overlap instead of adding up.
/// Returns the answers so far and the last error seen.
async fn scan_activity_candidates<F, Fut>(
    targets: &[String],
    require_output_owner: bool,
    concurrency: usize,
    fetch: F,
) -> (Vec<(String, NetworkActivityResponse)>, Option<String>)
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<NetworkActivityResponse, String>>,
{
    let mut reads = futures_util::stream::iter(targets.iter().cloned())
        .map(|target| {
            let read = fetch(target.clone());
            async move { (target, read.await) }
        })
        .buffered(concurrency.max(1));
    let mut candidates = Vec::new();
    let mut last_error = None;
    while let Some((target, result)) = reads.next().await {
        match result {
            Ok(response) => {
                candidates.push((target, response));
                if network_activity_candidate_index(&candidates, require_output_owner).is_some()
                    && network_sensory_owner_index(&candidates).is_some()
                {
                    break;
                }
            }
            Err(error) => last_error = Some(error),
        }
    }
    (candidates, last_error)
}

#[cfg(test)]
#[path = "web_ui/router_access_tests.rs"]
mod router_access_tests;

#[cfg(test)]
#[path = "../test_tokens.rs"]
mod test_tokens;

#[cfg(test)]
mod tests {
    use super::*;
    use aarnn_rust::distributed::proto::SpikeIndices;

    /// A peer that accepts TCP but never answers (a hung orchestrator) must
    /// fail the call within the request bound instead of holding the HTTP
    /// handler forever.
    #[tokio::test]
    async fn cluster_calls_to_a_silent_peer_time_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });

        let started = std::time::Instant::now();
        let call = async {
            let endpoint = cluster_grpc_endpoint(&addr, Some(Duration::from_millis(200)))?;
            let mut client = connect_cluster_endpoint(endpoint).await?;
            client
                .get_system_status(authenticated_grpc_request(StatusRequest {}))
                .await
                .map(|_| ())
                .map_err(|status| status.to_string())
        };
        let result = tokio::time::timeout(Duration::from_secs(30), call)
            .await
            .expect("a silent peer must not hang the cluster client");
        assert!(result.is_err(), "a silent peer cannot answer");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "bounded by the connect and request timeouts, took {:?}",
            started.elapsed()
        );
        silent.abort();
    }

    #[test]
    fn central_auth_outage_is_retryable_and_not_reported_as_bad_credentials() {
        let response = central_auth_unavailable_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("5")
        );
    }

    #[test]
    fn peripheral_session_token_headers_are_supported_for_cors_clients() {
        let mut headers = HeaderMap::new();
        apply_cors_headers(&mut headers, "https://workstation.example");
        let allowed_headers = headers
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|value| value.to_str().ok())
            .expect("allow headers");
        assert!(allowed_headers.contains("X-AARNN-Peripheral-Session"));
        let allowed_methods = headers
            .get(header::ACCESS_CONTROL_ALLOW_METHODS)
            .and_then(|value| value.to_str().ok())
            .expect("allow methods");
        assert!(allowed_methods.contains("DELETE"));
    }

    #[test]
    fn activity_selection_uses_the_output_layer_owner_not_the_largest_shard() {
        let candidates = vec![
            (
                "largest-shard".to_owned(),
                NetworkActivityResponse {
                    output_source_layer: 3,
                    output_stage_assigned: false,
                    ..NetworkActivityResponse::default()
                },
            ),
            (
                "output-owner".to_owned(),
                NetworkActivityResponse {
                    output_source_layer: 3,
                    output_stage_assigned: true,
                    ..NetworkActivityResponse::default()
                },
            ),
        ];

        assert_eq!(network_activity_candidate_index(&candidates, true), Some(1));
        assert_eq!(
            network_activity_candidate_index(&candidates, false),
            Some(0)
        );
    }

    #[tokio::test]
    async fn output_owner_scan_overlaps_reads_but_keeps_candidate_order() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        let owner = |sim_step| {
            Some(NetworkActivityResponse {
                output_stage_assigned: true,
                sim_step,
                ..NetworkActivityResponse::default()
            })
        };
        // The later candidate answers first, but the earlier owner wins, as
        // it did when candidates were read one at a time.
        let answers = [(40, None), (40, owner(1)), (5, owner(2)), (5, owner(3))];
        let in_flight = AtomicUsize::new(0);
        let most_in_flight = AtomicUsize::new(0);
        let found = scan_output_owner(vec![0usize, 1, 2, 3], 3, |index| {
            let (delay_ms, answer) = answers[index].clone();
            let (in_flight, most_in_flight) = (&in_flight, &most_in_flight);
            async move {
                let now = in_flight.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                most_in_flight.fetch_max(now, AtomicOrdering::SeqCst);
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                in_flight.fetch_sub(1, AtomicOrdering::SeqCst);
                answer
            }
        })
        .await;
        assert_eq!(
            found.map(|(index, activity)| (index, activity.sim_step)),
            Some((1, 1))
        );
        assert_eq!(
            most_in_flight.load(AtomicOrdering::SeqCst),
            3,
            "reads overlap, up to the concurrency bound"
        );

        let none = scan_output_owner(vec![0usize, 1], 3, |_| async { None }).await;
        assert!(none.is_none(), "no owner among the candidates");
    }

    #[test]
    fn activity_selection_fails_closed_without_an_active_output_owner() {
        let candidates = vec![(
            "hidden-shard".to_owned(),
            NetworkActivityResponse {
                output_source_layer: 2,
                output_stage_assigned: false,
                ..NetworkActivityResponse::default()
            },
        )];

        assert_eq!(network_activity_candidate_index(&candidates, true), None);
        assert!(no_output_owner_error(&candidates).contains("output-source layer 2; retry"));
    }

    #[test]
    fn missing_output_owner_names_diverged_worker_topologies() {
        let response = |output_source_layer| NetworkActivityResponse {
            output_source_layer,
            ..NetworkActivityResponse::default()
        };
        let candidates = vec![
            ("http://cpu-a".to_owned(), response(2)),
            ("http://gpu-b".to_owned(), response(3)),
        ];

        let error = no_output_owner_error(&candidates);
        assert!(error.contains("disagree"), "{error}");
        assert!(error.contains("http://cpu-a=2, http://gpu-b=3"), "{error}");
    }

    #[test]
    fn activity_selection_keeps_sensory_and_output_owners_distinct() {
        let candidates = vec![
            (
                "output-owner".to_owned(),
                NetworkActivityResponse {
                    output_stage_assigned: true,
                    ..NetworkActivityResponse::default()
                },
            ),
            (
                "sensory-owner".to_owned(),
                NetworkActivityResponse {
                    sensory_stage_assigned: true,
                    sensory_history: vec![SpikeIndices {
                        indices: vec![2],
                        ..SpikeIndices::default()
                    }],
                    ..NetworkActivityResponse::default()
                },
            ),
        ];
        assert_eq!(network_activity_candidate_index(&candidates, true), Some(0));
        assert_eq!(network_sensory_owner_index(&candidates), Some(1));
        assert_eq!(
            candidates[network_sensory_owner_index(&candidates).unwrap()]
                .1
                .sensory_history[0]
                .indices,
            vec![2]
        );
    }

    #[test]
    fn peripheral_input_grant_configuration_is_explicit_and_brain_scoped() {
        let grants =
            parse_peripheral_input_grants_json(r#"[{"principal":"alice","brain_id":"brain-a"}]"#)
                .expect("valid deployment grant list");
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0], ("alice".to_owned(), "brain-a".to_owned()));
        assert!(
            parse_peripheral_input_grants_json(
                r#"[{"principal":"alice","brain_id":"brain-a","all_brains":true}]"#
            )
            .is_err()
        );
        assert!(
            parse_peripheral_input_grants_json(r#"[{"principal":"alice","brain_id":" "}]"#)
                .is_err()
        );
    }

    #[test]
    fn configured_peripheral_input_grants_work_without_management_state_and_stay_scoped() {
        let grants =
            parse_peripheral_input_grants_json(r#"[{"principal":"webots","brain_id":"brain-a"}]"#)
                .expect("valid deployment grant list")
                .into_iter()
                .collect::<HashSet<_>>();
        assert!(has_configured_peripheral_input_grant(
            &grants, "webots", "brain-a"
        ));
        assert!(!has_configured_peripheral_input_grant(
            &grants, "webots", "brain-b"
        ));
        assert!(!has_configured_peripheral_input_grant(
            &grants,
            "another-service",
            "brain-a"
        ));
    }

    #[test]
    fn simulation_ingress_allowlist_accepts_only_bounded_service_principals() {
        let principals =
            parse_simulation_ingress_principals("webots, batch-sim, webots").expect("allow-list");
        assert_eq!(principals.len(), 2);
        assert!(principals.contains("webots"));
        assert!(principals.contains("batch-sim"));
        assert!(parse_simulation_ingress_principals(&"x".repeat(257)).is_err());
        let too_many = (0..65)
            .map(|index| format!("sim-{index}"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_simulation_ingress_principals(&too_many).is_err());
    }

    #[test]
    fn simulation_ingress_requires_an_allowlisted_service_account() {
        let principals = HashSet::from(["webots".to_owned()]);
        let mut user = AuthUser::default();
        user.username = "webots".to_owned();
        user.role = "service_account".to_owned();
        assert!(is_simulation_ingress_principal(&user, &principals));

        user.role = "user".to_owned();
        assert!(!is_simulation_ingress_principal(&user, &principals));
        user.role = "service_account".to_owned();
        user.username = "another-service".to_owned();
        assert!(!is_simulation_ingress_principal(&user, &principals));
        assert!(!is_simulation_ingress_principal(&user, &HashSet::new()));
    }

    #[test]
    fn simulation_ingress_authorization_fails_closed() {
        assert_eq!(
            simulation_aer_input_denial(AuthMode::None, true, true),
            Some("simulation ingress is disabled when web authentication is set to none")
        );
        assert_eq!(
            simulation_aer_input_denial(AuthMode::Oidc, false, true),
            Some("an allow-listed simulation service identity is required")
        );
        assert_eq!(
            simulation_aer_input_denial(AuthMode::Local, true, false),
            Some("the simulation service has no exact input grant for this brain")
        );
        assert_eq!(
            simulation_aer_input_denial(AuthMode::Oidc, true, true),
            None
        );
        assert_eq!(
            simulation_aer_input_denial(AuthMode::Local, true, true),
            None
        );
    }

    #[test]
    fn simulation_ingress_requires_stable_identity_and_shared_world_step() {
        assert!(
            validate_simulation_aer_frame_metadata(Some("webots-robot-0"), Some(42), false, false)
                .is_ok()
        );
        assert_eq!(
            validate_simulation_aer_frame_metadata(None, Some(42), false, false),
            Err("stable producer session_id is required for simulation ingress")
        );
        assert_eq!(
            validate_simulation_aer_frame_metadata(Some("  "), Some(42), false, false),
            Err("stable producer session_id is required for simulation ingress")
        );
        assert_eq!(
            validate_simulation_aer_frame_metadata(Some(&"x".repeat(129)), Some(42), false, false),
            Err("simulation producer session_id must be at most 128 bytes")
        );
        assert_eq!(
            validate_simulation_aer_frame_metadata(Some("webots-robot-0"), None, false, false),
            Err("shared-world step_index is required for simulation ingress")
        );
        assert_eq!(
            validate_simulation_aer_frame_metadata(Some("webots-robot-0"), Some(-1), false, false),
            Err("simulation step_index must be non-negative")
        );
        assert_eq!(
            validate_simulation_aer_frame_metadata(Some("webots-robot-0"), Some(42), true, false),
            Err("simulation ingress does not accept target address or node overrides")
        );
        assert_eq!(
            validate_simulation_aer_frame_metadata(Some("webots-robot-0"), Some(42), false, true),
            Err("simulation ingress does not accept target address or node overrides")
        );
    }

    #[test]
    fn remote_grpc_requests_carry_bearer_credentials() {
        let mut request = Request::new(StatusRequest {});
        attach_grpc_bearer(&mut request, "remote-token");
        assert_eq!(
            request
                .metadata()
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer remote-token")
        );
    }

    #[test]
    fn session_cookie_security_is_explicitly_configurable() {
        let secure = session_cookie("session-id", 60, true);
        assert_eq!(secure.http_only(), Some(true));
        assert_eq!(secure.secure(), Some(true));
        assert_eq!(
            secure.same_site(),
            Some(axum_extra::extract::cookie::SameSite::Lax)
        );

        let local_http = session_cookie("session-id", 60, false);
        assert_eq!(local_http.secure(), Some(false));
    }

    #[test]
    fn local_auth_environment_fills_missing_cli_credentials_only() {
        let mut args = Args::parse_from(["web_ui"]);
        apply_local_auth_overrides(
            &mut args,
            Some("env-user".to_string()),
            Some("env-pass".to_string()),
        );
        assert_eq!(args.local_user.as_deref(), Some("env-user"));
        assert_eq!(args.local_pass.as_deref(), Some("env-pass"));

        let mut args = Args::parse_from([
            "web_ui",
            "--local-user",
            "cli-user",
            "--local-pass",
            "cli-pass",
        ]);
        apply_local_auth_overrides(
            &mut args,
            Some("env-user".to_string()),
            Some("env-pass".to_string()),
        );
        assert_eq!(args.local_user.as_deref(), Some("cli-user"));
        assert_eq!(args.local_pass.as_deref(), Some("cli-pass"));
    }

    #[test]
    fn api_access_requirement_maps_runtime_routes() {
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/neuro/library"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/neuro/simulate"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/neuro/library/upload"),
            Some(AccessRequirement::aarnn_control())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/tokens"),
            Some(AccessRequirement::aarnn_request())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/runtime/status"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/runtime/resources"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/status"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/snapshot"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/activity"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/control_network"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/management/status"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/management/operations"),
            Some(AccessRequirement::aarnn_control())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/management/migrations"),
            Some(AccessRequirement::aarnn_control())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/management/migrations/cancel"),
            Some(AccessRequirement::aarnn_control())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/management/migrations/1"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/operations/1"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/runtime/workspaces"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/llm/mirror"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/aer/infer"),
            Some(AccessRequirement::aarnn_use())
        );
        let simulation_requirement =
            api_access_requirement(&Method::POST, "/api/simulation/aer/inject");
        assert_eq!(simulation_requirement, Some(AccessRequirement::aarnn_use()));
        assert!(
            !AuthUser::default()
                .can_access(simulation_requirement.expect("simulation ingress access requirement"))
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/peripheral/sessions"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/peripheral/sessions"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::DELETE, "/api/peripheral/sessions"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::DELETE, "/api/runtime/workspaces/demo"),
            Some(AccessRequirement::aarnn_control())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/runtime/workspaces/demo/aer/inject"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/runtime/workspaces/demo/aer/output"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(
                &Method::GET,
                "/api/runtime/workspaces/demo/peripheral-grants"
            ),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(
                &Method::POST,
                "/api/runtime/workspaces/demo/peripheral-grants"
            ),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(
                &Method::DELETE,
                "/api/runtime/workspaces/demo/peripheral-grants/svc_robot"
            ),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/runtime/tenancy"),
            Some(AccessRequirement::aarnn_request())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/runtime/workspaces/demo/snapshot"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/runtime/workspaces/demo/topology"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/fpv/jobs"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::GET, "/api/fpv/jobs/fpv-1/video"),
            Some(AccessRequirement::aarnn_observe())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/fpv/jobs"),
            Some(AccessRequirement::aarnn_use())
        );
        assert_eq!(
            api_access_requirement(&Method::POST, "/api/fpv/jobs/fpv-1/cancel"),
            Some(AccessRequirement::aarnn_use())
        );
    }

    #[test]
    fn api_access_requirement_allows_public_routes() {
        assert!(is_public_api_path("/api/openapi.json"));
        assert_eq!(api_access_requirement(&Method::POST, "/api/logout"), None);
        assert_eq!(api_access_requirement(&Method::GET, "/api/me"), None);
    }

    #[test]
    fn runtime_resource_sample_reads_cgroup_v2_and_process_rss() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "aarnn-resource-sample-{}-{unique}",
            std::process::id()
        ));
        let cgroup = root.join("cgroup");
        let proc_status = root.join("proc-status");
        std::fs::create_dir_all(&cgroup).expect("create temporary cgroup fixture");
        std::fs::write(cgroup.join("memory.current"), "4096\n").expect("write current");
        std::fs::write(cgroup.join("memory.peak"), "8192\n").expect("write peak");
        std::fs::write(cgroup.join("memory.max"), "16384\n").expect("write limit");
        std::fs::write(
            cgroup.join("memory.events"),
            "low 0\nhigh 1\nmax 2\noom 3\noom_kill 1\n",
        )
        .expect("write events");
        std::fs::write(&proc_status, "Name:\tweb_ui\nVmRSS:\t1234 kB\n")
            .expect("write process status");

        let sample = runtime_resource_sample(&cgroup, &proc_status, 42);

        assert_eq!(sample.observed_at_unix_ms, 42);
        assert_eq!(sample.cgroup_version, Some(2));
        assert_eq!(sample.process_rss_bytes, Some(1_263_616));
        assert_eq!(sample.cgroup_memory_current_bytes, Some(4096));
        assert_eq!(sample.cgroup_memory_peak_bytes, Some(8192));
        assert_eq!(sample.cgroup_memory_limit_bytes, Some(16384));
        assert_eq!(sample.cgroup_oom_count, Some(3));
        assert_eq!(sample.cgroup_oom_kill_count, Some(1));
        assert_eq!(sample.cgroup_memory_fail_count, None);

        std::fs::remove_dir_all(root).expect("remove temporary cgroup fixture");
    }

    #[test]
    fn runtime_resource_sample_reads_cgroup_v1_and_unlimited_limit() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "aarnn-resource-sample-v1-{}-{unique}",
            std::process::id()
        ));
        let cgroup = root.join("cgroup");
        let memory = cgroup.join("memory");
        let proc_status = root.join("proc-status");
        std::fs::create_dir_all(&memory).expect("create temporary cgroup fixture");
        std::fs::write(memory.join("memory.usage_in_bytes"), "4096\n").expect("write current");
        std::fs::write(memory.join("memory.max_usage_in_bytes"), "8192\n").expect("write peak");
        std::fs::write(
            memory.join("memory.limit_in_bytes"),
            "9223372036854771712\n",
        )
        .expect("write unlimited limit");
        std::fs::write(memory.join("memory.failcnt"), "2\n").expect("write fail count");
        std::fs::write(&proc_status, "VmRSS:\t2 kB\n").expect("write process status");

        let sample = runtime_resource_sample(&cgroup, &proc_status, 43);

        assert_eq!(sample.cgroup_version, Some(1));
        assert_eq!(sample.process_rss_bytes, Some(2048));
        assert_eq!(sample.cgroup_memory_current_bytes, Some(4096));
        assert_eq!(sample.cgroup_memory_peak_bytes, Some(8192));
        assert_eq!(sample.cgroup_memory_limit_bytes, None);
        assert_eq!(sample.cgroup_memory_fail_count, Some(2));
        assert_eq!(sample.cgroup_oom_count, None);
        assert_eq!(sample.cgroup_oom_kill_count, None);

        std::fs::remove_dir_all(root).expect("remove temporary cgroup fixture");
    }

    #[test]
    fn workspace_control_requirement_escalates_destructive_actions() {
        assert_eq!(
            workspace_control_requirement(WorkspaceControlAction::Start),
            AccessRequirement::aarnn_use()
        );
        assert_eq!(
            workspace_control_requirement(WorkspaceControlAction::Repeat),
            AccessRequirement::aarnn_use()
        );
        assert_eq!(
            workspace_control_requirement(WorkspaceControlAction::Stop),
            AccessRequirement::aarnn_control()
        );
        assert_eq!(
            workspace_control_requirement(WorkspaceControlAction::Reset),
            AccessRequirement::aarnn_control()
        );
        assert_eq!(
            workspace_control_requirement(WorkspaceControlAction::New),
            AccessRequirement::aarnn_control()
        );
    }

    #[test]
    fn runtime_workspace_scope_includes_system_for_admins() {
        let user = AuthUser {
            username: "alice".to_string(),
            is_admin: true,
            ..AuthUser::default()
        };
        assert_eq!(
            runtime_workspace_scope_owners(&user),
            vec!["alice".to_string(), "system".to_string()]
        );
    }

    #[test]
    fn runtime_workspace_owner_resolution_allows_admin_system_access() {
        let user = AuthUser {
            username: "alice".to_string(),
            is_admin: true,
            ..AuthUser::default()
        };
        assert_eq!(
            resolve_runtime_workspace_owner(&user, Some("system")).unwrap(),
            "system"
        );
        assert_eq!(
            resolve_runtime_workspace_owner(&user, Some("alice")).unwrap(),
            "alice"
        );
    }

    #[test]
    fn runtime_workspace_owner_resolution_rejects_non_admin_system_access() {
        let user = AuthUser {
            username: "alice".to_string(),
            is_admin: false,
            ..AuthUser::default()
        };
        let response = resolve_runtime_workspace_owner(&user, Some("system")).unwrap_err();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn apply_workspace_distribution_metadata_populates_count_and_ids() {
        let mut workspaces = vec![
            WorkspaceSummary {
                workspace_id: "neuralmimicry-shared-snn".to_string(),
                network_id: "neuralmimicry-shared-snn".to_string(),
                ..WorkspaceSummary::default()
            },
            WorkspaceSummary {
                workspace_id: "celegans-lab".to_string(),
                network_id: "celegans-lab".to_string(),
                ..WorkspaceSummary::default()
            },
        ];
        let distribution = HashMap::from([
            (
                "neuralmimicry-shared-snn".to_string(),
                vec![
                    WorkspaceDistributionEntry {
                        node_id: "tenant-aarnn_103".to_string(),
                        ..WorkspaceDistributionEntry::default()
                    },
                    WorkspaceDistributionEntry {
                        node_id: "tenant-aarnn_286".to_string(),
                        ..WorkspaceDistributionEntry::default()
                    },
                ],
            ),
            (
                "tenant-aarnn".to_string(),
                vec![WorkspaceDistributionEntry {
                    node_id: "tenant-aarnn_103".to_string(),
                    ..WorkspaceDistributionEntry::default()
                }],
            ),
        ]);

        apply_workspace_distribution_metadata(&mut workspaces, &distribution);

        assert_eq!(workspaces[0].distributed_node_count, 2);
        assert_eq!(
            workspaces[0].distributed_node_ids,
            vec![
                "tenant-aarnn_103".to_string(),
                "tenant-aarnn_286".to_string()
            ]
        );
        assert_eq!(workspaces[1].distributed_node_count, 0);
        assert!(workspaces[1].distributed_node_ids.is_empty());
    }

    #[test]
    fn autoscaler_distribution_fallback_populates_running_workspace_when_missing() {
        let mut workspaces = vec![
            WorkspaceSummary {
                workspace_id: "neuralmimicry-shared-snn".to_string(),
                network_id: "neuralmimicry-shared-snn".to_string(),
                running: true,
                ..WorkspaceSummary::default()
            },
            WorkspaceSummary {
                workspace_id: "celegans-lab".to_string(),
                network_id: "celegans-lab".to_string(),
                running: false,
                ..WorkspaceSummary::default()
            },
        ];
        let autoscaler = AutoscalerReport {
            enabled: true,
            cluster_nodes: Some(3),
            active_remote_nodes: 2,
            active_remote_host_ids: vec!["192.0.2.61".to_string(), "192.0.2.60".to_string()],
            ..AutoscalerReport::default()
        };

        apply_workspace_distribution_autoscaler_fallback(&mut workspaces, &autoscaler);

        assert_eq!(workspaces[0].distributed_node_count, 3);
        assert_eq!(
            workspaces[0].distributed_node_ids,
            vec![
                "local".to_string(),
                "192.0.2.60".to_string(),
                "192.0.2.61".to_string()
            ]
        );
        assert_eq!(workspaces[1].distributed_node_count, 0);
        assert!(workspaces[1].distributed_node_ids.is_empty());
    }

    #[test]
    fn autoscaler_distribution_fallback_does_not_override_existing_distribution() {
        let mut workspaces = vec![WorkspaceSummary {
            workspace_id: "neuralmimicry-shared-snn".to_string(),
            network_id: "neuralmimicry-shared-snn".to_string(),
            running: true,
            distributed_node_count: 2,
            distributed_node_ids: vec![
                "tenant-aarnn_103".to_string(),
                "tenant-aarnn_286".to_string(),
            ],
            ..WorkspaceSummary::default()
        }];
        let autoscaler = AutoscalerReport {
            enabled: true,
            cluster_nodes: Some(3),
            active_remote_nodes: 2,
            active_remote_host_ids: vec!["192.0.2.60".to_string(), "192.0.2.61".to_string()],
            ..AutoscalerReport::default()
        };

        apply_workspace_distribution_autoscaler_fallback(&mut workspaces, &autoscaler);

        assert_eq!(workspaces[0].distributed_node_count, 2);
        assert_eq!(
            workspaces[0].distributed_node_ids,
            vec![
                "tenant-aarnn_103".to_string(),
                "tenant-aarnn_286".to_string()
            ]
        );
    }

    #[test]
    fn llm_mirror_candidate_decodes_actual_network_output() {
        let stimulation = LlmMirrorStimulusResponse {
            attempted: true,
            accepted_batches: 1,
            target: Some("node".to_string()),
            network_id: Some("network".to_string()),
            error: None,
            output_step_index: Some(42),
            output_spike_indices: vec![1, 4],
            output_aer_payload_hex: Some("41455231".to_string()),
            output_window: None,
        };
        let vocab = DynamicOutputDecoder {
            mappings: HashMap::from([
                (
                    1,
                    DecoderEntry {
                        text: "risk".to_string(),
                        observations: 20,
                    },
                ),
                (
                    4,
                    DecoderEntry {
                        text: "hold".to_string(),
                        observations: 20,
                    },
                ),
            ]),
            ..DynamicOutputDecoder::default()
        };
        let candidate =
            build_llm_mirror_candidate(&LlmMirrorDirection::Output, true, &stimulation, &vocab)
                .expect("candidate");
        assert!(candidate.usable);
        assert_eq!(candidate.reply_text.as_deref(), Some("risk hold"));
        assert_eq!(candidate.source.as_deref(), Some("network_output_decoder"));
        assert_eq!(candidate.output_spike_indices, vec![1, 4]);
        assert!(candidate.confidence.unwrap_or_default() >= 0.98);
    }

    /// An owner read at `sim_step` whose newest-first history holds `frames`
    /// (index 0 is `sim_step`).
    fn owner_read(sim_step: u64, frames: &[&[u32]]) -> NetworkActivityResponse {
        NetworkActivityResponse {
            network_id: "network".to_string(),
            output_stage_assigned: true,
            output: Some(SpikeIndices::default()),
            sim_step,
            output_history: frames
                .iter()
                .map(|indices| SpikeIndices {
                    indices: indices.to_vec(),
                    ..SpikeIndices::default()
                })
                .collect(),
            ..NetworkActivityResponse::default()
        }
    }

    #[test]
    fn response_window_collects_every_output_frame_after_the_injection() {
        let mut window = ResponseWindow::new(10, 6);
        // First read: steps 13..=11 (history reaches back past the injection
        // at step 10, whose spike [9] is not part of the response).
        window.observe(&owner_read(13, &[&[], &[7, 2], &[], &[9]]));
        assert!(!window.complete());
        // Second read: steps 18..=14; step 17 is past the window's last step 16.
        window.observe(&owner_read(18, &[&[], &[5], &[2, 3], &[], &[], &[]]));
        assert!(window.complete());

        assert_eq!(window.first_output_step(), Some(12));
        // Each neuron once, in the order it first fired.
        assert_eq!(window.spike_indices(), vec![2, 7, 3]);
        let summary = window.summary();
        assert_eq!(
            summary.frames,
            vec![
                OutputFrame {
                    step: 12,
                    indices: vec![7, 2],
                },
                OutputFrame {
                    step: 16,
                    indices: vec![2, 3],
                },
            ]
        );
        assert_eq!((summary.observed_steps, summary.steps), (6, 6));
        assert_eq!(summary.missed_steps, 0);
        assert!(window.aer_payload().is_some());
    }

    #[test]
    fn response_window_keeps_reading_through_empty_steps() {
        let mut window = ResponseWindow::new(100, 32);
        // Sparse output: the window is not answered by the first empty frames.
        for step in 101..=131 {
            window.observe(&owner_read(step, &[&[]]));
            assert!(!window.complete());
        }
        window.observe(&owner_read(132, &[&[4]]));
        assert!(window.complete());
        assert_eq!(window.spike_indices(), vec![4]);
        assert_eq!(window.first_output_step(), Some(132));
    }

    #[test]
    fn response_window_counts_steps_that_fell_out_of_history() {
        let mut window = ResponseWindow::new(0, 10);
        window.observe(&owner_read(2, &[&[], &[]]));
        // Steps 3..=4 were never in a read's history.
        window.observe(&owner_read(7, &[&[1], &[], &[]]));
        let summary = window.summary();
        assert_eq!(summary.observed_steps, 7);
        assert_eq!(summary.missed_steps, 2);
        assert!(!summary.complete);
        assert_eq!(window.spike_indices(), vec![1]);
    }

    #[test]
    fn response_window_ignores_reads_that_are_not_the_output_owner_or_are_stale() {
        let mut window = ResponseWindow::new(10, 4);
        let mut not_owner = owner_read(12, &[&[2], &[3]]);
        not_owner.output_stage_assigned = false;
        window.observe(&not_owner);
        window.observe(&owner_read(10, &[&[5]]));
        window.observe(&owner_read(9, &[&[6]]));
        assert_eq!(window.summary().observed_steps, 0);
        assert!(window.spike_indices().is_empty());
        assert!(window.aer_payload().is_none());
        assert_eq!(window.first_output_step(), None);
    }

    #[test]
    fn response_window_uses_the_current_frame_when_a_read_has_no_history() {
        let mut window = ResponseWindow::new(10, 2);
        let mut read = owner_read(11, &[]);
        read.output = Some(SpikeIndices {
            indices: vec![8],
            ..SpikeIndices::default()
        });
        window.observe(&read);
        assert_eq!(window.spike_indices(), vec![8]);
        assert_eq!(window.summary().observed_steps, 1);
    }

    #[test]
    fn long_mirror_text_keeps_fixed_sparse_density() {
        let first = text_to_mirror_spikes(&"alpha beta gamma ".repeat(100), 32);
        let second = text_to_mirror_spikes(&"delta epsilon zeta ".repeat(100), 32);
        assert_eq!(first.iter().filter(|value| **value > 0).count(), 8);
        assert_eq!(second.iter().filter(|value| **value > 0).count(), 8);
        assert_ne!(first, second);
    }

    #[test]
    fn tenancy_lets_owners_delete_and_stop_their_own_brains_at_use() {
        let delete = api_access_requirement(&Method::DELETE, "/api/runtime/workspaces/demo")
            .expect("delete requirement");
        assert_eq!(
            tenancy_access_requirement(
                false,
                &Method::DELETE,
                "/api/runtime/workspaces/demo",
                delete
            ),
            AccessRequirement::aarnn_control()
        );
        assert_eq!(
            tenancy_access_requirement(
                true,
                &Method::DELETE,
                "/api/runtime/workspaces/demo",
                delete
            ),
            AccessRequirement::aarnn_use()
        );
        let grants = api_access_requirement(&Method::GET, "/api/management/status")
            .expect("management requirement");
        assert_eq!(
            tenancy_access_requirement(true, &Method::GET, "/api/management/status", grants),
            AccessRequirement::aarnn_observe()
        );
        assert_eq!(
            tenancy_workspace_control_requirement(false, WorkspaceControlAction::Stop),
            AccessRequirement::aarnn_control()
        );
        assert_eq!(
            tenancy_workspace_control_requirement(true, WorkspaceControlAction::Stop),
            AccessRequirement::aarnn_use()
        );
        assert_eq!(
            tenancy_workspace_control_requirement(true, WorkspaceControlAction::Reset),
            AccessRequirement::aarnn_use()
        );
    }

    #[test]
    fn quota_denials_map_to_payment_required_and_forbidden() {
        let entitlement = Entitlement {
            active: true,
            plan_id: Some("explorer".to_string()),
            ..Entitlement::default()
        };
        assert!(quota_denied_response(&QuotaDecision::Allowed, &entitlement).is_none());
        let response =
            quota_denied_response(&QuotaDecision::SubscriptionRequired, &entitlement).unwrap();
        assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
        let response = quota_denied_response(
            &QuotaDecision::Exceeded {
                quota: "max_networks",
                limit: 1,
                used: 1,
            },
            &entitlement,
        )
        .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let err = anyhow::Error::new(NeuronCapExceeded { total: 12, cap: 10 })
            .context("failed to create workspace");
        let response = neuron_cap_error_response(&err, Some(&entitlement)).unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(neuron_cap_error_response(&anyhow::anyhow!("other"), None).is_none());
    }

    #[test]
    fn auth_mode_parse_refuses_unknown_modes() {
        assert_eq!(AuthMode::parse("none"), Some(AuthMode::None));
        assert_eq!(AuthMode::parse(" Local "), Some(AuthMode::Local));
        assert_eq!(AuthMode::parse("OIDC"), Some(AuthMode::Oidc));
        // A typo used to mean `none`, with no auth at all.
        assert_eq!(AuthMode::parse("odic"), None);
        assert_eq!(AuthMode::parse(""), None);
    }

    #[test]
    fn listen_loopback_detection() {
        for listen in [
            "127.0.0.1:8080",
            "127.0.0.2:8080",
            "[::1]:8080",
            "localhost:8080",
        ] {
            assert!(listen_binds_loopback_only(listen), "{listen}");
        }
        for listen in [
            "0.0.0.0:8080",
            "[::]:8080",
            "10.0.0.5:8080",
            "deploy-host:8080",
        ] {
            assert!(!listen_binds_loopback_only(listen), "{listen}");
        }
    }

    #[test]
    fn auth_mode_none_needs_loopback_or_explicit_opt_in() {
        // The defaults (`--listen 0.0.0.0:8080 --auth-mode none`) are refused.
        let defaults = Args::parse_from(["web_ui"]);
        let mode = AuthMode::parse(&defaults.auth_mode).unwrap();
        let err = check_unauthenticated_listen(mode, &defaults.listen, false).unwrap_err();
        assert!(err.to_string().contains("refusing --auth-mode none"));

        assert!(!check_unauthenticated_listen(AuthMode::None, "127.0.0.1:8080", false).unwrap());
        // The opt-in lets it start, and says so so the caller warns.
        assert!(check_unauthenticated_listen(AuthMode::None, "0.0.0.0:8080", true).unwrap());
        // Authenticated modes listen anywhere.
        for mode in [AuthMode::Local, AuthMode::Oidc] {
            assert!(!check_unauthenticated_listen(mode, "0.0.0.0:8080", false).unwrap());
        }

        let opted_in = Args::parse_from(["web_ui", "--insecure-allow-unauthenticated"]);
        assert!(opted_in.insecure_allow_unauthenticated);
    }
}
