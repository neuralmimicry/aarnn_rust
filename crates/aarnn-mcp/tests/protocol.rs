// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The MCP server end to end over an in-memory transport and over
//! streamable HTTP, against the mock engine.

#![cfg(feature = "mock")]

use aarnn_experiment::estimate::CostModel;
use aarnn_experiment::form::FormStore;
use aarnn_experiment::library;
use aarnn_experiment::mock::MockExecutor;
use aarnn_experiment::{ExperimentService, ServiceConfig};
use aarnn_mcp::approval::ApprovalVerifier;
use aarnn_mcp::audit::{Auditor, MemoryAudit};
use aarnn_mcp::policy::{Caller, Channel, Scope};
use aarnn_mcp::server::{AarnnMcpServer, CallerSource};
use aarnn_mcp::tools::{ProposalLog, ToolContext, ToolRegistry};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult, ReadResourceRequestParams};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn registry(audit: Arc<MemoryAudit>) -> ToolRegistry {
    let service = ExperimentService::new(
        Arc::new(MockExecutor::default()),
        ServiceConfig::default(),
        CostModel::builtin(),
    );
    ToolRegistry::new(ToolContext {
        service,
        forms: Arc::new(FormStore::default()),
        approvals: Arc::new(ApprovalVerifier::new(Some(vec![7; 32]))),
        auditor: Arc::new(Auditor::new(Some(audit))),
        networks: None,
        proposals: Arc::new(ProposalLog::default()),
    })
}

fn args(value: Value) -> serde_json::Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("arguments must be an object"),
    }
}

fn structured(result: &CallToolResult) -> &Value {
    result
        .structured_content
        .as_ref()
        .expect("structured result")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_session_lists_validates_estimates_runs_and_summarises() {
    let audit = Arc::new(MemoryAudit::default());
    let server = AarnnMcpServer::new(
        Arc::new(registry(audit.clone())),
        CallerSource::Fixed(Caller::local("alice", Scope::Use, Channel::Stdio)),
    );
    let (server_io, client_io) = tokio::io::duplex(1 << 20);
    let server_task =
        tokio::spawn(async move { server.serve(server_io).await.unwrap().waiting().await });
    let client = ().serve(client_io).await.unwrap();

    // Listing: a `use` caller does not see control tools; every tool
    // carries its policy.
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    assert!(names.contains(&"experiment_submit".to_string()));
    assert!(!names.contains(&"runs_admin_cancel".to_string()));
    let submit = tools
        .iter()
        .find(|t| t.name == "experiment_submit")
        .unwrap();
    let policy = &submit.meta.as_ref().unwrap().0["ai.neuralmimicry/policy"];
    assert_eq!(policy["scope"], "aarnn:use");
    assert_eq!(policy["risk"], "R1");
    assert_eq!(
        submit.annotations.as_ref().unwrap().read_only_hint,
        Some(false)
    );

    // Resources.
    let policy_doc = client
        .read_resource(ReadResourceRequestParams::new("aarnn://policy/tools"))
        .await
        .unwrap();
    assert_eq!(policy_doc.contents.len(), 1);

    // Estimate the IV-curve example; results carry untrusted provenance.
    let spec = serde_json::to_value(
        library::examples()
            .into_iter()
            .find(|e| e.id == "l5_iv_curve")
            .unwrap()
            .spec,
    )
    .unwrap();
    let estimate = client
        .call_tool(
            CallToolRequestParams::new("experiment_estimate")
                .with_arguments(args(json!({"spec": spec}))),
        )
        .await
        .unwrap();
    assert_ne!(estimate.is_error, Some(true));
    let provenance = &estimate.meta.as_ref().unwrap().0["ai.neuralmimicry/provenance"];
    assert_eq!(provenance["trust"], "untrusted");
    let value = structured(&estimate);
    assert_eq!(value["report"]["valid"], true, "{value}");
    let digest = value["estimate"]["digest"].as_str().unwrap().to_string();

    // A stale digest is refused, the confirmed one runs.
    let stale = client
        .call_tool(
            CallToolRequestParams::new("experiment_submit").with_arguments(args(
                json!({"spec": spec, "confirm_estimate_digest": "sha256:00"}),
            )),
        )
        .await
        .unwrap();
    assert_eq!(stale.is_error, Some(true));
    assert_eq!(structured(&stale)["error"]["code"], "estimate_changed");

    let receipt = client
        .call_tool(
            CallToolRequestParams::new("experiment_submit").with_arguments(args(
                json!({"spec": spec, "confirm_estimate_digest": digest, "idempotency_key": "k1"}),
            )),
        )
        .await
        .unwrap();
    assert_ne!(
        receipt.is_error,
        Some(true),
        "{:?}",
        receipt.structured_content
    );
    let id = structured(&receipt)["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Poll status (never block inside a call).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let status = client
            .call_tool(
                CallToolRequestParams::new("experiment_status")
                    .with_arguments(args(json!({"experiment_id": id}))),
            )
            .await
            .unwrap();
        let state = structured(&status)["state"].as_str().unwrap().to_string();
        if state == "completed" {
            break;
        }
        assert!(!matches!(state.as_str(), "failed" | "cancelled"), "{state}");
        assert!(
            tokio::time::Instant::now() < deadline,
            "experiment did not finish"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let summary = client
        .call_tool(
            CallToolRequestParams::new("experiment_summarise")
                .with_arguments(args(json!({"experiment_id": id}))),
        )
        .await
        .unwrap();
    assert!(!structured(&summary)["summary"].as_str().unwrap().is_empty());

    // Unknown fields are refused (typed arguments only).
    let bad = client
        .call_tool(
            CallToolRequestParams::new("experiment_list")
                .with_arguments(args(json!({"shell": "rm -rf /"}))),
        )
        .await
        .unwrap();
    assert_eq!(bad.is_error, Some(true));

    // The submission was audited (dispatched + succeeded), digests only.
    let records = audit.records.lock().unwrap().clone();
    assert!(
        records
            .iter()
            .any(|r| r.tool == "experiment_submit" && r.args_digest.starts_with("sha256:"))
    );

    client.cancel().await.unwrap();
    let _ = server_task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_transport_needs_a_caller_and_a_loopback_host() {
    use aarnn_mcp::http::{HttpConfig, router, with_fixed_caller};
    let audit = Arc::new(MemoryAudit::default());
    let config = HttpConfig::default();
    let dispatch = Arc::new(registry(audit));
    let authed = with_fixed_caller(
        router(dispatch.clone(), &config),
        Caller::local("bob", Scope::Observe, Channel::Http),
    );
    let anonymous = router(dispatch, &config);

    async fn start(app: axum::Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }
    let authed = start(authed).await;
    let anonymous = start(anonymous).await;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}});
    let post = |addr: std::net::SocketAddr, host: &str, origin: Option<&str>| {
        let mut request = http
            .post(format!("http://{addr}/mcp"))
            .header("host", host)
            .header("accept", "application/json, text/event-stream")
            .json(&init);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request.send()
    };

    let ok = post(authed, "127.0.0.1", None).await.unwrap();
    assert!(ok.status().is_success(), "{}", ok.status());
    let body = ok.text().await.unwrap();
    assert!(body.contains("aarnn-mcp"), "{body}");

    // DNS rebinding: a foreign Host header is refused.
    let rebinding = post(authed, "attacker.example", None).await.unwrap();
    assert!(rebinding.status().is_client_error());
    // Browsers (an Origin header) are refused.
    let browser = post(authed, "127.0.0.1", Some("https://attacker.example"))
        .await
        .unwrap();
    assert!(browser.status().is_client_error());

    // Without the host's auth layer there is no caller: tools are refused.
    let anon = post(anonymous, "127.0.0.1", None).await.unwrap();
    let session = anon.headers().get("mcp-session-id").cloned();
    let _ = anon.text().await;
    let mut list = http
        .post(format!("http://{anonymous}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    if let Some(session) = session {
        list = list.header("mcp-session-id", session);
    }
    let listed = list.send().await.unwrap().text().await.unwrap();
    assert!(!listed.contains("experiment_submit"), "{listed}");
}

/// The mock engine, able to drive the real hexapod (for approval tests; the
/// mock never moves anything).
struct RobotMock(MockExecutor);

impl aarnn_experiment::RunExecutor for RobotMock {
    fn capabilities(&self) -> aarnn_experiment::network::EngineCapabilities {
        let mut capabilities = self.0.capabilities();
        capabilities
            .embodiment_engines
            .insert("real_hexapod".into());
        capabilities
    }

    fn list_networks<'a>(
        &'a self,
        tenant: &'a str,
    ) -> aarnn_experiment::service::BoxFuture<
        'a,
        Result<
            Vec<aarnn_experiment::network::NetworkDescriptor>,
            aarnn_experiment::ExperimentError,
        >,
    > {
        self.0.list_networks(tenant)
    }

    fn resolve<'a>(
        &'a self,
        tenant: &'a str,
        network: &'a aarnn_experiment::spec::NetworkRef,
    ) -> aarnn_experiment::service::BoxFuture<
        'a,
        Result<aarnn_experiment::service::ResolvedNetwork, aarnn_experiment::ExperimentError>,
    > {
        self.0.resolve(tenant, network)
    }

    fn execute(
        &self,
        job: aarnn_experiment::service::RunJob,
        control: aarnn_experiment::service::RunControl,
    ) -> aarnn_experiment::service::BoxFuture<
        'static,
        Result<aarnn_experiment::artefacts::RunArtefacts, aarnn_experiment::ExperimentError>,
    > {
        self.0.execute(job, control)
    }
}

/// Review finding 5: a real-robot approval is held while the service
/// checks the confirmed estimate, survives a submit that fails, and is used
/// up only by the submit that succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_robot_approval_is_used_only_by_a_submit_that_succeeds() {
    use aarnn_mcp::approval::{ApprovalError, op_hash};
    use aarnn_mcp::tools::ToolError;

    let service = ExperimentService::new(
        Arc::new(RobotMock(MockExecutor::default())),
        ServiceConfig::default(),
        CostModel::builtin(),
    );
    let audit = Arc::new(MemoryAudit::default());
    let registry = ToolRegistry::new(ToolContext {
        service: service.clone(),
        forms: Arc::new(FormStore::default()),
        approvals: Arc::new(ApprovalVerifier::new(Some(vec![7; 32]))),
        auditor: Arc::new(Auditor::new(Some(audit.clone()))),
        networks: None,
        proposals: Arc::new(ProposalLog::default()),
    });
    let spec = json!({
        "info": {"title": "Stand on the real hexapod"},
        "initialise": {
            "network": {"kind": "template", "template": "hexapod"},
            "duration_ms": 200
        },
        "neuron_sets": {"motor": {"type": "population", "population": "output"}},
        "recordings": {"spikes": {"type": "spikes", "neuron_set": "motor"}},
        "embodiment": {
            "engine": "real_hexapod",
            "body": "hexapod",
            "world": "lab_floor",
            "mode": "stand",
            "metrics": ["falls"]
        }
    });
    let assessment = service.assess_value("gil", &spec).await;
    assert!(assessment.report.valid, "{:?}", assessment.report);
    let digest = assessment.estimate.expect("an estimate").digest;
    let person = Caller {
        session: Some("s1".into()),
        ..Caller::local("gil", Scope::Use, Channel::Ui)
    };
    let approvals = registry.context().approvals.clone();
    let approve = |args: &Value| {
        approvals
            .issue(&op_hash("experiment_submit", args, "gil"), "gil", "s1", 60)
            .unwrap()
    };

    // The person approved a submission whose estimate is no longer current:
    // the submit fails and the approval is not used up.
    let stale = json!({"spec": spec, "confirm_estimate_digest": "sha256:stale"});
    let stale_token = approve(&stale);
    let mut call = stale.clone();
    call["approval_token"] = json!(stale_token);
    let failed = registry
        .call(&person, "experiment_submit", call.clone())
        .await
        .expect_err("a stale estimate is refused");
    assert!(
        matches!(failed, ToolError::Experiment(_)),
        "refused by the service, not the approval: {failed:?}"
    );
    let op = op_hash("experiment_submit", &stale, "gil");
    assert!(
        approvals
            .reserve(Some(&stale_token), &op, Some("s1"), "gil")
            .is_ok(),
        "the failed submit left the approval usable"
    );

    // Without an approval, or from another session, nothing is submitted.
    let current = json!({"spec": spec, "confirm_estimate_digest": digest});
    let token = approve(&current);
    let mut call = current.clone();
    call["approval_token"] = json!(token);
    let elsewhere = Caller {
        session: Some("s2".into()),
        ..person.clone()
    };
    assert!(matches!(
        registry
            .call(&elsewhere, "experiment_submit", call.clone())
            .await,
        Err(ToolError::Approval(ApprovalError::WrongSession))
    ));
    // Review round 2, G: in the right session but not the person who
    // approved (another account of the same tenant).
    let someone_else = Caller {
        principal: "gil-colleague".into(),
        ..person.clone()
    };
    assert!(matches!(
        registry
            .call(&someone_else, "experiment_submit", call.clone())
            .await,
        Err(ToolError::Approval(ApprovalError::WrongPrincipal))
    ));

    // The approved, current submission runs once.
    let receipt = registry
        .call(&person, "experiment_submit", call.clone())
        .await
        .expect("approved submit");
    assert!(receipt.value["experiment_id"].is_string());
    let mut again = call.clone();
    again["idempotency_key"] = json!("another-try");
    assert!(matches!(
        registry.call(&person, "experiment_submit", again).await,
        Err(ToolError::Approval(ApprovalError::AlreadyUsed))
    ));
    let outcomes: Vec<_> = audit
        .records
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.risk == "R5")
        .map(|r| r.outcome)
        .collect();
    assert!(
        outcomes.contains(&aarnn_mcp::audit::Outcome::ApprovalConsumed),
        "{outcomes:?}"
    );
}

/// Review finding 12: one account's proposals never push out another's.
#[test]
fn proposals_are_kept_per_account() {
    use aarnn_mcp::tools::{PROPOSALS_PER_TENANT, ProposalRecord};
    let log = ProposalLog::default();
    let record = |tenant: &str, n: usize| ProposalRecord {
        id: format!("pro-{tenant}-{n}"),
        tenant: tenant.into(),
        principal: tenant.into(),
        kind: "shared_brain".into(),
        summary: "s".into(),
        detail: json!({}),
        ts: "2026-12-17T00:00:00Z".into(),
    };
    log.push(record("quiet", 0));
    for n in 0..PROPOSALS_PER_TENANT * 3 {
        log.push(record("noisy", n));
    }
    assert_eq!(log.list(Some("quiet")).len(), 1);
    assert_eq!(log.list(Some("noisy")).len(), PROPOSALS_PER_TENANT);
    assert_eq!(log.list(None).len(), PROPOSALS_PER_TENANT + 1);
}
