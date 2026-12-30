// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Intelligence and signals from the rest of the estate, each off unless
//! configured, each bounded and never on the request path:
//!
//! - **Gail** (`/v1/chat/completions`, model `gail-auto`) as an adviser:
//!   proposes parameter regions to test, critiques a Pareto front and
//!   explains it in plain words. Its answers are hypotheses: every proposal
//!   is checked against the registry's bounds and then run by the harness;
//!   its text is shown as LLM commentary, never as evidence. It is called
//!   only when Gail is idle (`/v1/status/orchestration` shows nothing in
//!   flight or waiting), at most once an hour and a dozen times a day by
//!   default, with a small `max_tokens`, and never with words Gail's
//!   classifier routes to the trading pool.
//! - **Conductor** (`POST /api/v1/work-items`): files a human-only work item
//!   for a decision AMES may not take (a hardware window).
//! - **Prometheus**: hosts with a firing `HostMemory*` or `HostOomKills`
//!   alert get no job.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::registry::{KernelSpec, Params, Registry};

/// Words Gail's workload classifier sends to the trading pool
/// (gail/src/orchestration.rs `classify_workload_with_context`). A prompt
/// containing one is never sent.
pub const TRADING_MARKERS: &[&str] = &[
    "trading",
    "advisory",
    "buy/hold/sell",
    "buy_hold_sell",
    "target_symbol",
    "market data",
    "octobot",
];

fn read_token(path: &PathBuf) -> Result<String, String> {
    let t = std::fs::read_to_string(path).map_err(|e| format!("token file: {e}"))?;
    let t = t.trim().to_string();
    if t.is_empty() {
        return Err("token file is empty".into());
    }
    Ok(t)
}

fn clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(max)
        .collect()
}

// ---------------------------------------------------------------- Gail

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GailConfig {
    pub url: String,
    pub token_file: PathBuf,
    pub model: String,
    pub min_interval_s: f64,
    pub max_per_day: u32,
    pub max_tokens: u32,
    pub timeout_s: f64,
    /// Requests in flight or waiting in Gail above which AMES does not ask.
    pub max_load: u64,
}

impl GailConfig {
    pub fn new(url: impl Into<String>, token_file: PathBuf) -> Self {
        Self {
            url: url.into(),
            token_file,
            model: "gail-auto".into(),
            min_interval_s: 3600.0,
            max_per_day: 12,
            max_tokens: 1200,
            timeout_s: 120.0,
            max_load: 0,
        }
    }
}

/// A checked proposal from the adviser.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub params: Params,
    pub hypothesis: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdviserReply {
    pub kernel: String,
    pub proposals: Vec<Proposal>,
    /// Proposals refused (out of bounds, unknown parameters), with why.
    pub refused: Vec<String>,
    pub critique: String,
    pub explanation: String,
    pub model: String,
}

/// The prompt for one kernel: its parameters and bounds, the contexts
/// tested, and the best candidates so far with both verdicts.
pub fn prompt(k: &KernelSpec, tested: &[String], front: &[Value]) -> (String, String) {
    let system = "You review analogue circuit designs that emulate parts of biological neurons \
                  on a field-programmable analogue array. Answer with one JSON object only."
        .to_string();
    let params: Vec<Value> = k
        .params
        .iter()
        .map(|p| json!({"name": p.name, "labels": p.labels, "default": p.default, "min": p.min, "max": p.max}))
        .collect();
    let user = format!(
        "Kernel: {} ({}).\n\
         Parameters (values must stay within min and max): {}\n\
         Parameter sets already simulated: {}\n\
         Best candidates so far (functional verdict = input/output behaviour; biological \
         verdict = dynamics within tolerance of the reference; never treat a functional-only \
         design as biological): {}\n\
         Reply with JSON: {{\"proposals\": [{{\"params\": {{name: [values]}}, \"hypothesis\": \
         text}}] (at most 3 untested, biologically plausible parameter sets most likely to \
         change the verdicts or the packing), \"critique\": text (what the front shows and \
         what it misses), \"explanation\": text (two or three plain sentences for an \
         engineer)}}.",
        k.id,
        k.description,
        Value::Array(params),
        serde_json::to_string(tested).unwrap_or_default(),
        Value::Array(front.to_vec()),
    );
    (system, user)
}

/// True when the text would be routed to Gail's trading pool.
pub fn routes_to_trading(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    TRADING_MARKERS.iter().any(|m| t.contains(m))
}

/// The answer's JSON content, checked against the registry.
pub fn parse_reply(
    reg: &Registry,
    kernel: &str,
    content: &str,
    model: &str,
) -> Result<AdviserReply, String> {
    let k = reg.kernel(kernel).ok_or("unknown kernel")?;
    let start = content.find('{').ok_or("no JSON object in the answer")?;
    let end = content.rfind('}').ok_or("no JSON object in the answer")?;
    if end < start {
        return Err("no JSON object in the answer".into());
    }
    let v: Value = serde_json::from_str(&content[start..=end])
        .map_err(|e| format!("answer is not JSON: {e}"))?;
    let mut proposals = Vec::new();
    let mut refused = Vec::new();
    for p in v["proposals"].as_array().into_iter().flatten().take(3) {
        let mut params = Params::new();
        let mut ok = true;
        if let Some(obj) = p["params"].as_object() {
            for (name, vals) in obj {
                let vals: Option<Vec<f64>> = match vals {
                    Value::Array(a) => a.iter().map(Value::as_f64).collect(),
                    Value::Number(n) => n.as_f64().map(|x| vec![x]),
                    _ => None,
                };
                match vals {
                    Some(v) if v.len() <= 8 => {
                        params.insert(clean(name, 64), v);
                    }
                    _ => ok = false,
                }
            }
        } else {
            ok = false;
        }
        let hypothesis = clean(p["hypothesis"].as_str().unwrap_or(""), 600);
        if !ok {
            refused.push("malformed parameters".into());
            continue;
        }
        match k.complete(&params) {
            Ok(full) => proposals.push(Proposal {
                params: full,
                hypothesis,
            }),
            Err(e) => refused.push(e),
        }
    }
    Ok(AdviserReply {
        kernel: kernel.into(),
        proposals,
        refused,
        critique: clean(v["critique"].as_str().unwrap_or(""), 2000),
        explanation: clean(v["explanation"].as_str().unwrap_or(""), 2000),
        model: clean(model, 128),
    })
}

/// Requests in flight or waiting across Gail's candidates.
pub fn gail_load(status: &Value) -> u64 {
    status["dispatch_load"]["candidates"]
        .as_object()
        .map(|m| {
            m.values()
                .map(|c| c["in_flight"].as_u64().unwrap_or(0) + c["waiting"].as_u64().unwrap_or(0))
                .sum()
        })
        .unwrap_or(0)
}

/// The workflow role AMES asks Gail for. Gail keeps only the providers that
/// declare the requested role (`candidate_supports_role`), and the estate's
/// providers declare `general`, `planner`, `reviewer`, `researcher` and
/// `assistant`. A design batch is planning work. An undeclared role (the
/// earlier `designer`) leaves no candidate, and Gail answers 400.
pub const GAIL_ROLE: &str = "planner";

/// Gail's reason for refusing a request, from an OpenAI-style error body
/// (`{"error": {"message": ...}}`) or a plain `{"error": "..."}`, bounded so
/// it fits a decision note.
pub fn refusal_reason(resp: &Value) -> Option<String> {
    let e = &resp["error"];
    let msg = e["message"].as_str().or_else(|| e.as_str())?;
    let msg = clean(msg, 240).trim().to_string();
    (!msg.is_empty()).then_some(msg)
}

/// Gail's stand-in answer when a provider is saturated or failing.
pub fn degraded(resp: &Value) -> bool {
    resp["gail"]["resolved_model"].as_str() == Some("degraded_safety")
        || resp["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("chatcmpl_degraded_"))
}

pub enum GailOutcome {
    Reply(AdviserReply),
    /// Not asked: Gail was busy (load), or the prompt was refused.
    Skipped(String),
    Failed(String),
}

/// One consultation: load check, then one bounded request.
pub async fn consult(
    http: &reqwest::Client,
    cfg: &GailConfig,
    reg: &Registry,
    kernel: &str,
    tested: &[String],
    front: &[Value],
) -> GailOutcome {
    let Some(k) = reg.kernel(kernel) else {
        return GailOutcome::Failed("unknown kernel".into());
    };
    let token = match read_token(&cfg.token_file) {
        Ok(t) => t,
        Err(e) => return GailOutcome::Failed(e),
    };
    let base = cfg.url.trim_end_matches('/');
    let timeout = Duration::from_secs_f64(cfg.timeout_s.clamp(5.0, 600.0));
    // Only when Gail is idle: trading advisers and the shared-brain mirror
    // come first, and an unreadable status counts as busy.
    let status = http
        .get(format!("{base}/v1/status/orchestration"))
        .bearer_auth(&token)
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let status: Value = match status {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or(Value::Null),
        Ok(r) => return GailOutcome::Skipped(format!("Gail status answered {}", r.status())),
        Err(e) => return GailOutcome::Skipped(format!("Gail status: {}", e.without_url())),
    };
    let load = gail_load(&status);
    if status.is_null() || load > cfg.max_load {
        return GailOutcome::Skipped(format!("Gail busy: {load} request(s) in flight or waiting"));
    }
    let (system, user) = prompt(k, tested, front);
    if routes_to_trading(&system) || routes_to_trading(&user) {
        return GailOutcome::Skipped("the prompt would be routed to Gail's trading pool".into());
    }
    let body = json!({
        "model": cfg.model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "max_tokens": cfg.max_tokens,
        "temperature": 0.2,
        "stream": false,
        "response_format": {"type": "json_object"},
        // Long, low-priority batch work: Gail's solver pool, one candidate.
        "workflow": "ames_design_batch",
        "role": GAIL_ROLE,
        "request_category": "ames_design",
        "metadata": {"request_profile": "ames_design"},
        "selection_mode": "fastest",
        "max_candidates": 1,
    });
    let resp = match http
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(&token)
        .timeout(timeout)
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return GailOutcome::Failed(e.without_url().to_string()),
    };
    let code = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        return GailOutcome::Failed(match refusal_reason(&v) {
            Some(why) => format!("Gail answered {code}: {why}"),
            None => format!("Gail answered {code}"),
        });
    }
    if degraded(&v) {
        return GailOutcome::Failed("Gail answered with its degraded stand-in".into());
    }
    let content = v["choices"][0]["message"]["content"].as_str().unwrap_or("");
    let model = v["gail"]["resolved_model"].as_str().unwrap_or(&cfg.model);
    match parse_reply(reg, kernel, content, model) {
        Ok(r) => GailOutcome::Reply(r),
        Err(e) => GailOutcome::Failed(e),
    }
}

// ---------------------------------------------------------------- Conductor

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConductorConfig {
    pub url: String,
    pub token_file: PathBuf,
    /// A tag Conductor's policy blocks from AI approval
    /// (`blocked_action_keywords`), so only a person decides.
    pub human_tag: String,
}

/// The work item for a decision only a person may take.
pub fn work_item(title: &str, summary: &str, tags: &[&str], plan: Value, dedupe: &str) -> Value {
    json!({
        "title": clean(title, 200),
        "summary": clean(summary, 4000),
        "target_service": "ames",
        "delivery_stage": "development",
        "status": "on_hold",
        "priority": 40,
        "admin_override": false,
        "execution_approved": false,
        "verification_required": true,
        "tags": tags,
        "plan": plan,
        "source": "ames-discovery",
        "dedupe_key": dedupe,
    })
}

/// Files it; returns Conductor's work item id.
pub async fn file_work_item(
    http: &reqwest::Client,
    cfg: &ConductorConfig,
    item: &Value,
) -> Result<String, String> {
    let token = read_token(&cfg.token_file)?;
    let r = http
        .post(format!(
            "{}/api/v1/work-items",
            cfg.url.trim_end_matches('/')
        ))
        .bearer_auth(token)
        .timeout(Duration::from_secs(15))
        .json(item)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let code = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    if !code.is_success() {
        return Err(format!(
            "Conductor answered {code}: {}",
            clean(v["error"].as_str().unwrap_or(""), 200)
        ));
    }
    v["id"]
        .as_str()
        .map(str::to_string)
        .or_else(|| v["id"].as_u64().map(|n| n.to_string()))
        .ok_or_else(|| "Conductor's answer has no id".into())
}

// ---------------------------------------------------------------- Prometheus

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrometheusConfig {
    pub url: String,
    pub token_file: Option<PathBuf>,
}

pub const MEMORY_ALERTS: &str =
    "ALERTS{alertstate=\"firing\",alertname=~\"HostMemory.*|HostOomKills\"}";

/// Hosts with a firing memory alert (label `host`, else the `instance`
/// address without its port).
pub fn alert_hosts(v: &Value) -> BTreeSet<String> {
    v["data"]["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            r["metric"]["host"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    r["metric"]["instance"]
                        .as_str()
                        .map(|i| i.split(':').next().unwrap_or(i).to_string())
                })
        })
        .map(|h| clean(&h, 128))
        .collect()
}

pub async fn memory_pressure(
    http: &reqwest::Client,
    cfg: &PrometheusConfig,
) -> Result<BTreeSet<String>, String> {
    let url = reqwest::Url::parse_with_params(
        &format!("{}/api/v1/query", cfg.url.trim_end_matches('/')),
        &[("query", MEMORY_ALERTS)],
    )
    .map_err(|e| format!("Prometheus URL: {e}"))?;
    let mut req = http.get(url).timeout(Duration::from_secs(10));
    if let Some(t) = &cfg.token_file {
        req = req.bearer_auth(read_token(t)?);
    }
    let r = req.send().await.map_err(|e| e.without_url().to_string())?;
    if !r.status().is_success() {
        return Err(format!("Prometheus answered {}", r.status()));
    }
    let v: Value = r.json().await.map_err(|e| e.to_string())?;
    if v["status"].as_str() != Some("success") {
        return Err("Prometheus query failed".into());
    }
    Ok(alert_hosts(&v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_for_a_role_gail_providers_declare() {
        // swarmhpc host_vars/deploy-host.yml: every Gail provider declares these
        // roles, and Gail drops the providers that lack the requested one.
        let declared = ["general", "planner", "reviewer", "researcher", "assistant"];
        assert!(declared.contains(&GAIL_ROLE), "{GAIL_ROLE}");
    }

    #[test]
    fn refusals_keep_gail_s_reason() {
        let openai = json!({"error": {"message": "no LLM providers are configured or supplied for orchestration", "type": "invalid_request_error"}});
        assert_eq!(
            refusal_reason(&openai).as_deref(),
            Some("no LLM providers are configured or supplied for orchestration")
        );
        assert_eq!(
            refusal_reason(&json!({"error": "  busy \u{7}"})).as_deref(),
            Some("busy")
        );
        assert_eq!(refusal_reason(&Value::Null), None);
        assert_eq!(refusal_reason(&json!({"error": {"message": ""}})), None);
        let long = "x".repeat(1000);
        assert_eq!(refusal_reason(&json!({"error": long})).unwrap().len(), 240);
    }

    #[test]
    fn prompts_never_reach_the_trading_pool() {
        let reg = Registry::builtin();
        for k in &reg.kernels {
            let front = vec![
                json!({"name": "cascade/16-bit/synced", "verdict": "functional_only", "worst_ratio": 1.4}),
            ];
            let (s, u) = prompt(k, &["tau_ms=200,2000".into()], &front);
            assert!(!routes_to_trading(&s) && !routes_to_trading(&u), "{}", k.id);
            // Nor to the approval lane, which is for short control calls.
            assert!(!u.to_ascii_lowercase().contains("approval"));
        }
        assert!(routes_to_trading("An advisory note"));
    }

    #[test]
    fn replies_are_checked_against_the_bounds() {
        let reg = Registry::builtin();
        let content = r#"Sure. {"proposals": [
            {"params": {"tau_ms": [400, 3000]}, "hypothesis": "slow homeostasis"},
            {"params": {"tau_ms": [5000, 3000]}, "hypothesis": "out of range"},
            {"params": {"bogus": 1}, "hypothesis": "unknown"},
            {"params": {"tau_ms": [300, 2500]}, "hypothesis": "fourth is ignored"}],
            "critique": "c\u0007", "explanation": "e"}"#;
        let r = parse_reply(&reg, "adaptive_threshold", content, "m").unwrap();
        assert_eq!(r.proposals.len(), 1);
        assert_eq!(r.proposals[0].params["tau_ms"], vec![400.0, 3000.0]);
        assert_eq!(r.refused.len(), 2);
        assert_eq!(r.critique, "c");
        assert!(parse_reply(&reg, "adaptive_threshold", "no json", "m").is_err());
    }

    #[test]
    fn load_degraded_and_alerts() {
        let s = json!({"dispatch_load": {"candidates": {"a": {"in_flight": 1, "waiting": 2}, "b": {"in_flight": 0}}}});
        assert_eq!(gail_load(&s), 3);
        assert_eq!(gail_load(&json!({})), 0);
        assert!(degraded(&json!({"id": "chatcmpl_degraded_1"})));
        assert!(degraded(
            &json!({"gail": {"resolved_model": "degraded_safety"}})
        ));
        assert!(!degraded(
            &json!({"id": "chatcmpl_x", "gail": {"resolved_model": "qwen"}})
        ));
        let p = json!({"status": "success", "data": {"result": [
            {"metric": {"alertname": "HostMemoryLow", "host": "cpu-e"}},
            {"metric": {"alertname": "HostOomKills", "instance": "192.0.2.66:9100"}}]}});
        assert_eq!(
            alert_hosts(&p),
            BTreeSet::from(["cpu-e".to_string(), "192.0.2.66".to_string()])
        );
        let item = work_item("t", "s", &["ames", "human-only"], json!({}), "ames-hil:1");
        assert_eq!(item["execution_approved"], false);
        assert_eq!(item["admin_override"], false);
    }
}
