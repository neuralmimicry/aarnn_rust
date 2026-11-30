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
    tenancy: bool,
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
        let state = Arc::new(AppState {
            default_orchestrator: options.default_orchestrator.clone(),
            default_network: None,
            default_node: None,
            default_runtime_user: None,
            auth: AuthConfig {
                mode: AuthMode::Local,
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
            let _ = axum::serve(listener, app).await;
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
