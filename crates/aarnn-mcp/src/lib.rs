// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AARNN agent interfaces: the MCP server (stdio and streamable HTTP), the
//! shared tool registry with scopes, risk classes, approvals and audit, and
//! the plain-English experiment chat over Gail.
//!
//! One registry serves every channel (MCP, the web UI's agent endpoint and
//! the chat), so policy is enforced in one place. All handlers are async
//! and never block a runtime worker: simulation runs happen in the
//! experiment service's executor, analysis on blocking threads.

pub mod approval;
pub mod audit;
pub mod chat;
pub mod gail;
pub mod http;
pub mod policy;
pub mod remote;
pub mod server;
pub mod tools;

pub use policy::{Caller, Channel, Risk, Scope};
pub use server::{AarnnMcpServer, CallerSource, Dispatch};
pub use tools::{NetworkOps, ToolContext, ToolError, ToolOutcome, ToolRegistry};

use aarnn_experiment::ExperimentService;
use aarnn_experiment::form::FormStore;
use std::sync::Arc;

/// A registry with the environment's approval key and audit sink
/// (`NM_AARNN_MCP_APPROVAL_KEY[_FILE]`, `NMCHAIN_API_BASE`).
pub fn registry_from_env(
    service: ExperimentService,
    networks: Option<Arc<dyn NetworkOps>>,
) -> ToolRegistry {
    let auditor = Arc::new(audit::Auditor::from_env());
    if tokio::runtime::Handle::try_current().is_ok() {
        auditor.spawn_flusher(std::time::Duration::from_secs(30));
    }
    ToolRegistry::new(ToolContext {
        service,
        forms: Arc::new(FormStore::default()),
        approvals: Arc::new(approval::ApprovalVerifier::from_env()),
        auditor,
        networks,
        proposals: Arc::new(tools::ProposalLog::default()),
    })
}
