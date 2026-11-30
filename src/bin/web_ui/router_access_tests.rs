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
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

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
    /// Serve `--auth-mode none` instead of local sessions.
    auth_none: bool,
    default_runtime_user: Option<String>,
    /// `None` keeps the loopback default.
    trusted_proxies: Option<TrustedProxies>,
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
                } else {
                    AuthMode::Local
                },
                users_file: root.0.join("users.json").display().to_string(),
                allow_signup: false,
                session_ttl_secs: 3600,
                session_cookie_secure: false,
                oidc: None,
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
            configured_peripheral_input_grants: HashSet::new(),
            simulation_ingress_principals: HashSet::new(),
            migration_journals: Arc::new(StdMutex::new(BTreeMap::new())),
            chain: None,
            token_pricing: TokenPricing::from_env(),
            commerce: CommerceConfig::default(),
            llm_output_vocab: Arc::new(RwLock::new(DynamicOutputDecoder::default())),
            fpv_job_root: root.0.join("fpv-jobs"),
            tenancy,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test gateway");
        let addr = listener.local_addr().expect("gateway address");
        let app = build_app(state.clone());
        tokio::spawn(async move {
            let _ = serve_app(listener, app).await;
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
        let raw = level.map(|level| json!({ "aarnn": { "access_level": level } }));
        let service_access = resolve_service_access(raw.as_ref(), true, "user", &[], false, &[]);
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
                        role: Some("user".to_string()),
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

    let listed = TrustedProxies::parse(Some("10.42.0.0/16, 192.168.1.5,fd00::/8")).unwrap();
    assert!(listed.contains("10.42.7.9".parse().unwrap()));
    assert!(!listed.contains("10.43.0.1".parse().unwrap()));
    assert!(listed.contains("192.168.1.5".parse().unwrap()));
    assert!(!listed.contains("192.168.1.6".parse().unwrap()));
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
    assert!(!listen_is_loopback("192.168.1.5:8080"));
}
