// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The experiment chat with a scripted model, and the Gail client against
//! a local stand-in for Gail (no network).

#![cfg(feature = "mock")]

use aarnn_experiment::estimate::CostModel;
use aarnn_experiment::form::FormStore;
use aarnn_experiment::library;
use aarnn_experiment::mock::MockExecutor;
use aarnn_experiment::{ExperimentService, ServiceConfig};
use aarnn_mcp::approval::ApprovalVerifier;
use aarnn_mcp::audit::Auditor;
use aarnn_mcp::chat::scripted::ScriptedModel;
use aarnn_mcp::chat::{ChatConfig, ChatError, ChatManager, ChatRole};
use aarnn_mcp::gail::{
    ChatModel, GailClient, GailConfig, ModelError, ModelMessage, ModelReply, ModelRequest,
    ModelTool,
};
use aarnn_mcp::policy::{Caller, Channel, Scope};
use aarnn_mcp::tools::{ProposalLog, ToolContext, ToolRegistry};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn registry() -> ToolRegistry {
    let service = ExperimentService::new(
        Arc::new(MockExecutor::default()),
        ServiceConfig::default(),
        CostModel::builtin(),
    );
    ToolRegistry::new(ToolContext {
        service,
        forms: Arc::new(FormStore::default()),
        approvals: Arc::new(ApprovalVerifier::new(None)),
        auditor: Arc::new(Auditor::new(None)),
        networks: None,
        proposals: Arc::new(ProposalLog::default()),
    })
}

fn call(name: &str, arguments: Value) -> Result<ModelReply, ModelError> {
    Ok(ModelReply::ToolCall {
        name: name.into(),
        arguments,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_drafts_on_the_form_and_only_the_person_runs_it() {
    let spec = serde_json::to_value(
        library::examples()
            .into_iter()
            .find(|e| e.id == "l5_iv_curve")
            .unwrap()
            .spec,
    )
    .unwrap();
    let model = Arc::new(ScriptedModel::new(vec![
        call("library_list", json!({"section": "examples"})),
        // The model tries to run it: refused, it is a button for the person.
        call(
            "experiment_submit",
            json!({"spec": spec, "confirm_estimate_digest": "x"}),
        ),
        call("experiment_form_get", json!({})),
        // It tries another form id: the chat pins its own.
        call(
            "experiment_form_propose",
            json!({"form_id": "someone-else", "base_version": 1, "patches": [{"op": "add", "path": "", "value": spec}], "rationale": "IV curve"}),
        ),
        Ok(ModelReply::Text {
            text: "I put an IV curve on your form. Check the steps and accept.".into(),
        }),
    ]));
    let chat = ChatManager::new(registry(), Some(model.clone()), ChatConfig::default());
    let person = Caller::local("carol", Scope::Use, Channel::Http);

    let turn = chat
        .turn(&person, "s1", "IV curve of a L5 pyramidal cell")
        .await
        .unwrap();
    assert_eq!(turn.entries.first().unwrap().role, ChatRole::User);
    assert_eq!(turn.entries.last().unwrap().role, ChatRole::Assistant);
    let refused = turn
        .entries
        .iter()
        .find(|e| e.tool.as_deref() == Some("experiment_submit"))
        .unwrap();
    assert_eq!(refused.ok, Some(false));
    // The model was never offered spending tools.
    let offered: Vec<_> = model.requests.lock().unwrap()[0]
        .tools
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert!(offered.contains(&"experiment_form_propose".to_string()));
    assert!(!offered.iter().any(|t| t == "experiment_submit"
        || t == "experiment_cancel"
        || t == "shared_brain_propose"));
    // Tool output went back fenced as untrusted data.
    let second = model.requests.lock().unwrap()[1].clone();
    let fenced = second
        .messages
        .iter()
        .rev()
        .find(|m| m.content.contains("<tool_result"))
        .unwrap();
    assert!(fenced.content.contains("trust=\"untrusted\""));

    // The proposal waits for the person; nothing has changed yet.
    let pending = turn.form.pending.clone().expect("a pending proposal");
    assert_eq!(turn.form.form_id, "chat-s1");
    assert!(turn.estimate.is_none());

    // The model cannot accept or run; the person can.
    assert!(chat.accept(&person, "s1", &pending.id).is_err());
    let ui = Caller::local("carol", Scope::Use, Channel::Ui);
    let form = chat.accept(&ui, "s1", &pending.id).unwrap();
    assert!(form.report.valid, "{:?}", form.report);
    let (_, estimate, text) = chat.form(&ui, "s1").await;
    let estimate = estimate.expect("an estimate");
    assert!(text.unwrap().contains("run"));
    let run = chat
        .run(&ui, "s1", &estimate.digest, Some("once".into()), None)
        .await
        .unwrap();
    assert!(run.value["experiment_id"].is_string());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_turn_per_session_and_bounded_steps() {
    let model = Arc::new(ScriptedModel::new(vec![]).with_delay(Duration::from_millis(300)));
    let chat = Arc::new(ChatManager::new(
        registry(),
        Some(model),
        ChatConfig::default(),
    ));
    let person = Caller::local("dan", Scope::Use, Channel::Http);
    let first = {
        let chat = chat.clone();
        let person = person.clone();
        tokio::spawn(async move { chat.turn(&person, "s", "hello").await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        chat.turn(&person, "s", "again").await,
        Err(ChatError::TurnInProgress)
    );
    // Another session is not blocked.
    assert!(chat.turn(&person, "t", "hi").await.is_ok());
    assert!(first.await.unwrap().is_ok());

    // A model that never stops calling tools hits the step limit.
    let looping = Arc::new(ScriptedModel::new(
        (0..20)
            .map(|_| call("experiment_list", json!({})))
            .collect(),
    ));
    let chat = ChatManager::new(
        registry(),
        Some(looping.clone()),
        ChatConfig {
            max_steps: 3,
            ..ChatConfig::default()
        },
    );
    let turn = chat.turn(&person, "s", "loop").await.unwrap();
    assert_eq!(looping.requests.lock().unwrap().len(), 3);
    assert_eq!(turn.entries.last().unwrap().role, ChatRole::Notice);

    // No model configured: a clear error, no panic.
    let off = ChatManager::new(registry(), None, ChatConfig::default());
    assert_eq!(
        off.turn(&person, "s", "x").await,
        Err(ChatError::Model(ModelError::NotConfigured))
    );
}

/// Review finding 6: closing a chat cannot end its running turn, an
/// account has a few chats at most (counting ones being started), and a
/// chat exists only after a turn reached the model.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chats_are_bounded_per_account_and_cannot_be_closed_mid_turn() {
    let model = Arc::new(ScriptedModel::new(vec![]).with_delay(Duration::from_millis(400)));
    let chat = Arc::new(ChatManager::new(
        registry(),
        Some(model),
        ChatConfig {
            max_sessions_per_tenant: 2,
            ..ChatConfig::default()
        },
    ));
    let erin = Caller::local("erin", Scope::Use, Channel::Http);
    let turn = |session: &'static str| {
        let chat = chat.clone();
        let erin = erin.clone();
        tokio::spawn(async move { chat.turn(&erin, session, "hello").await })
    };
    let first = turn("a");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(chat.close(&erin, "a"), Err(ChatError::TurnInProgress));
    assert_eq!(
        chat.turn(&erin, "a", "again").await,
        Err(ChatError::TurnInProgress),
        "close-then-post cannot start a second turn"
    );
    let second = turn("b");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        chat.turn(&erin, "c", "more").await,
        Err(ChatError::TooManySessions),
        "two chats being started already use the allowance"
    );
    let fay = Caller::local("fay", Scope::Use, Channel::Http);
    assert!(chat.turn(&fay, "c", "mine").await.is_ok());
    assert!(first.await.unwrap().is_ok());
    assert!(second.await.unwrap().is_ok());
    assert_eq!(
        chat.turn(&erin, "c", "more").await,
        Err(ChatError::TooManySessions)
    );
    assert!(chat.close(&erin, "a").is_ok());
    assert!(chat.turn(&erin, "c", "now").await.is_ok());

    // A turn that never reached the model leaves no chat behind.
    let failing = ChatManager::new(
        registry(),
        Some(Arc::new(ScriptedModel::new(vec![Err(
            ModelError::Unavailable {
                message: "down".into(),
            },
        )]))),
        ChatConfig {
            max_sessions_per_tenant: 1,
            ..ChatConfig::default()
        },
    );
    assert!(failing.turn(&erin, "x", "hi").await.is_err());
    assert!(failing.history(&erin, "x").is_empty());
    assert!(
        failing.turn(&erin, "y", "hi").await.is_ok(),
        "the failed turn did not take the only chat"
    );
    assert!(ChatConfig::default().idle_timeout <= Duration::from_secs(30 * 60));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gail_client_sends_gail_auto_and_backs_off() {
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    #[derive(Clone, Default)]
    struct Seen {
        bodies: Arc<std::sync::Mutex<Vec<Value>>>,
        calls: Arc<AtomicUsize>,
    }
    async fn completions(
        State(seen): State<Seen>,
        axum::Json(body): axum::Json<Value>,
    ) -> axum::response::Response {
        let n = seen.calls.fetch_add(1, Ordering::SeqCst);
        seen.bodies.lock().unwrap().push(body);
        if n == 2 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "7")],
                "busy",
            )
                .into_response();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        axum::Json(json!({
            "id": "chatcmpl_x", "model": "gail-auto",
            "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {"role": "assistant", "content": null,
                "tool_calls": [{"id": "c", "type": "function", "function": {"name": "library_list", "arguments": "{\"section\":\"bodies\"}"}}]}}],
            "gail": {"resolved_model": "qwen-large"}
        }))
        .into_response()
    }
    let seen = Seen::default();
    let app = axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(completions))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = Arc::new(
        GailClient::new(GailConfig {
            url: format!("http://{addr}"),
            token: Some("t".into()),
            token_file: None,
            model: "gail-auto".into(),
            max_in_flight: 1,
            timeout: Duration::from_secs(5),
            max_tokens: 1024,
        })
        .unwrap(),
    );
    let request = ModelRequest {
        session: "s".into(),
        messages: vec![ModelMessage::new("user", "which bodies?")],
        tools: vec![ModelTool {
            name: "library_list".into(),
            description: "d".into(),
            parameters: json!({"type": "object"}),
        }],
    };
    // Two at once with one slot: the second is refused at once, not queued.
    let (a, b) = tokio::join!(client.step(request.clone()), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        client.step(request.clone()).await
    });
    let step = a.unwrap();
    assert_eq!(step.model.as_deref(), Some("qwen-large"));
    assert!(matches!(step.reply, ModelReply::ToolCall { ref name, .. } if name == "library_list"));
    assert_eq!(b, Err(ModelError::Busy { retry_after_s: 5 }));

    let body = seen.bodies.lock().unwrap()[0].clone();
    assert_eq!(body["model"], "gail-auto");
    assert_eq!(body["workflow"], "aarnn_experiment_chat");
    assert_eq!(body["tools"][0]["function"]["name"], "library_list");

    // Gail's own backpressure is passed on.
    client.step(request.clone()).await.unwrap();
    assert_eq!(
        client.step(request).await,
        Err(ModelError::Busy { retry_after_s: 7 })
    );
    assert_eq!(client.in_flight(), 0);
}
