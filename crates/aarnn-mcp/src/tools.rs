// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The tool registry: one code path for MCP (stdio and HTTP), the web UI's
//! agent endpoint and the experiment chat.
//!
//! Every tool has typed arguments (unknown fields rejected), a declared
//! scope, risk class and approval kind, and acts only on the caller's
//! tenant. Tools never execute free text: specs are parsed and validated
//! against the published schema, form edits are RFC 6902 patches, and
//! anything that spends compute needs the digest of an estimate a person
//! confirmed. The shared brain is propose-only.

use crate::approval::{ApprovalError, ApprovalVerifier, op_hash};
use crate::audit::{AgentAction, Auditor, Outcome, now_rfc3339};
use crate::policy::{self, Approval, Caller, PolicyError, Risk, Scope, ToolPolicy};
use aarnn_experiment::campaign::digest_value;
use aarnn_experiment::error::ExperimentError;
use aarnn_experiment::form::{FormError, FormStore, PatchOp};
use aarnn_experiment::service::{ExperimentService, SubmitRequest};
use aarnn_experiment::spec::{Analysis, NetworkRef};
use aarnn_experiment::{library, schema};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Server name in audit records and provenance.
pub const SERVER: &str = "aarnn-mcp";

/// Why a tool call failed.
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolError {
    #[error("{0}")]
    Policy(PolicyError),
    #[error("{0}")]
    Approval(ApprovalError),
    #[error("{0}")]
    Experiment(ExperimentError),
    #[error("{0}")]
    Form(FormError),
    #[error("invalid arguments: {message}")]
    InvalidArguments { message: String },
    #[error("the action was not recorded in the audit ledger, so it did not run: {message}")]
    Audit { message: String },
    #[error("{message}")]
    Unsupported { message: String },
}

impl ToolError {
    pub fn code(&self) -> String {
        match self {
            Self::Policy(_) => "policy".into(),
            Self::Approval(_) => "approval".into(),
            Self::Experiment(e) => e.code().into(),
            Self::Form(_) => "form".into(),
            Self::InvalidArguments { .. } => "invalid_arguments".into(),
            Self::Audit { .. } => "audit_unavailable".into(),
            Self::Unsupported { .. } => "unsupported".into(),
        }
    }

    pub fn to_value(&self) -> Value {
        json!({"error": {"code": self.code(), "message": self.to_string(), "detail": self}})
    }
}

impl From<ExperimentError> for ToolError {
    fn from(e: ExperimentError) -> Self {
        Self::Experiment(e)
    }
}

/// A successful call: structured value plus a short text for models.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolOutcome {
    pub value: Value,
    pub text: String,
}

/// A tool's public description.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    pub policy: ToolPolicy,
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
}

/// Network operations that live in the engine crate (SONATA import,
/// morphology). Absent in builds without them.
pub trait NetworkOps: Send + Sync + 'static {
    /// Reads a SONATA circuit's summary (no data).
    fn inspect_sonata<'a>(
        &'a self,
        tenant: &'a str,
        request: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
    /// Starts an import job; returns its id and progress.
    fn import_sonata<'a>(
        &'a self,
        tenant: &'a str,
        request: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
    fn import_status<'a>(
        &'a self,
        tenant: &'a str,
        import_id: &'a str,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
    /// Morphology and metrics of neurons of a network.
    fn morphology<'a>(
        &'a self,
        tenant: &'a str,
        request: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
}

/// A recorded proposal (network creation or growth, shared-brain change).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProposalRecord {
    pub id: String,
    pub tenant: String,
    pub principal: String,
    pub kind: String,
    pub summary: String,
    pub detail: Value,
    pub ts: String,
}

/// Proposals kept per account (the oldest are dropped).
pub const PROPOSALS_PER_TENANT: usize = 200;

/// Proposals for people to review, bounded per account so that one
/// account's proposals never push out another's.
#[derive(Debug, Default)]
pub struct ProposalLog {
    entries: Mutex<HashMap<String, VecDeque<ProposalRecord>>>,
}

impl ProposalLog {
    pub fn push(&self, record: ProposalRecord) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let tenant = entries.entry(record.tenant.clone()).or_default();
        if tenant.len() >= PROPOSALS_PER_TENANT {
            tenant.pop_front();
        }
        tenant.push_back(record);
    }

    /// One account's proposals, or every account's (operators).
    pub fn list(&self, tenant: Option<&str>) -> Vec<ProposalRecord> {
        let entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        match tenant {
            Some(tenant) => entries
                .get(tenant)
                .map(|q| q.iter().cloned().collect())
                .unwrap_or_default(),
            None => entries.values().flatten().cloned().collect(),
        }
    }
}

/// What tools act on.
#[derive(Clone)]
pub struct ToolContext {
    pub service: ExperimentService,
    pub forms: Arc<FormStore>,
    pub approvals: Arc<ApprovalVerifier>,
    pub auditor: Arc<Auditor>,
    pub networks: Option<Arc<dyn NetworkOps>>,
    pub proposals: Arc<ProposalLog>,
}

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetworkArgs {
    /// `{"kind": "workspace", "workspace_id": ...}`, `{"kind": "template",
    /// "template": ...}` or `{"kind": "imported", "import_id": ...}`.
    network: NetworkRef,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LibraryArgs {
    /// One of `templates`, `bodies`, `worlds`, `protocols`, `examples`;
    /// unset returns everything but the examples.
    #[serde(default)]
    section: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SpecArgs {
    /// The experiment spec (see the `experiment_schema` tool).
    spec: Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SubmitArgs {
    spec: Value,
    /// The `digest` of the estimate the person confirmed (from
    /// `experiment_estimate`). If the estimate changed, the call fails and
    /// the person must confirm again.
    confirm_estimate_digest: String,
    /// Retries with the same key return the first submission.
    #[serde(default)]
    idempotency_key: Option<String>,
    /// Required only for the real robot: the approval token a person
    /// issued in the AARNN web UI for this exact submission.
    #[serde(default)]
    approval_token: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExperimentArgs {
    experiment_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ResultsArgs {
    experiment_id: String,
    /// Include raw recordings (spikes, traces). Large; values per series
    /// are capped by `max_values`.
    #[serde(default)]
    include_data: bool,
    #[serde(default)]
    max_values: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FormArgs {
    /// Form id (one per chat or task); `default` if unset.
    #[serde(default)]
    form_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FormProposeArgs {
    #[serde(default)]
    form_id: Option<String>,
    /// The form version the patches were written against.
    base_version: u64,
    /// RFC 6902 JSON Patch operations on the form document.
    patches: Vec<PatchOp>,
    /// One sentence for the person: what the change does and why.
    #[serde(default)]
    rationale: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AnalyticsArgs {
    experiment_id: String,
    /// One analysis block, as in the spec's `analyses`.
    analysis: Analysis,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetworkCreateArgs {
    /// Library template id.
    template: String,
    name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NetworkGrowArgs {
    workspace_id: String,
    /// Simulated development time, ms.
    duration_ms: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SonataArgs {
    /// The importer request: `config_path` (relative to the server's
    /// SONATA root) and optional `node_set`, `populations`, `max_cells`,
    /// `species`, `fidelity`, ...
    request: Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SonataImportArgs {
    request: Value,
    /// The person confirmed the import (it uses compute and storage).
    confirmed: bool,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportStatusArgs {
    import_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MorphologyArgs {
    network: NetworkRef,
    /// Neuron indices within a population (`sensory`, `hidden`, `output`).
    #[serde(default)]
    population: Option<String>,
    #[serde(default)]
    ids: Vec<u32>,
    /// Return metrics only (lengths, branch counts, topology class).
    #[serde(default)]
    metrics_only: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SharedBrainProposeArgs {
    /// What should change on the shared brain, and why.
    summary: String,
    /// An optional experiment spec to run on a copy first.
    #[serde(default)]
    spec: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AdminCancelArgs {
    tenant: String,
    experiment_id: String,
    approval_token: String,
}

fn schema_of<T: JsonSchema>() -> Value {
    let mut value = schemars::schema_for!(T).to_value();
    if let Some(object) = value.as_object_mut() {
        object.remove("$schema");
        object.remove("title");
    }
    value
}

fn internal(message: String) -> ToolError {
    ToolError::Experiment(ExperimentError::Internal { message })
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    let args = if args.is_null() { json!({}) } else { args };
    serde_path_to_error_free(args)
}

fn serde_path_to_error_free<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|e| ToolError::InvalidArguments {
        message: e.to_string(),
    })
}

const fn policy(scope: Scope, risk: Risk, approval: Approval, chat_callable: bool) -> ToolPolicy {
    ToolPolicy {
        scope,
        risk,
        approval,
        chat_callable,
    }
}

const READ: ToolPolicy = policy(Scope::Observe, Risk::R0, Approval::None, true);

fn spec(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    input_schema: Value,
    policy: ToolPolicy,
) -> ToolSpec {
    let read_only = policy.risk == Risk::R0 || policy.approval == Approval::ProposeOnly;
    ToolSpec {
        name,
        title,
        description,
        input_schema,
        policy,
        read_only,
        destructive: false,
        idempotent: read_only,
    }
}

/// Every tool.
pub fn catalogue() -> Vec<ToolSpec> {
    let mut tools = vec![
        spec(
            "workspace_get_default",
            "Who am I",
            "The caller's account (tenant), scopes, default workspace and server version. A safe first call to check the connection.",
            schema_of::<NoArgs>(),
            READ,
        ),
        spec(
            "networks_list",
            "List networks",
            "The caller's networks plus the library templates and imports usable in experiments.",
            schema_of::<NoArgs>(),
            READ,
        ),
        spec(
            "network_describe",
            "Describe a network",
            "Sizes, species profile, AARNN depth, labels (cell types, regions, modalities) and node sets of one network.",
            schema_of::<NetworkArgs>(),
            READ,
        ),
        spec(
            "library_list",
            "Model library",
            "Templates, body profiles, worlds, stimulus protocols and the example gallery (plain-English requests with their specs).",
            schema_of::<LibraryArgs>(),
            READ,
        ),
        spec(
            "experiment_schema",
            "Experiment schema",
            "The experiment JSON Schema (units, limits, UI hints) and the form layout. Read it before writing a spec.",
            schema_of::<NoArgs>(),
            READ,
        ),
        spec(
            "experiment_validate",
            "Validate a spec",
            "Checks a spec against the schema, its network and the executor. Returns typed issues with JSON-pointer paths. Runs nothing.",
            schema_of::<SpecArgs>(),
            READ,
        ),
        spec(
            "experiment_estimate",
            "Estimate a spec",
            "Validates a spec and estimates CPU, GPU and wall time, memory, results size and credits. Show the plain-English estimate to the person and wait for their explicit confirmation before submitting. Runs nothing.",
            schema_of::<SpecArgs>(),
            READ,
        ),
        spec(
            "experiment_form_get",
            "Read the experiment form",
            "The form the person is editing (getstate): its JSON, version, validation and any pending proposal.",
            schema_of::<FormArgs>(),
            READ,
        ),
        spec(
            "experiment_form_propose",
            "Propose a form change",
            "Proposes RFC 6902 JSON Patch operations on the form (editstate). Nothing changes until the person accepts the diff in the UI.",
            schema_of::<FormProposeArgs>(),
            policy(Scope::Use, Risk::R0, Approval::ProposeOnly, true),
        ),
        spec(
            "experiment_form_validate",
            "Validate the form",
            "Validates the form's current content (validatestate).",
            schema_of::<FormArgs>(),
            READ,
        ),
        spec(
            "experiment_submit",
            "Run an experiment",
            "Submits a campaign the person confirmed. Needs the digest of the confirmed estimate. Runs on the caller's own isolated network copies, never on the shared brain. Real-robot runs also need a person's approval token.",
            schema_of::<SubmitArgs>(),
            policy(Scope::Use, Risk::R1, Approval::Confirm, false),
        ),
        spec(
            "experiment_status",
            "Experiment status",
            "State and per-run progress. Poll this; never wait in a loop inside one call.",
            schema_of::<ExperimentArgs>(),
            READ,
        ),
        spec(
            "experiment_list",
            "List experiments",
            "The caller's experiments, newest first.",
            schema_of::<NoArgs>(),
            READ,
        ),
        spec(
            "experiment_cancel",
            "Cancel an experiment",
            "Stops queued and running runs of one of the caller's experiments.",
            schema_of::<ExperimentArgs>(),
            policy(Scope::Use, Risk::R1, Approval::None, false),
        ),
        spec(
            "experiment_results",
            "Experiment results",
            "Analyses, per-run statistics and provenance; raw recordings with include_data (capped).",
            schema_of::<ResultsArgs>(),
            READ,
        ),
        spec(
            "experiment_summarise",
            "Summarise results",
            "The plain-English summary computed from the data (not written by a model).",
            schema_of::<ExperimentArgs>(),
            READ,
        ),
        spec(
            "analytics_query",
            "Analyse results",
            "Runs one more analysis (firing rates, ISI, PSTH, scan curve, response comparison, neuromodulators) over a finished experiment's recordings.",
            schema_of::<AnalyticsArgs>(),
            READ,
        ),
        spec(
            "usage_get",
            "Credits and usage",
            "The caller's CPU time by node class, runs and estimated credits. No payments are taken here.",
            schema_of::<NoArgs>(),
            READ,
        ),
        spec(
            "network_create",
            "Propose a network",
            "Proposes creating a persistent network from a template. Records the proposal for the person to approve in the UI; creates nothing. (Experiments can use templates directly.)",
            schema_of::<NetworkCreateArgs>(),
            policy(Scope::Use, Risk::R1, Approval::ProposeOnly, true),
        ),
        spec(
            "network_grow",
            "Propose growth",
            "Proposes a development period for one of the caller's networks. Records the proposal; to grow a copy now, use an experiment with development_ms.",
            schema_of::<NetworkGrowArgs>(),
            policy(Scope::Use, Risk::R1, Approval::ProposeOnly, true),
        ),
        spec(
            "network_inspect_sonata",
            "Inspect a SONATA circuit",
            "Summarises a SONATA circuit under the server's import root (populations, node sets, sizes) without reading data.",
            schema_of::<SonataArgs>(),
            READ,
        ),
        spec(
            "network_import_sonata",
            "Import a SONATA circuit",
            "Starts importing a SONATA circuit into the caller's imports (biomimetic topology per species). Uses compute; needs the person's confirmation.",
            schema_of::<SonataImportArgs>(),
            policy(Scope::Use, Risk::R1, Approval::Confirm, false),
        ),
        spec(
            "network_import_status",
            "Import status",
            "Progress or result of a SONATA import.",
            schema_of::<ImportStatusArgs>(),
            READ,
        ),
        spec(
            "morphology_get",
            "Neuron morphology",
            "Morphology and metrics (lengths, branch counts, topology class) of neurons of a network.",
            schema_of::<MorphologyArgs>(),
            READ,
        ),
        spec(
            "shared_brain_propose",
            "Propose a shared-brain change",
            "Records a proposal about the shared brain for the owner to review. The shared brain is never changed by agents.",
            schema_of::<SharedBrainProposeArgs>(),
            policy(Scope::Use, Risk::R1, Approval::ProposeOnly, false),
        ),
        spec(
            "runs_admin_cancel",
            "Cancel another account's experiment",
            "Operator tool: cancels any tenant's experiment. Needs aarnn:control and a person's approval token.",
            schema_of::<AdminCancelArgs>(),
            policy(Scope::Control, Risk::R2, Approval::Human, false),
        ),
    ];
    for tool in &mut tools {
        if tool.name == "experiment_cancel" || tool.name == "runs_admin_cancel" {
            tool.destructive = true;
            tool.idempotent = true;
        }
        if tool.name == "experiment_submit" || tool.name == "network_import_sonata" {
            tool.idempotent = true;
        }
    }
    tools
}

/// Read-only resources.
pub fn resources() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        (
            "aarnn://experiment/schema",
            "Experiment schema",
            "JSON Schema of the experiment spec with units, limits and UI hints",
        ),
        (
            "aarnn://experiment/form-layout",
            "Form layout",
            "Groups and blocks of the experiment form, in order",
        ),
        (
            "aarnn://library/templates",
            "Network templates",
            "Templates experiments can build",
        ),
        (
            "aarnn://library/bodies",
            "Body profiles",
            "Robot and animal bodies with sensor and motor counts and engines",
        ),
        (
            "aarnn://stimuli/protocols",
            "Stimulus protocols",
            "Electrophysiology and drive protocols as stimulus blocks",
        ),
        (
            "aarnn://experiments/examples",
            "Example gallery",
            "Plain-English requests and the specs they map to",
        ),
        (
            "aarnn://policy/tools",
            "Tool policy",
            "Scope, risk class and approval of every tool, and the hard-deny list",
        ),
    ]
}

pub fn read_resource(uri: &str) -> Option<Value> {
    Some(match uri {
        "aarnn://experiment/schema" => schema::experiment_schema().clone(),
        "aarnn://experiment/form-layout" => schema::form_layout(),
        "aarnn://library/templates" => json!(library::templates()),
        "aarnn://library/bodies" => json!(library::bodies()),
        "aarnn://stimuli/protocols" => library::protocols(),
        "aarnn://experiments/examples" => json!(library::examples()),
        "aarnn://policy/tools" => json!({
            "tools": catalogue().iter().map(|t| json!({
                "name": t.name, "scope": t.policy.scope.claim(), "risk": t.policy.risk.as_str(),
                "approval": t.policy.approval, "chat_callable": t.policy.chat_callable,
            })).collect::<Vec<_>>(),
            "hard_deny": policy::HARD_DENY,
        }),
        _ => return None,
    })
}

/// The registry.
#[derive(Clone)]
pub struct ToolRegistry {
    ctx: ToolContext,
    tools: Arc<Vec<ToolSpec>>,
}

impl ToolRegistry {
    pub fn new(ctx: ToolContext) -> Self {
        Self {
            ctx,
            tools: Arc::new(catalogue()),
        }
    }

    pub fn context(&self) -> &ToolContext {
        &self.ctx
    }

    /// Tools the caller may see.
    pub fn list(&self, caller: &Caller) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .filter(|t| policy::check(caller, t.name, &t.policy).is_ok())
            .cloned()
            .collect()
    }

    pub fn spec(&self, name: &str) -> Option<&ToolSpec> {
        self.tools.iter().find(|t| t.name == name)
    }

    fn action(
        &self,
        caller: &Caller,
        tool: &ToolSpec,
        args: &Value,
        outcome: Outcome,
    ) -> AgentAction {
        AgentAction {
            request_id: digest_value(&json!([caller.principal, tool.name, now_rfc3339(), args]))
                [7..39]
                .to_string(),
            principal: caller.principal.clone(),
            act_chain: vec![
                caller.principal.clone(),
                format!("{:?}", caller.channel).to_lowercase(),
            ],
            server: SERVER.into(),
            tool: tool.name.into(),
            args_digest: digest_value(args),
            risk: tool.policy.risk.as_str().into(),
            approval_id: None,
            outcome,
            result_digest: None,
            ts: now_rfc3339(),
        }
    }

    /// Calls a tool for `caller`.
    pub async fn call(
        &self,
        caller: &Caller,
        name: &str,
        args: Value,
    ) -> Result<ToolOutcome, ToolError> {
        let tool = self
            .spec(name)
            .ok_or_else(|| ToolError::Policy(PolicyError::UnknownTool { tool: name.into() }))?
            .clone();
        policy::check(caller, name, &tool.policy).map_err(ToolError::Policy)?;
        let audited = tool.policy.risk >= Risk::R1;
        if audited {
            self.ctx
                .auditor
                .record(
                    tool.policy.risk,
                    self.action(caller, &tool, &args, Outcome::Dispatched),
                )
                .await
                .map_err(|e| ToolError::Audit {
                    message: e.to_string(),
                })?;
        }
        let result = self.dispatch(caller, &tool, args.clone()).await;
        if audited {
            let mut action = self.action(
                caller,
                &tool,
                &args,
                if result.is_ok() {
                    Outcome::Succeeded
                } else {
                    Outcome::Failed
                },
            );
            action.result_digest = result.as_ref().ok().map(|o| digest_value(&o.value));
            // The outcome record is best effort; the dispatch record above
            // was the gate.
            let _ = self.ctx.auditor.record(Risk::R1, action).await;
        }
        result
    }

    async fn dispatch(
        &self,
        caller: &Caller,
        tool: &ToolSpec,
        args: Value,
    ) -> Result<ToolOutcome, ToolError> {
        let tenant = caller.tenant.as_str();
        let service = &self.ctx.service;
        let policy = service.config().policy;
        match tool.name {
            "workspace_get_default" => {
                let _: NoArgs = parse(args)?;
                let networks = service.list_networks(tenant).await.unwrap_or_default();
                let value = json!({
                    "tenant": tenant,
                    "principal": caller.principal,
                    "scopes": caller.scopes.iter().map(|s| s.claim()).collect::<Vec<_>>(),
                    "default_workspace": networks.first().map(|n| n.id.clone()),
                    "server": SERVER,
                    "server_version": env!("CARGO_PKG_VERSION"),
                    "executor": service.capabilities().executor,
                });
                Ok(ToolOutcome {
                    text: format!(
                        "Connected to AARNN as {} (tenant {tenant}).",
                        caller.principal
                    ),
                    value,
                })
            }
            "networks_list" => {
                let _: NoArgs = parse(args)?;
                let networks = service.list_networks(tenant).await?;
                let text = format!(
                    "{} network(s) and {} templates.",
                    networks.len(),
                    library::templates().len()
                );
                Ok(ToolOutcome {
                    value: json!({"networks": networks, "templates": library::templates()}),
                    text,
                })
            }
            "network_describe" => {
                let args: NetworkArgs = parse(args)?;
                let network = service.describe_network(tenant, &args.network).await?;
                Ok(ToolOutcome {
                    text: format!(
                        "{}: {} neurons ({} sensory, {} hidden in {} layers, {} output), depth {}.",
                        network.name,
                        network.neurons(),
                        network.sensory,
                        network.hidden(),
                        network.hidden_layers.len(),
                        network.output,
                        network.aarnn_depth
                    ),
                    value: json!(network),
                })
            }
            "library_list" => {
                let args: LibraryArgs = parse(args)?;
                let value = match args.section.as_deref() {
                    Some("templates") => json!(library::templates()),
                    Some("bodies") => json!(library::bodies()),
                    Some("worlds") => {
                        json!({"generic": library::GENERIC_WORLDS, "per_body": library::bodies().iter().map(|b| (b.id.clone(), b.worlds.clone())).collect::<BTreeMap<_, _>>()})
                    }
                    Some("protocols") => library::protocols(),
                    Some("examples") => json!(library::examples()),
                    Some(other) => {
                        return Err(ToolError::InvalidArguments {
                            message: format!("unknown section `{other}`"),
                        });
                    }
                    None => library::catalogue(),
                };
                Ok(ToolOutcome {
                    value,
                    text: "Library listed.".into(),
                })
            }
            "experiment_schema" => {
                let _: NoArgs = parse(args)?;
                Ok(ToolOutcome {
                    value: json!({"schema": schema::experiment_schema(), "form_layout": schema::form_layout()}),
                    text: "Experiment schema (aarnn.experiment/v1).".into(),
                })
            }
            "experiment_validate" | "experiment_estimate" => {
                let args: SpecArgs = parse(args)?;
                let assessment = service.assess_value(tenant, &args.spec).await;
                let errors = assessment.report.errors().count();
                let mut text = if assessment.report.valid {
                    format!("Valid: {} run(s).", assessment.report.runs.unwrap_or(0))
                } else {
                    format!("Not valid: {errors} error(s); fix them and validate again.")
                };
                let value = if tool.name == "experiment_estimate" {
                    if let Some(estimate) = &assessment.estimate_text {
                        text.push_str(&format!(
                            " Estimate: {estimate}. Ask the person to confirm before submitting."
                        ));
                    }
                    json!({
                        "report": assessment.report,
                        "estimate": assessment.estimate,
                        "estimate_text": assessment.estimate_text,
                        "network": assessment.network,
                    })
                } else {
                    json!({"report": assessment.report, "network": assessment.network})
                };
                Ok(ToolOutcome { value, text })
            }
            "experiment_form_get" | "experiment_form_validate" => {
                let args: FormArgs = parse(args)?;
                let form_id = args.form_id.unwrap_or_else(|| "default".into());
                let view = self.ctx.forms.get(tenant, &form_id, &policy);
                Ok(ToolOutcome {
                    text: format!(
                        "Form `{form_id}` version {}: {}.",
                        view.version,
                        if view.report.valid {
                            "valid"
                        } else {
                            "has issues"
                        }
                    ),
                    value: json!(view),
                })
            }
            "experiment_form_propose" => {
                let args: FormProposeArgs = parse(args)?;
                let form_id = args.form_id.unwrap_or_else(|| "default".into());
                self.ctx.forms.get(tenant, &form_id, &policy);
                let proposal = self
                    .ctx
                    .forms
                    .propose(
                        tenant,
                        &form_id,
                        args.base_version,
                        args.patches,
                        args.rationale,
                        &policy,
                    )
                    .map_err(ToolError::Form)?;
                Ok(ToolOutcome {
                    text: format!(
                        "Proposed {} change(s); the person must accept them in the form. {}",
                        proposal.changes.len(),
                        if proposal.report.valid {
                            "The result validates."
                        } else {
                            "The result still has validation issues."
                        }
                    ),
                    value: json!(proposal),
                })
            }
            "experiment_submit" => {
                let args: SubmitArgs = parse(args)?;
                let (spec, report) =
                    aarnn_experiment::validate::validate_value(&args.spec, &policy);
                let spec = spec.ok_or(ToolError::Experiment(ExperimentError::InvalidSpec {
                    report,
                }))?;
                let physical = spec
                    .embodiment
                    .as_ref()
                    .is_some_and(|e| e.engine.is_physical());
                let mut reservation = None;
                let raw = json!({"spec": args.spec, "confirm_estimate_digest": args.confirm_estimate_digest});
                if physical {
                    // Risk class R5: a person approves this exact
                    // submission for this session. The approval is held
                    // while the service checks the estimate and queues the
                    // runs, and used up only if that succeeds.
                    let op = op_hash("experiment_submit", &raw, tenant);
                    let held = self
                        .ctx
                        .approvals
                        .reserve(
                            args.approval_token.as_deref(),
                            &op,
                            caller.session.as_deref(),
                            &caller.principal,
                        )
                        .map_err(ToolError::Approval)?;
                    let mut action = self.action(caller, tool, &raw, Outcome::ApprovalGranted);
                    action.risk = Risk::R5.as_str().into();
                    action.approval_id = Some(held.approved().approval_id.clone());
                    self.ctx
                        .auditor
                        .record(Risk::R5, action)
                        .await
                        .map_err(|e| ToolError::Audit {
                            message: e.to_string(),
                        })?;
                    reservation = Some(held);
                }
                let receipt = service
                    .submit(
                        tenant,
                        SubmitRequest {
                            spec,
                            estimate_digest: args.confirm_estimate_digest,
                            idempotency_key: args.idempotency_key,
                            physical_approval: reservation
                                .as_ref()
                                .map(|held| held.approved().approval_id.clone()),
                        },
                    )
                    .await?;
                if let Some(held) = reservation {
                    let approved = held.commit();
                    let mut action = self.action(caller, tool, &raw, Outcome::ApprovalConsumed);
                    action.risk = Risk::R5.as_str().into();
                    action.approval_id = Some(approved.approval_id);
                    // The runs are queued; this record is durable but no
                    // longer a gate.
                    let _ = self.ctx.auditor.record(Risk::R1, action).await;
                }
                Ok(ToolOutcome {
                    text: format!(
                        "Submitted {} ({} run(s), {:.4} credits estimated). Poll experiment_status.",
                        receipt.experiment_id, receipt.estimate.runs, receipt.estimate.credits
                    ),
                    value: json!(receipt),
                })
            }
            "experiment_status" => {
                let args: ExperimentArgs = parse(args)?;
                let status = service.status(tenant, &args.experiment_id)?;
                Ok(ToolOutcome {
                    text: format!(
                        "{} is {:?}: {}/{} runs done ({:.0} %).",
                        status.id,
                        status.state,
                        status.runs_done,
                        status.runs_total,
                        100.0 * status.fraction_done
                    )
                    .to_lowercase(),
                    value: json!(status),
                })
            }
            "experiment_list" => {
                let _: NoArgs = parse(args)?;
                let list = service.list(tenant);
                Ok(ToolOutcome {
                    text: format!("{} experiment(s).", list.len()),
                    value: json!({"experiments": list}),
                })
            }
            "experiment_cancel" => {
                let args: ExperimentArgs = parse(args)?;
                let status = service.cancel(tenant, &args.experiment_id)?;
                Ok(ToolOutcome {
                    text: format!("{} cancelled.", status.id),
                    value: json!(status),
                })
            }
            "experiment_results" => {
                let args: ResultsArgs = parse(args)?;
                // Series are cut while they are copied (only the kept
                // values are copied), and the copy is serialised on the
                // blocking pool, never on an async worker.
                let (results, truncated) = if args.include_data {
                    let max = args.max_values.unwrap_or(2000).clamp(10, 100_000) as usize;
                    service
                        .results_preview(tenant, &args.experiment_id, max)
                        .await?
                } else {
                    (
                        service.results(tenant, &args.experiment_id, false).await?,
                        false,
                    )
                };
                let text = results
                    .summary
                    .clone()
                    .unwrap_or_else(|| format!("{:?}; no results yet.", results.status.state));
                let mut value = tokio::task::spawn_blocking(move || serde_json::to_value(results))
                    .await
                    .map_err(|e| internal(e.to_string()))?
                    .map_err(|e| internal(e.to_string()))?;
                if truncated {
                    value["truncated"] = json!(true);
                }
                Ok(ToolOutcome { text, value })
            }
            "experiment_summarise" => {
                let args: ExperimentArgs = parse(args)?;
                let results = service.results(tenant, &args.experiment_id, false).await?;
                let summary = results.summary.unwrap_or_else(|| "No results yet.".into());
                Ok(ToolOutcome {
                    value: json!({"summary": summary, "status": results.status}),
                    text: summary,
                })
            }
            "analytics_query" => {
                let args: AnalyticsArgs = parse(args)?;
                // Validated against the schema bounds and the run length,
                // then computed on a blocking thread.
                let (analysis, summary) = service
                    .analyse_extra(tenant, &args.experiment_id, args.analysis)
                    .await
                    .map_err(|e| match e {
                        ExperimentError::InvalidSpec { report } => ToolError::InvalidArguments {
                            message: report
                                .errors()
                                .map(|i| format!("{}: {}", i.path, i.message))
                                .collect::<Vec<_>>()
                                .join("; "),
                        },
                        other => ToolError::Experiment(other),
                    })?;
                Ok(ToolOutcome {
                    value: json!({"analysis": analysis, "summary": summary}),
                    text: summary,
                })
            }
            "usage_get" => {
                let _: NoArgs = parse(args)?;
                let usage = service.usage(tenant);
                Ok(ToolOutcome {
                    text: format!(
                        "{} run(s) completed, {:.4} credits estimated so far. No payments are taken by this service.",
                        usage.runs_completed, usage.credits_estimated
                    ),
                    value: json!(usage),
                })
            }
            "network_create" | "network_grow" | "shared_brain_propose" => {
                let (kind, summary, detail) = match tool.name {
                    "network_create" => {
                        let args: NetworkCreateArgs = parse(args)?;
                        if library::template(&args.template).is_none() {
                            return Err(ToolError::InvalidArguments {
                                message: format!("unknown template `{}`", args.template),
                            });
                        }
                        (
                            "network_create",
                            format!(
                                "create network `{}` from template `{}`",
                                args.name, args.template
                            ),
                            json!({"template": args.template, "name": args.name}),
                        )
                    }
                    "network_grow" => {
                        let args: NetworkGrowArgs = parse(args)?;
                        if !(0.0..=aarnn_experiment::limits::DEVELOPMENT_MS.max)
                            .contains(&args.duration_ms)
                        {
                            return Err(ToolError::InvalidArguments {
                                message: "duration_ms is out of range".into(),
                            });
                        }
                        (
                            "network_grow",
                            format!("grow `{}` for {} ms", args.workspace_id, args.duration_ms),
                            json!({"workspace_id": args.workspace_id, "duration_ms": args.duration_ms}),
                        )
                    }
                    _ => {
                        let args: SharedBrainProposeArgs = parse(args)?;
                        let mut detail = json!({"summary": args.summary});
                        if let Some(spec) = args.spec {
                            let (_, report) =
                                aarnn_experiment::validate::validate_value(&spec, &policy);
                            detail["spec"] = spec;
                            detail["report"] = json!(report);
                        }
                        (
                            "shared_brain",
                            args.summary
                                .chars()
                                .take(aarnn_experiment::limits::MAX_TEXT_LEN)
                                .collect(),
                            detail,
                        )
                    }
                };
                let record = ProposalRecord {
                    id: format!(
                        "pro-{}",
                        &digest_value(&json!([tenant, kind, now_rfc3339(), detail]))[7..23]
                    ),
                    tenant: tenant.into(),
                    principal: caller.principal.clone(),
                    kind: kind.into(),
                    summary: summary.clone(),
                    detail,
                    ts: now_rfc3339(),
                };
                self.ctx.proposals.push(record.clone());
                Ok(ToolOutcome {
                    text: format!(
                        "Recorded proposal {}: {summary}. Nothing has changed; a person must act on it.",
                        record.id
                    ),
                    value: json!(record),
                })
            }
            "network_inspect_sonata"
            | "network_import_sonata"
            | "network_import_status"
            | "morphology_get" => {
                let Some(ops) = &self.ctx.networks else {
                    return Err(ToolError::Unsupported {
                        message: "network import and morphology are not available on this server"
                            .into(),
                    });
                };
                let value = match tool.name {
                    "network_inspect_sonata" => {
                        let args: SonataArgs = parse(args)?;
                        ops.inspect_sonata(tenant, &args.request).await?
                    }
                    "network_import_sonata" => {
                        let args: SonataImportArgs = parse(args)?;
                        if !args.confirmed {
                            return Err(ToolError::Approval(ApprovalError::Missing {
                                session: None,
                            }));
                        }
                        let mut request = args.request;
                        if let (Some(key), Some(map)) =
                            (args.idempotency_key, request.as_object_mut())
                        {
                            map.insert("idempotency_key".into(), json!(key));
                        }
                        ops.import_sonata(tenant, &request).await?
                    }
                    "network_import_status" => {
                        let args: ImportStatusArgs = parse(args)?;
                        ops.import_status(tenant, &args.import_id).await?
                    }
                    _ => {
                        let args: MorphologyArgs = parse(args)?;
                        ops.morphology(
                            tenant,
                            &json!({"network": args.network, "population": args.population, "ids": args.ids, "metrics_only": args.metrics_only}),
                        )
                        .await?
                    }
                };
                Ok(ToolOutcome {
                    text: format!("{} done.", tool.title),
                    value,
                })
            }
            "runs_admin_cancel" => {
                let args: AdminCancelArgs = parse(args)?;
                let raw = json!({"tenant": args.tenant, "experiment_id": args.experiment_id});
                let op = op_hash("runs_admin_cancel", &raw, &args.tenant);
                let held = self
                    .ctx
                    .approvals
                    .reserve(
                        Some(&args.approval_token),
                        &op,
                        caller.session.as_deref(),
                        &caller.principal,
                    )
                    .map_err(ToolError::Approval)?;
                // An experiment that is not there leaves the approval unused.
                let status = service.cancel(&args.tenant, &args.experiment_id)?;
                let approved = held.commit();
                Ok(ToolOutcome {
                    text: format!(
                        "{} cancelled (approval {}).",
                        status.id, approved.approval_id
                    ),
                    value: json!(status),
                })
            }
            other => Err(ToolError::Policy(PolicyError::UnknownTool {
                tool: other.into(),
            })),
        }
    }
}
