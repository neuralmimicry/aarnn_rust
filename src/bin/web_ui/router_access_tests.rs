// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

//! Router-level access tests for the web UI gateway.
//!
//! These tests serve the real [`build_app`] router on a loopback port and
//! send HTTP requests through it, so they cover the nesting and middleware
//! order production uses. Unit tests that call `api_access_requirement`
//! directly could not catch AARNN_RUST-G01: the auth layer sat inside
//! `.nest("/api", ...)` and saw `/status` instead of `/api/status`.

use super::*;
use aarnn_rust::service_access::access_at_least;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

#[path = "oidc_token_tests.rs"]
mod oidc_tokens;

/// Temporary directory removed when the test ends.
struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "aarnn-webui-{label}-{}-{:08x}",
            std::process::id(),
            fastrand::u32(..)
        ));
        std::fs::create_dir_all(&path).expect("create temporary test root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Options for [`TestGateway::start`].
#[derive(Default)]
struct GatewayOptions {
    default_orchestrator: Option<String>,
    allowed_orchestrators: Vec<String>,
    tenancy: bool,
    /// Service accounts allowed to use the simulation ingress.
    simulation_principals: Vec<String>,
    /// Configured `(principal, brain)` peripheral input grants.
    peripheral_grants: Vec<(String, String)>,
    /// Mirror hold in milliseconds; `None` keeps the 3 s production default.
    mirror_hold_ms: Option<u64>,
    /// Serve the internal mirror-state export (`--export-mirror-activity`).
    export_mirror_activity: bool,
    /// Peer gateways to read mirror state from (`--mirror-activity-peers`).
    mirror_activity_peers: Vec<String>,
    /// Authentication off (`--auth-mode none`) instead of local sessions.
    auth_none: bool,
    /// Sign-in through this OIDC client (`--auth-mode oidc`).
    oidc: Option<OidcClient>,
    default_runtime_user: Option<String>,
    /// `None` keeps the loopback default.
    trusted_proxies: Option<TrustedProxies>,
    /// The agent routes' view of the bind; `None`: loopback with auth.
    agentic_exposure: Option<agentic::Exposure>,
    /// Serve `/api/mcp`.
    agentic_mcp: bool,
    /// The agent routes off, as a deploy without `NM_AARNN_AGENTIC_HTTP`.
    agentic_off: bool,
}

/// A web UI gateway served from [`build_app`] on `127.0.0.1:<ephemeral>`.
struct TestGateway {
    base: String,
    state: Arc<AppState>,
    http: reqwest::Client,
    _root: TempRoot,
}

impl TestGateway {
    async fn start(options: GatewayOptions) -> Self {
        let root = TempRoot::new("router");
        let runtime = RuntimeManager::new(RuntimeConfig {
            root_dir: root.0.join("runtime"),
            tick_interval_ms: 50,
            initial_reconcile_delay_ms: 60_000,
            local_worker_limit: 1,
            max_loaded_workspaces: 8,
            resume_existing_workspaces: false,
            autosave_steps: 1_000,
            autosave_min_interval_ms: 0,
            manifest_persist_interval_ms: 0,
            continuum: None,
            reconcile_interval_ms: 60_000,
            autoscaler_interval_ms: 60_000,
            orchestrator_addr: None,
        })
        .await
        .expect("runtime manager");
        let tenancy = options.tenancy.then(|| {
            // Entitlements are only fetched by quota checks, which these
            // tests never reach; the address is a closed loopback port.
            Arc::new(
                EntitlementClient::new(
                    "http://127.0.0.1:9",
                    None,
                    Duration::from_millis(200),
                    Duration::from_secs(1),
                )
                .expect("entitlement client"),
            )
        });
        let cluster_targets = ClusterTargetPolicy::new(
            options.default_orchestrator.as_deref(),
            options.allowed_orchestrators.iter().map(String::as_str),
        )
        .expect("cluster target policy");
        let state = Arc::new(AppState {
            default_orchestrator: cluster_targets.default_target().map(str::to_owned),
            cluster_targets,
            default_network: None,
            default_node: None,
            default_runtime_user: options.default_runtime_user.clone(),
            trusted_proxies: options
                .trusted_proxies
                .clone()
                .unwrap_or_else(TrustedProxies::loopback),
            auth: AuthConfig {
                mode: if options.auth_none {
                    AuthMode::None
                } else if options.oidc.is_some() {
                    AuthMode::Oidc
                } else {
                    AuthMode::Local
                },
                users_file: root.0.join("users.json").display().to_string(),
                allow_signup: false,
                session_ttl_secs: 3600,
                session_cookie_secure: false,
                oidc: options.oidc.clone().map(|client| OidcConfig {
                    client,
                    http_client: reqwest::Client::builder().no_proxy().build().unwrap(),
                    issuer: test_tokens::ISSUER.to_owned(),
                    pending: Arc::new(FileOidcPendingStore::new(root.0.join("oidc"))),
                }),
                central: None,
                billing: None,
            },
            cors: CorsConfig {
                allowed_origins: HashSet::new(),
            },
            users: Arc::new(RwLock::new(UserStore::default())),
            session_store: Arc::new(FileSessionStore::new(root.0.join("sessions"))),
            runtime,
            management: None,
            peripheral_sessions: Arc::new(StdMutex::new(PeripheralSessionRegistry::default())),
            configured_peripheral_input_grants: options.peripheral_grants.iter().cloned().collect(),
            simulation_ingress_principals: options.simulation_principals.iter().cloned().collect(),
            migration_journals: Arc::new(StdMutex::new(BTreeMap::new())),
            chain: None,
            token_pricing: TokenPricing::from_env(),
            commerce: CommerceConfig::default(),
            llm_output_vocab: Arc::new(RwLock::new(DynamicOutputDecoder::default())),
            llm_mirror_activity: Arc::new(MirrorActivity::new(Duration::from_millis(
                options.mirror_hold_ms.unwrap_or(3_000),
            ))),
            mirror_peers: mirror_peers_from_args(&options.mirror_activity_peers)
                .expect("mirror peers"),
            export_mirror_activity: options.export_mirror_activity,
            activity_targets: Arc::new(ActivityTargetsCache::new(
                ACTIVITY_TARGETS_TTL,
                ACTIVITY_TARGETS_MAX_ENTRIES,
            )),
            fpv_job_root: root.0.join("fpv-jobs"),
            tenancy,
            agentic: match (options.agentic_exposure.clone(), options.agentic_mcp) {
                _ if options.agentic_off => agentic::AgenticState::for_tests_off(),
                (None, false) => agentic::AgenticState::for_tests(),
                (exposure, mcp) => agentic::AgenticState::for_tests_full(
                    exposure.unwrap_or_else(|| {
                        agentic::Exposure::with_hosts(
                            Some(SocketAddr::from(([127, 0, 0, 1], 0))),
                            true,
                            Vec::new(),
                        )
                    }),
                    mcp,
                ),
            },
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test gateway");
        let addr = listener.local_addr().expect("gateway address");
        let app = build_app(state.clone());
        tokio::spawn(async move {
            let _ = serve_app(listener, app, std::future::pending()).await;
        });
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("http client");
        Self {
            base: format!("http://{addr}"),
            state,
            http,
            _root: root,
        }
    }

    /// Stores a Customers-style session whose `aarnn` grant is `level`.
    /// `None` stores no explicit grant, which resolves to the catalogue
    /// default for a signed-in account (`request`: may ask for access, may
    /// not observe, use or control anything).
    async fn session(&self, username: &str, level: Option<&str>) -> String {
        self.session_with_role(username, "user", level).await
    }

    async fn session_with_role(&self, username: &str, role: &str, level: Option<&str>) -> String {
        let raw = level.map(|level| json!({ "aarnn": { "access_level": level } }));
        let service_access = resolve_service_access(raw.as_ref(), true, role, &[], false, &[]);
        let session_id = format!("test-session-{username}-{:08x}", fastrand::u32(..));
        self.state
            .session_store
            .put(
                &session_id,
                &SessionRecord {
                    username: username.to_string(),
                    expires_at: now_ts() + 3600,
                    // A central access token marks this as a Customers
                    // session, so no local-mode grant override applies.
                    access_token: Some(format!("test-token-{username}")),
                    identity: SessionIdentityRecord {
                        role: Some(role.to_string()),
                        groups: Vec::new(),
                        email: None,
                        active_team: None,
                        team_count: Some(0),
                        pending_invitation_count: Some(0),
                        is_admin: Some(false),
                        service_access,
                    },
                },
            )
            .await
            .expect("store test session");
        session_id
    }

    async fn send(
        &self,
        method: &Method,
        path: &str,
        session: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let method = reqwest::Method::from_bytes(method.as_str().as_bytes()).expect("method");
        let mut request = self.http.request(method, format!("{}{}", self.base, path));
        if let Some(session) = session {
            request = request.header("cookie", format!("nm_session={session}"));
        }
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let response = request.send().await.expect("send request");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("status");
        let text = response.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, value)
    }
}

/// True when the gateway refused the request for lack of an `aarnn` grant.
fn denied_for_level(status: StatusCode, body: &Value, level: &str) -> bool {
    status == StatusCode::FORBIDDEN
        && body.get("error").and_then(Value::as_str) == Some("forbidden")
        && body.get("required_access_level").and_then(Value::as_str) == Some(level)
}

/// Every authenticated `/api` route with the `aarnn` level it requires in
/// the research (non-tenancy) profile. A new route must be added here; the
/// gateway refuses unmapped routes below `aarnn:control`.
const ROUTE_LEVELS: &[(&str, &str, &str)] = &[
    ("GET", "/api/tokens", SERVICE_ACCESS_REQUEST),
    ("GET", "/api/tokens/ledger", SERVICE_ACCESS_REQUEST),
    ("GET", "/api/user/config", SERVICE_ACCESS_REQUEST),
    ("POST", "/api/user/config", SERVICE_ACCESS_REQUEST),
    ("GET", "/api/runtime/tenancy", SERVICE_ACCESS_REQUEST),
    ("GET", "/api/runtime/status", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/runtime/resources", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/runtime/workspaces", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/runtime/workspaces", SERVICE_ACCESS_USE),
    ("GET", "/api/runtime/workspaces/w1", SERVICE_ACCESS_OBSERVE),
    (
        "DELETE",
        "/api/runtime/workspaces/w1",
        SERVICE_ACCESS_CONTROL,
    ),
    (
        "GET",
        "/api/runtime/workspaces/w1/snapshot",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "GET",
        "/api/runtime/workspaces/w1/activity",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "GET",
        "/api/runtime/workspaces/w1/topology",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "POST",
        "/api/runtime/workspaces/w1/control",
        SERVICE_ACCESS_USE,
    ),
    (
        "POST",
        "/api/runtime/workspaces/w1/import",
        SERVICE_ACCESS_USE,
    ),
    (
        "POST",
        "/api/runtime/workspaces/w1/import/cancel",
        SERVICE_ACCESS_USE,
    ),
    (
        "GET",
        "/api/runtime/workspaces/w1/export",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "POST",
        "/api/runtime/workspaces/w1/aer/inject",
        SERVICE_ACCESS_USE,
    ),
    (
        "GET",
        "/api/runtime/workspaces/w1/aer/output",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "GET",
        "/api/runtime/workspaces/w1/peripheral-grants",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "POST",
        "/api/runtime/workspaces/w1/peripheral-grants",
        SERVICE_ACCESS_USE,
    ),
    (
        "DELETE",
        "/api/runtime/workspaces/w1/peripheral-grants/device-1",
        SERVICE_ACCESS_USE,
    ),
    ("GET", "/api/management/status", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/management/operations", SERVICE_ACCESS_CONTROL),
    ("POST", "/api/management/migrations", SERVICE_ACCESS_CONTROL),
    (
        "POST",
        "/api/management/migrations/advance",
        SERVICE_ACCESS_CONTROL,
    ),
    (
        "POST",
        "/api/management/migrations/cancel",
        SERVICE_ACCESS_CONTROL,
    ),
    (
        "GET",
        "/api/management/migrations/op-1",
        SERVICE_ACCESS_OBSERVE,
    ),
    ("GET", "/api/operations/op-1", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/fpv/jobs", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/fpv/jobs", SERVICE_ACCESS_USE),
    ("GET", "/api/fpv/jobs/job-1", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/fpv/jobs/job-1/cancel", SERVICE_ACCESS_USE),
    ("POST", "/api/fpv/jobs/job-1/retry", SERVICE_ACCESS_USE),
    ("GET", "/api/fpv/jobs/job-1/video", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/neuro/library", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/neuro/library/scan", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/library/upload", SERVICE_ACCESS_CONTROL),
    (
        "GET",
        "/api/neuro/forms/single-neuron",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "POST",
        "/api/neuro/forms/single-neuron/diff",
        SERVICE_ACCESS_USE,
    ),
    ("POST", "/api/neuro/analytics", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/analytics/drill", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/morphology", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/morphology/compare", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/simulate", SERVICE_ACCESS_USE),
    ("GET", "/api/neuro/embodiments", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/neuro/embody/check", SERVICE_ACCESS_USE),
    ("GET", "/api/neuro/forms/campaign", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/neuro/forms/campaign/diff", SERVICE_ACCESS_USE),
    ("GET", "/api/neuro/forms/embody", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/neuro/forms/embody/diff", SERVICE_ACCESS_USE),
    ("GET", "/api/neuro/jobs", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/neuro/jobs/job-1", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/neuro/jobs/job-1/cancel", SERVICE_ACCESS_USE),
    ("GET", "/api/neuro/sonata/fidelity", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/neuro/sonata/convert", SERVICE_ACCESS_CONTROL),
    ("POST", "/api/neuro/sonata/edges", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/sonata/edge-stats", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/sonata/cells", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/sonata/morphology", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/channels", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/synapses/place", SERVICE_ACCESS_USE),
    ("POST", "/api/neuro/campaigns", SERVICE_ACCESS_USE),
    ("GET", "/api/neuro/atlas", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/neuro/embody/launch", SERVICE_ACCESS_CONTROL),
    ("GET", "/api/neuro/embody/sessions", SERVICE_ACCESS_OBSERVE),
    (
        "GET",
        "/api/neuro/embody/sessions/s-1",
        SERVICE_ACCESS_OBSERVE,
    ),
    (
        "POST",
        "/api/neuro/embody/sessions/s-1/stop",
        SERVICE_ACCESS_CONTROL,
    ),
    ("GET", "/api/peripheral/sessions", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/peripheral/sessions", SERVICE_ACCESS_USE),
    ("DELETE", "/api/peripheral/sessions", SERVICE_ACCESS_USE),
    ("GET", "/api/status", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/snapshot?network_id=n1", SERVICE_ACCESS_OBSERVE),
    (
        "GET",
        "/api/cluster_snapshot?network_id=n1",
        SERVICE_ACCESS_OBSERVE,
    ),
    ("GET", "/api/activity?network_id=n1", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/export?network_id=n1", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/aer/inject", SERVICE_ACCESS_USE),
    ("POST", "/api/simulation/aer/inject", SERVICE_ACCESS_USE),
    ("POST", "/api/aer/infer", SERVICE_ACCESS_USE),
    ("POST", "/api/aer/stream", SERVICE_ACCESS_USE),
    ("POST", "/api/llm/mirror", SERVICE_ACCESS_USE),
    ("POST", "/api/update_network", SERVICE_ACCESS_USE),
    ("POST", "/api/control_network", SERVICE_ACCESS_USE),
    ("GET", "/api/agentic/tools", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/agentic/sessions", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/agentic/audit", SERVICE_ACCESS_CONTROL),
    (
        "POST",
        "/api/agentic/tools/experiment_list",
        SERVICE_ACCESS_OBSERVE,
    ),
    ("GET", "/api/agentic/chat", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/agentic/chat/s1", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/agentic/chat/s1", SERVICE_ACCESS_USE),
    ("DELETE", "/api/agentic/chat/s1", SERVICE_ACCESS_USE),
    ("PUT", "/api/agentic/chat/s1/form", SERVICE_ACCESS_USE),
    ("POST", "/api/agentic/chat/s1/accept", SERVICE_ACCESS_USE),
    ("POST", "/api/agentic/chat/s1/reject", SERVICE_ACCESS_USE),
    ("POST", "/api/agentic/chat/s1/run", SERVICE_ACCESS_USE),
    ("POST", "/api/agentic/approvals", SERVICE_ACCESS_USE),
    ("GET", "/api/experiments", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/experiments/e1", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/experiments/e1/results", SERVICE_ACCESS_OBSERVE),
    ("GET", "/api/experiments/e1/events", SERVICE_ACCESS_OBSERVE),
    ("POST", "/api/experiments/e1/cancel", SERVICE_ACCESS_USE),
];

/// Grant ladder used by the matrix test: `None` is a signed-in account
/// with no `aarnn` grant.
const GRANT_LADDER: &[Option<&str>] = &[
    None,
    Some(SERVICE_ACCESS_OBSERVE),
    Some(SERVICE_ACCESS_USE),
    Some(SERVICE_ACCESS_CONTROL),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn router_enforces_service_access_level_for_every_api_route() {
    let gateway = TestGateway::start(GatewayOptions::default()).await;
    let mut sessions = Vec::new();
    for (index, level) in GRANT_LADDER.iter().enumerate() {
        sessions.push((
            *level,
            gateway.session(&format!("user{index}"), *level).await,
        ));
    }

    let mut failures = Vec::new();
    for (method, path, required) in ROUTE_LEVELS {
        let method = Method::from_bytes(method.as_bytes()).expect("method");
        // Anonymous callers are refused outright.
        let (status, _) = gateway.send(&method, path, None, None).await;
        if status != StatusCode::UNAUTHORIZED {
            failures.push(format!(
                "{method} {path} anonymous: expected 401, got {status}"
            ));
        }
        for (level, session) in &sessions {
            let held = level.unwrap_or(SERVICE_ACCESS_REQUEST);
            let should_pass = access_at_least(held, required);
            let (status, body) = gateway.send(&method, path, Some(session), None).await;
            let denied = denied_for_level(status, &body, required);
            if should_pass && (denied || status == StatusCode::UNAUTHORIZED) {
                failures.push(format!(
                    "{method} {path} with aarnn:{held}: expected the gateway to admit it, got {status} {body}"
                ));
            }
            if !should_pass && !denied {
                failures.push(format!(
                    "{method} {path} with aarnn:{held}: expected 403 requiring aarnn:{required}, got {status} {body}"
                ));
            }
        }
    }
    gateway.state.runtime.shutdown().await;
    assert!(
        failures.is_empty(),
        "{} access violations:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn router_admits_public_routes_and_logout_without_a_grant() {
    let gateway = TestGateway::start(GatewayOptions::default()).await;
    for path in ["/api/openapi.json", "/api/config", "/api/auth/mode"] {
        let (status, _) = gateway.send(&Method::GET, path, None, None).await;
        assert_eq!(status, StatusCode::OK, "public route {path}");
    }
    let session = gateway.session("nogrant", None).await;
    let (status, body) = gateway
        .send(&Method::GET, "/api/me", Some(&session), None)
        .await;
    assert_eq!(status, StatusCode::OK, "identity route: {body}");
    assert_eq!(body["username"], "nogrant");
    let (status, body) = gateway
        .send(&Method::POST, "/api/logout", Some(&session), None)
        .await;
    assert!(
        status.is_success(),
        "logout must not need an aarnn grant: {status} {body}"
    );
    gateway.state.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn router_refuses_unmapped_api_routes_below_control() {
    let gateway = TestGateway::start(GatewayOptions::default()).await;
    let user = gateway.session("user", Some(SERVICE_ACCESS_USE)).await;
    let admin = gateway.session("admin", Some(SERVICE_ACCESS_CONTROL)).await;
    // A served path whose method has no entry in the access table: the
    // auth layer runs (axum layers wrap every served route) and the table
    // fails closed to aarnn:control.
    let (status, body) = gateway
        .send(&Method::PUT, "/api/status", Some(&user), None)
        .await;
    assert!(
        denied_for_level(status, &body, SERVICE_ACCESS_CONTROL),
        "unmapped routes fail closed: {status} {body}"
    );
    let (status, _) = gateway
        .send(&Method::PUT, "/api/status", Some(&admin), None)
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    // HEAD follows GET.
    let (status, _) = gateway
        .send(&Method::HEAD, "/api/status", Some(&user), None)
        .await;
    assert_ne!(status, StatusCode::FORBIDDEN);
    // Paths the router does not serve are 404 before any handler runs.
    let (status, _) = gateway
        .send(&Method::GET, "/api/not-a-route", Some(&user), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    gateway.state.runtime.shutdown().await;
}

/// A loopback TCP listener that counts the connections made to it. As an
/// attacker-chosen `addr` it proves the gateway never dialled; as an
/// allowed orchestrator it proves the request got past every check.
struct ConnectionCounter {
    addr: String,
    count: Arc<AtomicUsize>,
}

impl ConnectionCounter {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind connection counter");
        let port = listener.local_addr().expect("counter address").port();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                seen.fetch_add(1, AtomicOrdering::SeqCst);
                drop(stream);
            }
        });
        Self {
            addr: format!("127.0.0.1:{port}"),
            count,
        }
    }

    fn connections(&self) -> usize {
        self.count.load(AtomicOrdering::SeqCst)
    }

    /// Waits up to five seconds for at least one connection.
    async fn wait_for_connection(&self) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if self.connections() > 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

/// Cluster routes that accept a caller-supplied `addr`, as
/// `(method, path, json body)`. `{addr}` is replaced with the target.
fn cluster_routes_with_addr(addr: &str) -> Vec<(Method, String, Option<Value>)> {
    let encoded = format!("http://{addr}");
    vec![
        (Method::GET, format!("/api/status?addr={encoded}"), None),
        (
            Method::GET,
            format!("/api/snapshot?network_id=n1&addr={encoded}"),
            None,
        ),
        (
            Method::GET,
            format!("/api/cluster_snapshot?network_id=n1&addr={encoded}"),
            None,
        ),
        (
            Method::GET,
            format!("/api/activity?network_id=n1&addr={encoded}"),
            None,
        ),
        (
            Method::GET,
            format!("/api/export?network_id=n1&format=json&addr={encoded}"),
            None,
        ),
        (
            Method::POST,
            "/api/update_network".to_string(),
            Some(json!({ "addr": encoded, "network_id": "n1", "config_json": "{}" })),
        ),
        (
            Method::POST,
            "/api/control_network".to_string(),
            Some(json!({ "addr": encoded, "network_id": "n1", "action": "start" })),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cluster_routes_never_dial_an_addr_outside_the_allow_list() {
    let rogue = ConnectionCounter::start().await;
    let gateway = TestGateway::start(GatewayOptions {
        // A closed port: the configured orchestrator is allowed but absent.
        default_orchestrator: Some("127.0.0.1:9".to_string()),
        ..GatewayOptions::default()
    })
    .await;
    // Even an operator may not point the gateway (and its orchestrator
    // bearer token) at an unconfigured host.
    let operator = gateway
        .session("operator", Some(SERVICE_ACCESS_CONTROL))
        .await;
    for (method, path, body) in cluster_routes_with_addr(&rogue.addr) {
        let (status, response) = gateway.send(&method, &path, Some(&operator), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {response}");
        assert_eq!(
            response["error"], "orchestrator_not_allowed",
            "{method} {path}"
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        rogue.connections(),
        0,
        "the gateway dialled a caller-chosen address"
    );
    gateway.state.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cluster_routes_dial_allow_listed_orchestrators() {
    let default_orchestrator = ConnectionCounter::start().await;
    let secondary = ConnectionCounter::start().await;
    let gateway = TestGateway::start(GatewayOptions {
        default_orchestrator: Some(default_orchestrator.addr.clone()),
        allowed_orchestrators: vec![secondary.addr.clone()],
        ..GatewayOptions::default()
    })
    .await;
    let observer = gateway
        .session("observer", Some(SERVICE_ACCESS_OBSERVE))
        .await;
    // No addr: the default orchestrator is dialled.
    let (status, body) = gateway
        .send(&Method::GET, "/api/status", Some(&observer), None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(default_orchestrator.wait_for_connection().await);
    // An allow-listed addr, in another spelling, is dialled too.
    let (status, body) = gateway
        .send(
            &Method::GET,
            &format!("/api/status?addr=HTTP://{}/", secondary.addr),
            Some(&observer),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(secondary.wait_for_connection().await);
    gateway.state.runtime.shutdown().await;
}

#[test]
fn cluster_target_policy_canonicalises_and_refuses_unlisted_targets() {
    let policy = ClusterTargetPolicy::new(Some("Orch-A:50051"), ["https://orch-b:443/"])
        .expect("valid policy");
    assert_eq!(policy.default_target(), Some("http://orch-a:50051"));
    assert_eq!(policy.resolve(None).unwrap(), "http://orch-a:50051");
    assert_eq!(policy.resolve(Some("  ")).unwrap(), "http://orch-a:50051");
    for spelling in [
        "orch-a:50051",
        "http://ORCH-A:50051",
        "http://orch-a:50051/",
    ] {
        assert_eq!(
            policy.resolve(Some(spelling)).unwrap(),
            "http://orch-a:50051"
        );
    }
    assert_eq!(
        policy.resolve(Some("https://orch-b:443")).unwrap(),
        "https://orch-b:443"
    );

    let refused = |raw: &str| policy.resolve(Some(raw)).unwrap_err();
    // Unlisted host, or a listed host with another scheme or port.
    for raw in [
        "evil.example:50051",
        "https://orch-a:50051",
        "orch-a:50052",
        "http://169.254.169.254:80",
    ] {
        let (status, body) = refused(raw);
        assert_eq!(status, StatusCode::FORBIDDEN, "{raw}");
        assert_eq!(body.0["error"], "orchestrator_not_allowed", "{raw}");
    }
    // Shapes that could disguise another target are malformed.
    for raw in [
        "http://orch-a:50051@evil.example:50051",
        "http://user:pass@orch-a:50051",
        "http://orch-a:50051/redirect",
        "http://orch-a:50051?next=evil",
        "unix:///var/run/orchestrator.sock",
        "file:///etc/passwd",
    ] {
        let (status, _) = refused(raw);
        assert_eq!(status, StatusCode::BAD_REQUEST, "{raw}");
    }

    let unconfigured = ClusterTargetPolicy::new(None, []).expect("empty policy");
    let (status, _) = unconfigured.resolve(None).unwrap_err();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = unconfigured.resolve(Some("orch-a:50051")).unwrap_err();
    assert_eq!(status, StatusCode::FORBIDDEN);

    assert!(ClusterTargetPolicy::new(Some("http://orch-a:50051/path"), []).is_err());
    assert!(ClusterTargetPolicy::new(None, ["ftp://orch-b:21"]).is_err());
}

fn tiny_network_json() -> String {
    let mut network = NetworkConfig::default();
    network.num_sensory_neurons = 3;
    network.num_hidden_layers = 1;
    network.num_hidden_per_layer_initial = 4;
    network.num_output_neurons = 2;
    network.growth_enabled = false;
    network.use_morphology = false;
    serde_json::to_string(&network).expect("network json")
}

async fn create_workspace(gateway: &TestGateway, owner: &str, workspace_id: &str) {
    gateway
        .state
        .runtime
        .create_workspace(
            owner,
            WorkspaceCreateRequest {
                workspace_id: Some(workspace_id.to_string()),
                config_json: Some(tiny_network_json()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .expect("create workspace");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tenancy_scopes_cluster_routes_to_the_callers_own_networks() {
    let orchestrator = ConnectionCounter::start().await;
    let gateway = TestGateway::start(GatewayOptions {
        default_orchestrator: Some(orchestrator.addr.clone()),
        tenancy: true,
        ..GatewayOptions::default()
    })
    .await;
    create_workspace(&gateway, "alice", "alpha").await;
    create_workspace(&gateway, "bob", "beta").await;
    // Two owners chose the same ID, so neither owns the network outright.
    create_workspace(&gateway, "alice", "shared").await;
    create_workspace(&gateway, "bob", "shared").await;
    let alice = gateway.session("alice", Some(SERVICE_ACCESS_USE)).await;
    let operator = gateway
        .session("operator", Some(SERVICE_ACCESS_CONTROL))
        .await;

    let denied: Vec<(Method, &str, Option<Value>)> = vec![
        // Cluster-wide state and cluster mutations are operator-only.
        (Method::GET, "/api/status", None),
        (
            Method::POST,
            "/api/control_network",
            Some(json!({ "network_id": "alpha", "action": "start" })),
        ),
        (
            Method::POST,
            "/api/update_network",
            Some(json!({ "network_id": "alpha", "config_json": "{}" })),
        ),
        // Another tenant's network, or one whose owner is ambiguous.
        (Method::GET, "/api/snapshot?network_id=beta", None),
        (Method::GET, "/api/activity?network_id=beta", None),
        (Method::GET, "/api/export?network_id=beta&format=json", None),
        (Method::GET, "/api/cluster_snapshot?network_id=beta", None),
        (Method::GET, "/api/snapshot?network_id=shared", None),
        (Method::GET, "/api/snapshot?network_id=ALPHA", None),
    ];
    for (method, path, body) in denied {
        let (status, response) = gateway.send(&method, path, Some(&alice), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {response}");
        assert_eq!(
            response["error"], "cluster_network_access_denied",
            "{method} {path}"
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(orchestrator.connections(), 0, "a refused route dialled out");

    // Her own network passes the ownership check and reaches the cluster.
    let (status, body) = gateway
        .send(
            &Method::GET,
            "/api/snapshot?network_id=alpha",
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(orchestrator.wait_for_connection().await);

    // Operators keep cluster-wide access.
    let before = orchestrator.connections();
    let (status, body) = gateway
        .send(&Method::GET, "/api/status", Some(&operator), None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while orchestrator.connections() <= before && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(orchestrator.connections() > before);
    gateway.state.runtime.shutdown().await;
}

/// A mirrored LLM exchange has priority over embodied exploration: while
/// one is in flight, and for the hold after it, the simulation ingress
/// answers 202 `deferred` without dialling the orchestrator. Authorization
/// still comes first, and the robot is admitted again once the hold ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulation_ingress_defers_while_a_mirrored_exchange_holds_the_network() {
    let orchestrator = ConnectionCounter::start().await;
    let gateway = TestGateway::start(GatewayOptions {
        default_orchestrator: Some(orchestrator.addr.clone()),
        simulation_principals: vec!["webots".to_string()],
        peripheral_grants: vec![("webots".to_string(), "shared-snn".to_string())],
        mirror_hold_ms: Some(150),
        ..GatewayOptions::default()
    })
    .await;
    let webots = gateway
        .session_with_role("webots", "service_account", Some(SERVICE_ACCESS_USE))
        .await;
    let frame = |network_id: &str, step: i64| {
        json!({
            "network_id": network_id,
            "session_id": "webots-AARNN_NETWORK_SHARED_SNN",
            "step_index": step,
            "time_ms": 1000.0,
            "dt_ms": 32.0,
            "aer_base": 0,
            "spike_indices": [1, 4, 9],
        })
    };

    let exchange = gateway.state.llm_mirror_activity.begin("shared-snn");
    let (status, body) = gateway
        .send(
            &Method::POST,
            "/api/simulation/aer/inject",
            Some(&webots),
            Some(frame("shared-snn", 10)),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "deferred");
    assert_eq!(body["reason"], "llm_mirror_active");
    assert!(body["retry_after_ms"].as_u64().unwrap() > 0, "{body}");
    assert_eq!(body["llm_mirror"]["in_flight"], 1);

    // No grant for this brain: refused before the mirror state is consulted.
    let _other = gateway.state.llm_mirror_activity.begin("ungranted");
    let (status, body) = gateway
        .send(
            &Method::POST,
            "/api/simulation/aer/inject",
            Some(&webots),
            Some(frame("ungranted", 11)),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Just after the exchange ends the hold still applies.
    drop(exchange);
    let (status, body) = gateway
        .send(
            &Method::POST,
            "/api/simulation/aer/inject",
            Some(&webots),
            Some(frame("shared-snn", 12)),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["llm_mirror"]["in_flight"], 0);
    assert_eq!(
        orchestrator.connections(),
        0,
        "deferred frames never reach the orchestrator"
    );

    // After the hold the frame goes on to the orchestrator again.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (status, body) = gateway
        .send(
            &Method::POST,
            "/api/simulation/aer/inject",
            Some(&webots),
            Some(frame("shared-snn", 13)),
        )
        .await;
    assert_ne!(status, StatusCode::ACCEPTED, "{body}");
    assert_ne!(body["status"], "deferred", "{body}");
    assert!(orchestrator.wait_for_connection().await);
    gateway.state.runtime.shutdown().await;
}

/// Production splits the mirror and the robot across two gateway processes:
/// Gail mirrors through the cluster-internal control API (A, exporting its
/// state) and the robot streams through the public web UI (B, reading A as a
/// peer). An exchange mirrored on A must defer B's simulation ingress, B
/// must admit frames again once A's hold ends, and B, which does not export,
/// must not serve the internal route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulation_ingress_defers_while_a_peer_gateway_mirrors_an_exchange() {
    let orchestrator = ConnectionCounter::start().await;
    let control_api = TestGateway::start(GatewayOptions {
        default_orchestrator: Some(orchestrator.addr.clone()),
        peripheral_grants: vec![("gail-aarnn-mirror".to_string(), "shared-snn".to_string())],
        mirror_hold_ms: Some(2_500),
        export_mirror_activity: true,
        ..GatewayOptions::default()
    })
    .await;
    let web_ui = TestGateway::start(GatewayOptions {
        default_orchestrator: Some(orchestrator.addr.clone()),
        simulation_principals: vec!["webots".to_string()],
        peripheral_grants: vec![("webots".to_string(), "shared-snn".to_string())],
        mirror_activity_peers: vec![control_api.base.clone()],
        ..GatewayOptions::default()
    })
    .await;
    let webots = web_ui
        .session_with_role("webots", "service_account", Some(SERVICE_ACCESS_USE))
        .await;
    let frame = |step: i64| {
        json!({
            "network_id": "shared-snn",
            "session_id": "webots-AARNN_NETWORK_SHARED_SNN",
            "step_index": step,
            "time_ms": 1000.0,
            "dt_ms": 32.0,
            "aer_base": 0,
            "spike_indices": [1, 4, 9],
        })
    };

    // The export reports A's own state; B does not serve the route at all.
    let export = format!("{}?network_id=shared-snn", mirror_peers::EXPORT_PATH);
    let (status, body) = control_api.send(&Method::GET, &export, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["active"], false);
    assert!(body.get("peer_errors").is_none(), "{body}");
    let (status, _) = web_ui.send(&Method::GET, &export, None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "export is opt-in");
    // Even on the exporting process, a request relayed by an ingress proxy
    // is refused.
    let response = control_api
        .http
        .get(format!("{}{export}", control_api.base))
        .header("x-forwarded-for", "203.0.113.7")
        .send()
        .await
        .expect("send proxied export request");
    assert_eq!(response.status().as_u16(), 404);
    let (status, _) = control_api
        .send(&Method::GET, mirror_peers::EXPORT_PATH, None, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "network_id is required");

    // Gail mirrors an exchange through A, end to end. The stimulation fails
    // fast against the stub orchestrator; the hold then applies.
    let gail = control_api
        .session_with_role(
            "gail-aarnn-mirror",
            "service_account",
            Some(SERVICE_ACCESS_USE),
        )
        .await;
    let (status, body) = control_api
        .send(
            &Method::POST,
            "/api/peripheral/sessions",
            Some(&gail),
            Some(json!({ "brain_id": "shared-snn", "local_consent": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let peripheral_session = body["session_id"].as_str().expect("session id").to_owned();
    let response = control_api
        .http
        .post(format!("{}/api/llm/mirror", control_api.base))
        .header("cookie", format!("nm_session={gail}"))
        .header("x-aarnn-peripheral-session", peripheral_session)
        .header("content-type", "application/json")
        .body(
            json!({
                "network_id": "shared-snn",
                "request_id": "req-1",
                "conversation_id": "conv-1",
                "workflow": "chat",
                "role": "user",
                "direction": "input",
                "text": "hello brain",
                "aer_base": 0,
                "output_base": 0,
                "aer_payload_hex": "",
            })
            .to_string(),
        )
        .send()
        .await
        .expect("send mirrored exchange");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert!(status.is_success(), "mirror accepted: {status} {body}");
    let (status, body) = control_api.send(&Method::GET, &export, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], true, "A holds the network: {body}");

    // B defers the robot's frame on A's behalf, with A's retry hint.
    let (status, body) = web_ui
        .send(
            &Method::POST,
            "/api/simulation/aer/inject",
            Some(&webots),
            Some(frame(20)),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "deferred");
    assert_eq!(body["reason"], "llm_mirror_active");
    assert!(body["retry_after_ms"].as_u64().unwrap() > 0, "{body}");
    assert_eq!(body["llm_mirror"]["active"], true);
    assert_eq!(body["llm_mirror"]["peer_errors"], 0);
    assert_eq!(
        body["llm_mirror"]["hold_ms"], 3_000,
        "B's own hold is longer"
    );

    // An exchange in flight on A shows in B's merged state too.
    let in_flight = control_api.state.llm_mirror_activity.begin("shared-snn");
    tokio::time::sleep(mirror_peers::PEER_CACHE_TTL + Duration::from_millis(50)).await;
    let merged = llm_mirror_status(&web_ui.state, "shared-snn").await;
    assert!(merged.active);
    assert_eq!(merged.in_flight, 1, "{merged:?}");
    drop(in_flight);

    // Once A's hold ends (and B's cache window passes) B admits the robot
    // again and the frame goes on to the orchestrator.
    let before = orchestrator.connections();
    tokio::time::sleep(Duration::from_millis(2_500) + mirror_peers::PEER_CACHE_TTL * 2).await;
    let (status, body) = web_ui
        .send(
            &Method::POST,
            "/api/simulation/aer/inject",
            Some(&webots),
            Some(frame(21)),
        )
        .await;
    assert_ne!(status, StatusCode::ACCEPTED, "{body}");
    assert_ne!(body["status"], "deferred", "{body}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while orchestrator.connections() <= before && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        orchestrator.connections() > before,
        "admitted frame dialled"
    );

    control_api.state.runtime.shutdown().await;
    web_ui.state.runtime.shutdown().await;
}

/// The control API being down (restarting, say) must not stop the robot:
/// an unreadable peer fails open and is reported in `peer_errors`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulation_ingress_admits_frames_when_the_peer_gateway_is_unreachable() {
    let orchestrator = ConnectionCounter::start().await;
    let unreachable = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        format!("http://{addr}")
    };
    let web_ui = TestGateway::start(GatewayOptions {
        default_orchestrator: Some(orchestrator.addr.clone()),
        simulation_principals: vec!["webots".to_string()],
        peripheral_grants: vec![("webots".to_string(), "shared-snn".to_string())],
        mirror_activity_peers: vec![unreachable],
        ..GatewayOptions::default()
    })
    .await;
    let webots = web_ui
        .session_with_role("webots", "service_account", Some(SERVICE_ACCESS_USE))
        .await;
    let merged = llm_mirror_status(&web_ui.state, "shared-snn").await;
    assert!(!merged.active);
    assert_eq!(merged.peer_errors, Some(1));
    let (status, body) = web_ui
        .send(
            &Method::POST,
            "/api/simulation/aer/inject",
            Some(&webots),
            Some(json!({
                "network_id": "shared-snn",
                "session_id": "webots-AARNN_NETWORK_SHARED_SNN",
                "step_index": 30,
                "time_ms": 1000.0,
                "dt_ms": 32.0,
                "aer_base": 0,
                "spike_indices": [1, 4, 9],
            })),
        )
        .await;
    assert_ne!(status, StatusCode::ACCEPTED, "{body}");
    assert!(orchestrator.wait_for_connection().await, "frame admitted");
    web_ui.state.runtime.shutdown().await;
}

/// A shared `/api/activity` scan reads candidates concurrently but chooses
/// owners in candidate order, and stops once both owners have answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activity_scan_overlaps_reads_and_keeps_candidate_order() {
    let worker = |output: bool, sensory: bool| NetworkActivityResponse {
        output_stage_assigned: output,
        sensory_stage_assigned: sensory,
        ..NetworkActivityResponse::default()
    };
    let targets: Vec<String> = ["a", "b", "c", "d", "e"]
        .iter()
        .map(|t| t.to_string())
        .collect();
    let reads = Arc::new(StdMutex::new(Vec::<String>::new()));
    let started = std::time::Instant::now();
    let (candidates, last_error) = scan_activity_candidates(&targets, true, 3, |target| {
        let reads = Arc::clone(&reads);
        async move {
            reads.lock().unwrap().push(target.clone());
            match target.as_str() {
                // The first candidate is slow and owns nothing.
                "a" => {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    Ok(worker(false, false))
                }
                "b" => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    Ok(worker(false, true))
                }
                "c" => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    Ok(worker(true, false))
                }
                "d" => Ok(worker(true, false)),
                _ => Err(format!("unreachable {target}")),
            }
        }
    })
    .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(700),
        "reads overlap instead of adding up (sequential would be 800 ms): {elapsed:?}"
    );
    let order: Vec<&str> = candidates.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(order, ["a", "b", "c"], "stops after both owners, in order");
    assert_eq!(
        network_activity_candidate_index(&candidates, true),
        Some(2),
        "the first output owner in candidate order, not the fastest (d)"
    );
    assert_eq!(network_sensory_owner_index(&candidates), Some(1));
    assert!(last_error.is_none());
    assert!(
        !reads.lock().unwrap().iter().any(|t| t == "e"),
        "no read beyond the concurrency window once the owners answered"
    );

    // Errors are carried, and a scan with no output owner reports it.
    let (candidates, last_error) =
        scan_activity_candidates(&targets[4..], true, 3, |target| async move {
            Err::<NetworkActivityResponse, _>(format!("unreachable {target}"))
        })
        .await;
    assert!(candidates.is_empty());
    assert_eq!(last_error.as_deref(), Some("unreachable e"));
}

/// A short IV protocol on the single-cell template: two runs.
fn short_iv_spec(engine: Option<&str>) -> Value {
    let mut spec = json!({
        "info": {"title": "Short IV curve"},
        "initialise": {
            "network": {"kind": "template", "template": "single_cell", "variant": "RS"},
            "duration_ms": 300,
            "v_init_mv": -70
        },
        "neuron_sets": {"cell": {"type": "population", "population": "hidden"}},
        "timestamps": {"step_on": {"type": "single", "start_time_ms": 50}},
        "stimuli": {"iv_steps": {
            "type": "constant_current",
            "amplitude_na": [-0.1, 0.4],
            "delivery": {"targeted": "cell", "timestamps": "step_on", "duration_ms": 200}
        }},
        "recordings": {"soma_v": {"type": "voltage", "neuron_set": "cell", "dt_ms": 0.5}},
        "analyses": {"iv": {
            "type": "scan_curve",
            "recording": "soma_v",
            "measure": "steady_state_voltage",
            "window": {"start_ms": 150, "end_ms": 250}
        }}
    });
    if let Some(engine) = engine {
        spec["embodiment"] = json!({
            "engine": engine,
            "body": "hexapod",
            "world": "lab_floor",
            "mode": "stand",
            "metrics": ["falls"]
        });
    }
    spec
}

/// The experiment chat without a model: the person edits the form, reads
/// the estimate, confirms it, and the experiment runs on a private network
/// built for it. Another account cannot see it; approvals exist only for
/// real-robot runs and only from a browser session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn experiment_chat_runs_a_confirmed_experiment_for_its_owner_only() {
    let gateway = TestGateway::start(GatewayOptions::default()).await;
    let alice = gateway.session("alice", Some(SERVICE_ACCESS_USE)).await;
    let bob = gateway.session("bob", Some(SERVICE_ACCESS_USE)).await;
    let chat = "/api/agentic/chat/alice-chat-1";

    let (status, config) = gateway
        .send(&Method::GET, "/api/agentic/chat", Some(&alice), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert_eq!(config["enabled"], false, "no model is configured in tests");

    let (status, form) = gateway
        .send(
            &Method::PUT,
            &format!("{chat}/form"),
            Some(&alice),
            Some(json!({ "value": short_iv_spec(None) })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["report"]["valid"], true, "{form}");

    let (status, view) = gateway.send(&Method::GET, chat, Some(&alice), None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["estimate"]["runs"], 2, "{view}");
    let digest = view["estimate"]["digest"]
        .as_str()
        .expect("digest")
        .to_string();

    // Running needs the estimate the person saw.
    let (status, body) = gateway
        .send(
            &Method::POST,
            &format!("{chat}/run"),
            Some(&alice),
            Some(json!({ "confirm_estimate_digest": "sha256:not-the-estimate" })),
        )
        .await;
    assert!(status.is_client_error(), "{status} {body}");

    let (status, receipt) = gateway
        .send(
            &Method::POST,
            &format!("{chat}/run"),
            Some(&alice),
            Some(json!({ "confirm_estimate_digest": digest, "idempotency_key": "k1" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let id = receipt["value"]["experiment_id"]
        .as_str()
        .expect("experiment id")
        .to_string();

    let deadline = std::time::Instant::now() + Duration::from_secs(180);
    let state = loop {
        let (status, outcome) = gateway
            .send(
                &Method::GET,
                &format!("/api/experiments/{id}"),
                Some(&alice),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{outcome}");
        let state = outcome["value"]["state"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if matches!(state.as_str(), "completed" | "failed" | "cancelled") {
            break state;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "experiment still {state}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(state, "completed");
    let (status, results) = gateway
        .send(
            &Method::GET,
            &format!("/api/experiments/{id}/results"),
            Some(&alice),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{results}");
    assert!(
        results["value"]["summary"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{results}"
    );
    assert_eq!(results["value"]["analyses"]["iv"]["type"], "scan_curve");
    assert_eq!(
        results["value"]["analyses"]["iv"]["points"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "{results}"
    );

    // Tenants are isolated.
    let (status, body) = gateway
        .send(
            &Method::GET,
            &format!("/api/experiments/{id}"),
            Some(&bob),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // Approvals are for real-robot runs only, from a browser session only,
    // and fail closed while no approval key is configured.
    let (status, body) = gateway
        .send(
            &Method::POST,
            "/api/agentic/approvals",
            Some(&alice),
            Some(json!({"tool": "experiment_submit", "args": {"spec": short_iv_spec(Some("webots"))}, "session": "alice-chat-1"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let response = gateway
        .http
        .post(format!("{}/api/agentic/approvals", gateway.base))
        .header("cookie", format!("nm_session={alice}"))
        .header("authorization", "Bearer agent-token")
        .header("content-type", "application/json")
        .body(
            json!({"tool": "experiment_submit", "args": {"spec": short_iv_spec(Some("real_hexapod"))}, "session": "alice-chat-1"})
                .to_string(),
        )
        .send()
        .await
        .expect("send");
    assert_eq!(
        response.status().as_u16(),
        403,
        "a bearer caller cannot approve"
    );
    if std::env::var_os("NM_AARNN_MCP_APPROVAL_KEY").is_none()
        && std::env::var_os("NM_AARNN_MCP_APPROVAL_KEY_FILE").is_none()
    {
        let (status, body) = gateway
            .send(
                &Method::POST,
                "/api/agentic/approvals",
                Some(&alice),
                Some(json!({"tool": "experiment_submit", "args": {"spec": short_iv_spec(Some("real_hexapod"))}, "session": "alice-chat-1"})),
            )
            .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }
    gateway.state.runtime.shutdown().await;
}

/// A request to the gateway with optional extra headers and a JSON body.
async fn agent_request(
    gateway: &TestGateway,
    method: reqwest::Method,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = gateway
        .http
        .request(method, format!("{}{path}", gateway.base));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.expect("send request");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// With `NM_AARNN_AGENTIC_HTTP` unset (the default), no agent route is
/// served and the chat script is a no-op.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_routes_are_absent_without_the_flag() {
    use ::reqwest::Method as M;
    // NM_AARNN_AGENTIC_HTTP unset: the next deploy must expose no agent
    // route. Authentication is off on loopback, so nothing but routing can
    // refuse these calls.
    let gateway = TestGateway::start(GatewayOptions {
        auth_none: true,
        agentic_off: true,
        ..GatewayOptions::default()
    })
    .await;
    let alice = [("x-nm-runtime-user", "alice")];
    let absent = [
        (M::GET, "/api/agentic/tools", None),
        (
            M::POST,
            "/api/agentic/tools/experiment_list",
            Some(json!({})),
        ),
        (M::POST, "/api/agentic/sessions", None),
        (M::GET, "/api/agentic/audit", None),
        (M::GET, "/api/agentic/chat", None),
        (M::GET, "/api/agentic/chat/s1", None),
        (
            M::POST,
            "/api/agentic/chat/s1",
            Some(json!({"message": "hi"})),
        ),
        (M::POST, "/api/agentic/approvals", Some(json!({}))),
        (M::GET, "/api/experiments", None),
        (M::GET, "/api/experiments/exp-1", None),
        (M::POST, "/api/experiments/exp-1/cancel", None),
        (M::POST, "/api/mcp", Some(json!({}))),
    ];
    for (method, path, body) in absent {
        let (status, body) = agent_request(&gateway, method.clone(), path, &alice, body).await;
        assert_eq!(status, 404, "{method} {path}: {body}");
    }
    let (status, script) = agent_request(&gateway, M::GET, "/experiment-chat.js", &[], None).await;
    assert_eq!(status, 200);
    let script = script.as_str().unwrap_or_default().to_string();
    assert!(!script.contains("/api/agentic"), "{script}");
    gateway.state.runtime.shutdown().await;
}

#[test]
fn agentic_http_is_off_unless_set() {
    assert!(!agentic::agentic_http_enabled(None));
    for off in ["", "0", "false", "no", "off", "2"] {
        assert!(!agentic::agentic_http_enabled(Some(off)), "{off:?}");
    }
    for on in ["1", "true", "yes", " TRUE "] {
        assert!(agentic::agentic_http_enabled(Some(on)), "{on:?}");
    }
}

/// Review finding 3: with authentication off on a reachable bind, nobody
/// can mint approvals or act through the agent routes, whatever
/// `x-nm-runtime-user` claims; reading works, as one anonymous caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_routes_are_read_only_without_auth_on_a_reachable_bind() {
    use ::reqwest::Method as M;
    let gateway = TestGateway::start(GatewayOptions {
        auth_none: true,
        agentic_exposure: Some(agentic::Exposure::with_hosts(
            Some(SocketAddr::from(([10, 0, 0, 5], 8080))),
            false,
            Vec::new(),
        )),
        ..GatewayOptions::default()
    })
    .await;
    let alice = [("x-nm-runtime-user", "alice")];
    let refused = [
        (
            M::POST,
            "/api/agentic/approvals",
            Some(
                json!({"tool": "runs_admin_cancel", "args": {"tenant": "bob", "experiment_id": "exp-1"}, "session": "s1"}),
            ),
        ),
        (
            M::POST,
            "/api/agentic/chat/s1",
            Some(json!({"message": "hi"})),
        ),
        (
            M::PUT,
            "/api/agentic/chat/s1/form",
            Some(json!({"value": short_iv_spec(None)})),
        ),
        (
            M::POST,
            "/api/agentic/chat/s1/run",
            Some(json!({"confirm_estimate_digest": "sha256:x"})),
        ),
        (M::DELETE, "/api/agentic/chat/s1", None),
        // Reading a chat would create its form (round 2, F).
        (M::GET, "/api/agentic/chat/s1", None),
        (M::POST, "/api/agentic/sessions", None),
        (M::GET, "/api/agentic/audit", None),
        (M::POST, "/api/experiments/exp-1/cancel", None),
        (
            M::POST,
            "/api/agentic/tools/experiment_submit",
            Some(json!({"spec": short_iv_spec(None), "confirm_estimate_digest": "sha256:x"})),
        ),
        (
            M::POST,
            "/api/agentic/tools/runs_admin_cancel",
            Some(json!({"tenant": "bob", "experiment_id": "exp-1", "approval_token": "t"})),
        ),
    ];
    for (method, path, body) in refused {
        let (status, body) = agent_request(&gateway, method.clone(), path, &alice, body).await;
        assert_eq!(status, 403, "{method} {path}: {body}");
    }
    let (status, tools) = agent_request(&gateway, M::GET, "/api/agentic/tools", &alice, None).await;
    assert_eq!(status, 200, "{tools}");
    let names: Vec<&str> = tools["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"experiment_list"), "{names:?}");
    assert!(
        !names
            .iter()
            .any(|n| matches!(*n, "experiment_submit" | "runs_admin_cancel")),
        "{names:?}"
    );
    let (status, config) = agent_request(&gateway, M::GET, "/api/agentic/chat", &alice, None).await;
    assert_eq!(status, 200, "{config}");
    assert_eq!(config["enabled"], false);
    gateway.state.runtime.shutdown().await;
}

/// Review findings 3 and 4: on a loopback bind without authentication (a
/// developer's machine) the agent routes refuse foreign host names and
/// browser origins (DNS rebinding), keep `x-nm-runtime-user` tenants apart,
/// and refuse bodies over the agent cap before parsing them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_routes_on_loopback_refuse_foreign_hosts_and_large_bodies() {
    use ::reqwest::Method as M;
    let gateway = TestGateway::start(GatewayOptions {
        auth_none: true,
        agentic_exposure: Some(agentic::Exposure::with_hosts(
            Some(SocketAddr::from(([127, 0, 0, 1], 8080))),
            false,
            Vec::new(),
        )),
        ..GatewayOptions::default()
    })
    .await;
    let tools = "/api/agentic/tools";
    for (headers, expected) in [
        (vec![], 200),
        (
            vec![
                ("host", "localhost:8080"),
                ("origin", "http://localhost:8080"),
            ],
            200,
        ),
        (vec![("host", "[::1]:8080")], 200),
        (vec![("host", "attacker.example")], 403),
        (vec![("host", "attacker.example:8080")], 403),
        (
            vec![
                ("host", "127.0.0.1:8080"),
                ("origin", "http://attacker.example"),
            ],
            403,
        ),
        (vec![("host", "127.0.0.1:8080"), ("origin", "null")], 403),
    ] {
        let (status, body) = agent_request(&gateway, M::GET, tools, &headers, None).await;
        assert_eq!(status, expected, "{headers:?}: {body}");
    }

    let chat = "/api/agentic/chat/dev-1";
    let alice = [("x-nm-runtime-user", "alice")];
    let bob = [("x-nm-runtime-user", "bob")];
    let (status, form) = agent_request(
        &gateway,
        M::PUT,
        &format!("{chat}/form"),
        &alice,
        Some(json!({ "value": short_iv_spec(None) })),
    )
    .await;
    assert_eq!(status, 200, "{form}");
    let (_, mine) = agent_request(&gateway, M::GET, chat, &alice, None).await;
    assert_eq!(mine["estimate"]["runs"], 2, "{mine}");
    let (_, theirs) = agent_request(&gateway, M::GET, chat, &bob, None).await;
    assert!(theirs["estimate"].is_null(), "{theirs}");

    let huge = json!({"value": {"info": {"title": "x".repeat(agentic::MAX_BODY_BYTES)}}});
    let (status, body) = agent_request(
        &gateway,
        M::PUT,
        &format!("{chat}/form"),
        &alice,
        Some(huge),
    )
    .await;
    assert_eq!(status, 413, "{body}");
    gateway.state.runtime.shutdown().await;
}

/// Review round 2, F and I: the bind is judged from the `--listen` value as
/// the web UI parses it (a host name or `[::]` is reachable, an IPv4-mapped
/// loopback is local), and without authentication a loopback web UI
/// refuses requests that came through a reverse proxy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_exposure_follows_the_parsed_listen_address_and_refuses_proxies() {
    use ::reqwest::Method as M;
    let alice = ("x-nm-runtime-user", "alice");
    let approval = json!({"tool": "runs_admin_cancel", "args": {"tenant": "bob", "experiment_id": "exp-1"}, "session": "s1"});
    for (listen, local) in [
        ("localhost:8080", false),
        ("[::]:8080", false),
        ("[::ffff:127.0.0.1]:8080", true),
    ] {
        let gateway = TestGateway::start(GatewayOptions {
            auth_none: true,
            agentic_exposure: Some(agentic::Exposure::from_listen(listen, false, Vec::new())),
            ..GatewayOptions::default()
        })
        .await;
        let (status, body) = agent_request(
            &gateway,
            M::PUT,
            "/api/agentic/chat/dev-1/form",
            &[alice],
            Some(json!({ "value": short_iv_spec(None) })),
        )
        .await;
        assert_eq!(status, if local { 200 } else { 403 }, "{listen}: {body}");
        let (status, body) = agent_request(
            &gateway,
            M::POST,
            "/api/agentic/approvals",
            &[alice],
            Some(approval.clone()),
        )
        .await;
        // Local: refused later for want of a key or scope, never by the
        // exposure; reachable: refused as read only.
        if local {
            assert_ne!(body["error"]["code"], "exposure", "{listen}: {body}");
        } else {
            assert_eq!(status, 403, "{listen}: {body}");
        }
        if local {
            for header in [
                "x-forwarded-for",
                "forwarded",
                "x-real-ip",
                "x-forwarded-host",
            ] {
                let value = if header == "forwarded" {
                    "for=203.0.113.9"
                } else {
                    "203.0.113.9"
                };
                let (status, body) = agent_request(
                    &gateway,
                    M::GET,
                    "/api/agentic/tools",
                    &[alice, (header, value)],
                    None,
                )
                .await;
                assert_eq!(status, 403, "{header}: {body}");
                assert_eq!(body["error"]["code"], "exposure", "{body}");
            }
            let (status, _) =
                agent_request(&gateway, M::GET, "/api/agentic/tools", &[alice], None).await;
            assert_eq!(status, 200);
        }
        gateway.state.runtime.shutdown().await;
    }

    // With authentication on behind a proxy that passes the public host
    // name, NM_AGENTIC_ALLOWED_HOSTS lists it; proxy headers are fine.
    let gateway = TestGateway::start(GatewayOptions {
        agentic_exposure: Some(agentic::Exposure::from_listen(
            "127.0.0.1:8080",
            true,
            vec!["aarnn.example".into()],
        )),
        ..GatewayOptions::default()
    })
    .await;
    let session = gateway.session("alice", Some(SERVICE_ACCESS_USE)).await;
    let cookie = format!("nm_session={session}");
    for (host, expected) in [("aarnn.example", 200), ("other.example", 403)] {
        let (status, body) = agent_request(
            &gateway,
            M::GET,
            "/api/agentic/tools",
            &[
                ("cookie", cookie.as_str()),
                ("host", host),
                ("x-forwarded-for", "203.0.113.9"),
            ],
            None,
        )
        .await;
        assert_eq!(status, expected, "{host}: {body}");
    }
    gateway.state.runtime.shutdown().await;
}

/// Review round 2, G: agent sessions are issued by the server and bound to
/// the principal that opened them, for forwarded tool calls and for MCP
/// over HTTP.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_sessions_are_issued_by_the_server_and_bound_to_the_principal() {
    use ::reqwest::Method as M;
    let gateway = TestGateway::start(GatewayOptions {
        agentic_mcp: true,
        ..GatewayOptions::default()
    })
    .await;
    let alice = gateway.session("alice", Some(SERVICE_ACCESS_USE)).await;
    let bob = gateway.session("bob", Some(SERVICE_ACCESS_USE)).await;
    let alice = format!("nm_session={alice}");
    let bob = format!("nm_session={bob}");

    let (status, opened) = agent_request(
        &gateway,
        M::POST,
        "/api/agentic/sessions",
        &[("cookie", alice.as_str())],
        None,
    )
    .await;
    assert_eq!(status, 200, "{opened}");
    let session = opened["session"].as_str().expect("session").to_string();
    assert!(session.starts_with("agt-"), "{session}");
    let tool = "/api/agentic/tools/experiment_list";
    for (cookie, sent, expected) in [
        (&alice, session.as_str(), 200),
        (&bob, session.as_str(), 400),
        (&alice, "stdio-chosen-by-the-client", 400),
    ] {
        let (status, body) = agent_request(
            &gateway,
            M::POST,
            tool,
            &[("cookie", cookie.as_str()), ("x-agentic-session", sent)],
            Some(json!({})),
        )
        .await;
        assert_eq!(status, expected, "{sent}: {body}");
        if expected == 400 {
            assert_eq!(body["error"]["code"], "unknown_agent_session", "{body}");
        }
    }

    // MCP over HTTP: the session from `initialize` belongs to its opener.
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}});
    let response = gateway
        .http
        .post(format!("{}/api/mcp", gateway.base))
        .header("cookie", alice.as_str())
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(init.to_string())
        .send()
        .await
        .expect("initialize");
    assert!(response.status().is_success(), "{}", response.status());
    let mcp_session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("an MCP session id")
        .to_string();
    let _ = response.text().await;
    let list = |cookie: &str, session: &str| {
        gateway
            .http
            .post(format!("{}/api/mcp", gateway.base))
            .header("cookie", cookie)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-11-25")
            .header("mcp-session-id", session)
            .header("content-type", "application/json")
            .body(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}).to_string())
            .send()
    };
    let theirs = list(&bob, &mcp_session).await.expect("send");
    assert_eq!(theirs.status().as_u16(), 403);
    let unknown = list(&alice, "not-a-session").await.expect("send");
    assert_eq!(unknown.status().as_u16(), 404);
    let initialised = gateway
        .http
        .post(format!("{}/api/mcp", gateway.base))
        .header("cookie", alice.as_str())
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .header("mcp-session-id", mcp_session.as_str())
        .header("content-type", "application/json")
        .body(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string())
        .send()
        .await
        .expect("send");
    assert!(
        initialised.status().is_success(),
        "{}",
        initialised.status()
    );
    let mine = list(&alice, &mcp_session).await.expect("send");
    assert!(mine.status().is_success(), "{}", mine.status());
    let listed = mine.text().await.unwrap_or_default();
    assert!(listed.contains("experiment_list"), "{listed}");
    gateway.state.runtime.shutdown().await;
}

/// Sends `GET /api/runtime/workspaces` with an `x-nm-runtime-user` header
/// and returns the owners of the workspaces the gateway listed.
async fn listed_owners(gateway: &TestGateway, header_user: &str) -> Vec<String> {
    let response = gateway
        .http
        .get(format!("{}/api/runtime/workspaces", gateway.base))
        .header("x-nm-runtime-user", header_user)
        .send()
        .await
        .expect("list workspaces");
    assert!(response.status().is_success());
    let body: Value =
        serde_json::from_str(&response.text().await.unwrap_or_default()).expect("json");
    body.as_array()
        .expect("workspace list")
        .iter()
        .filter_map(|workspace| workspace["owner_id"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_none_ignores_identity_header_from_untrusted_peers() {
    // The test client connects from loopback; trusting only 10.0.0.0/8
    // makes it an untrusted peer, as a caller behind a Kubernetes Service
    // or on the LAN would be.
    let gateway = TestGateway::start(GatewayOptions {
        auth_none: true,
        default_runtime_user: Some("lab".to_string()),
        trusted_proxies: Some(TrustedProxies::parse(Some("10.0.0.0/8")).unwrap()),
        ..GatewayOptions::default()
    })
    .await;
    create_workspace(&gateway, "alice", "alpha").await;
    create_workspace(&gateway, "lab", "bench").await;
    // Claiming to be alice does not reveal alice's workspace; the caller
    // acts as the configured default runtime user.
    assert_eq!(listed_owners(&gateway, "alice").await, vec!["lab"]);
    gateway.state.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_none_honours_identity_header_from_trusted_peers() {
    let gateway = TestGateway::start(GatewayOptions {
        auth_none: true,
        ..GatewayOptions::default()
    })
    .await;
    create_workspace(&gateway, "alice", "alpha").await;
    // Loopback is trusted by default (same-machine browser or desktop UI).
    assert_eq!(listed_owners(&gateway, "alice").await, vec!["alice"]);
    gateway.state.runtime.shutdown().await;
}

#[test]
fn trusted_proxies_parse_and_match() {
    let default = TrustedProxies::parse(None).unwrap();
    assert_eq!(default, TrustedProxies::loopback());
    assert!(default.contains("127.0.0.1".parse().unwrap()));
    assert!(default.contains("127.10.0.1".parse().unwrap()));
    assert!(default.contains("::1".parse().unwrap()));
    assert!(default.contains("::ffff:127.0.0.1".parse().unwrap()));
    assert!(!default.contains("10.0.0.1".parse().unwrap()));

    let none = TrustedProxies::parse(Some("none")).unwrap();
    assert!(!none.contains("127.0.0.1".parse().unwrap()));

    let listed = TrustedProxies::parse(Some("10.42.0.0/16, 192.0.2.5,fd00::/8")).unwrap();
    assert!(listed.contains("10.42.7.9".parse().unwrap()));
    assert!(!listed.contains("10.43.0.1".parse().unwrap()));
    assert!(listed.contains("192.0.2.5".parse().unwrap()));
    assert!(!listed.contains("192.0.2.6".parse().unwrap()));
    assert!(listed.contains("fd12::1".parse().unwrap()));
    assert!(!listed.contains("127.0.0.1".parse().unwrap()));

    for invalid in ["10.0.0.0/33", "proxy.internal", "::1/129", "10.0.0.0/x"] {
        assert!(TrustedProxies::parse(Some(invalid)).is_err(), "{invalid}");
    }
}

#[test]
fn listen_loopback_detection() {
    assert!(listen_is_loopback("127.0.0.1:8080"));
    assert!(listen_is_loopback("[::1]:8080"));
    assert!(listen_is_loopback("localhost:8080"));
    assert!(!listen_is_loopback("0.0.0.0:8080"));
    assert!(!listen_is_loopback("192.0.2.5:8080"));
}

/// A request body of `total` bytes that counts how much of it the server
/// has read: `first`, then `x` padding with no newline.
fn counted_body(total: usize, first: &[u8], read: Arc<AtomicUsize>) -> axum::body::Body {
    const CHUNK: usize = 64 * 1024;
    let first = axum::body::Bytes::copy_from_slice(first);
    let padding = axum::body::Bytes::from(vec![b'x'; CHUNK]);
    let chunks = total.saturating_sub(first.len()).div_ceil(CHUNK);
    let chunks = std::iter::once(first).chain(std::iter::repeat_n(padding, chunks));
    axum::body::Body::from_stream(futures_util::stream::iter(chunks).map(move |chunk| {
        read.fetch_add(chunk.len(), AtomicOrdering::SeqCst);
        Ok::<_, std::io::Error>(chunk)
    }))
}

/// Sends `request` through the production router in-process, so the body
/// bytes the server read are exactly those it polled.
async fn oneshot(
    gateway: &TestGateway,
    request: axum::http::Request<axum::body::Body>,
) -> StatusCode {
    use tower::ServiceExt;
    build_app(gateway.state.clone())
        .oneshot(request)
        .await
        .expect("router is infallible")
        .status()
}

fn aer_stream_request(
    query: &str,
    session: Option<&str>,
    body: axum::body::Body,
) -> axum::http::Request<axum::body::Body> {
    let mut request = axum::http::Request::post(format!("/api/aer/stream{query}"))
        .header("content-type", "application/x-ndjson")
        .header("x-aarnn-peripheral-session", "not-a-session");
    if let Some(session) = session {
        request = request.header("cookie", format!("nm_session={session}"));
    }
    request.body(body).expect("request")
}

const LARGE_BODY: usize = 100 * 1024 * 1024;

async fn aer_gateway() -> TestGateway {
    TestGateway::start(GatewayOptions {
        // A closed loopback port: these requests must never dial it.
        default_orchestrator: Some("http://127.0.0.1:9".to_string()),
        peripheral_grants: vec![("alice".to_string(), "brain".to_string())],
        ..GatewayOptions::default()
    })
    .await
}

/// F18: a caller without a session is refused before any of a large AER
/// stream is read.
#[tokio::test]
async fn an_unauthenticated_aer_stream_is_refused_before_its_body_is_read() {
    let gateway = aer_gateway().await;
    let read = Arc::new(AtomicUsize::new(0));
    let status = oneshot(
        &gateway,
        aer_stream_request(
            "?network_id=brain",
            None,
            counted_body(LARGE_BODY, b"", read.clone()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(read.load(AtomicOrdering::SeqCst) <= 64 * 1024);
}

/// F18: a signed-in caller with no input grant for the brain is refused
/// before the body is read when the query names the brain, and after the
/// first frame when only the frames name it. The handler used to read and
/// decode the whole body (with no limit at all: `DefaultBodyLimit` does
/// not apply to a streamed body) before it authorised the caller.
#[tokio::test]
async fn an_aer_stream_without_a_brain_grant_is_refused_before_its_body_is_read() {
    let gateway = aer_gateway().await;
    let bob = gateway.session("bob", Some(SERVICE_ACCESS_USE)).await;

    let read = Arc::new(AtomicUsize::new(0));
    let status = oneshot(
        &gateway,
        aer_stream_request(
            "?network_id=brain",
            Some(&bob),
            counted_body(LARGE_BODY, b"", read.clone()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(read.load(AtomicOrdering::SeqCst), 0, "no body was read");

    let first = b"{\"network_id\":\"brain\",\"spike_indices\":[1]}\n";
    let read = Arc::new(AtomicUsize::new(0));
    let status = oneshot(
        &gateway,
        aer_stream_request(
            "",
            Some(&bob),
            counted_body(LARGE_BODY, first, read.clone()),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        read.load(AtomicOrdering::SeqCst) <= first.len() + 64 * 1024,
        "read {} bytes past the first frame",
        read.load(AtomicOrdering::SeqCst)
    );
}

/// F18: before the caller is authorised, the first frame is bounded; after
/// it, the whole stream is bounded by the data limit.
#[tokio::test]
async fn an_aer_stream_is_bounded_before_and_after_authorisation() {
    let gateway = aer_gateway().await;
    let bob = gateway.session("bob", Some(SERVICE_ACCESS_USE)).await;
    let read = Arc::new(AtomicUsize::new(0));
    let status = oneshot(
        &gateway,
        aer_stream_request("", Some(&bob), counted_body(LARGE_BODY, b"", read.clone())),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(read.load(AtomicOrdering::SeqCst) <= AER_STREAM_PREAUTH_BYTES + 64 * 1024);

    // Alice holds the input grant and a peripheral session for the brain.
    let alice = gateway.session("alice", Some(SERVICE_ACCESS_USE)).await;
    let (status, body) = gateway
        .send(
            &Method::POST,
            "/api/peripheral/sessions",
            Some(&alice),
            Some(json!({ "brain_id": "brain", "local_consent": true })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let peripheral = body["session_id"].as_str().expect("session id").to_owned();
    let read = Arc::new(AtomicUsize::new(0));
    let request = axum::http::Request::post("/api/aer/stream?network_id=brain")
        .header("content-type", "application/x-ndjson")
        .header("x-aarnn-peripheral-session", peripheral)
        .header("cookie", format!("nm_session={alice}"))
        .body(counted_body(
            data_body_limit() + 4 * 1024 * 1024,
            b"",
            read.clone(),
        ))
        .expect("request");
    assert_eq!(
        oneshot(&gateway, request).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert!(read.load(AtomicOrdering::SeqCst) <= data_body_limit() + 64 * 1024);
}

/// F18: `/api` routes take the 2 MiB default; AER routes the data limit;
/// only network and snapshot uploads keep the gRPC message bound.
#[tokio::test]
async fn api_routes_take_their_class_body_limit() {
    let gateway = aer_gateway().await;
    let admin = gateway.session("admin", Some(SERVICE_ACCESS_CONTROL)).await;
    let padding = "x".repeat(3 * 1024 * 1024);
    let (status, _) = gateway
        .send(
            &Method::POST,
            "/api/control_network",
            Some(&admin),
            Some(json!({ "network_id": "brain", "action": "start", "pad": padding })),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "default limit");
    for (path, body) in [
        (
            "/api/runtime/workspaces/w1/import",
            json!({ "payload_json": padding }),
        ),
        (
            "/api/aer/inject",
            json!({ "network_id": "brain", "pad": padding }),
        ),
    ] {
        let (status, body) = gateway
            .send(&Method::POST, path, Some(&admin), Some(body))
            .await;
        assert_ne!(
            status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{path} keeps a larger limit: {body}"
        );
    }
}
