// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Typed errors with stable codes for API, MCP and chat clients.

use crate::validate::ValidationReport;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ExperimentError {
    #[error("the experiment spec is not valid")]
    InvalidSpec { report: ValidationReport },
    #[error("no experiment `{id}`")]
    NotFound { id: String },
    #[error("no network `{network}` for this account")]
    NetworkNotFound { network: String },
    #[error("the estimate changed ({reason}); review the new estimate and confirm again")]
    EstimateChanged {
        confirmed: String,
        current: String,
        reason: String,
    },
    #[error("idempotency key `{key}` was already used for a different request")]
    IdempotencyConflict { key: String },
    #[error("{message}")]
    Unsupported { message: String },
    #[error("{message}")]
    ApprovalRequired { message: String },
    #[error("run {run} exceeded its {resource} quota ({limit:.1})")]
    QuotaExceeded {
        run: u32,
        resource: String,
        limit: f64,
    },
    #[error("too many experiments are active for this account ({active}); wait for one to finish")]
    TooBusy { active: usize },
    /// A storage budget (results or campaign expansions) is used up.
    #[error("{message}")]
    StorageFull { message: String },
    #[error("the experiment was cancelled")]
    Cancelled,
    #[error("the engine failed: {message}")]
    Engine { message: String, retryable: bool },
    #[error("internal error: {message}")]
    Internal { message: String },
}

impl ExperimentError {
    /// Stable snake_case code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidSpec { .. } => "invalid_spec",
            Self::NotFound { .. } => "not_found",
            Self::NetworkNotFound { .. } => "network_not_found",
            Self::EstimateChanged { .. } => "estimate_changed",
            Self::IdempotencyConflict { .. } => "idempotency_conflict",
            Self::Unsupported { .. } => "unsupported",
            Self::ApprovalRequired { .. } => "approval_required",
            Self::QuotaExceeded { .. } => "quota_exceeded",
            Self::TooBusy { .. } => "too_busy",
            Self::StorageFull { .. } => "storage_full",
            Self::Cancelled => "cancelled",
            Self::Engine { .. } => "engine",
            Self::Internal { .. } => "internal",
        }
    }

    /// The matching HTTP status.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidSpec { .. } => 422,
            Self::NotFound { .. } | Self::NetworkNotFound { .. } => 404,
            Self::EstimateChanged { .. } | Self::IdempotencyConflict { .. } => 409,
            Self::Unsupported { .. } => 501,
            Self::ApprovalRequired { .. } => 403,
            Self::QuotaExceeded { .. } => 429,
            Self::TooBusy { .. } | Self::StorageFull { .. } => 429,
            Self::Cancelled => 409,
            Self::Engine { .. } => 502,
            Self::Internal { .. } => 500,
        }
    }

    pub fn retryable(&self) -> bool {
        match self {
            Self::TooBusy { .. } | Self::StorageFull { .. } => true,
            Self::Engine { retryable, .. } => *retryable,
            _ => false,
        }
    }
}
