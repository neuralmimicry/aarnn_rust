// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Scopes, risk classes, approval kinds and the caller, following the
//! estate MCP plan (Customers `service_access` claims `aarnn:observe`,
//! `aarnn:use`, `aarnn:control`; risk classes R0 to R5 and RP).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Access level on the `aarnn` service. Each level includes the ones below.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Observe,
    Use,
    Control,
}

impl Scope {
    pub fn claim(self) -> &'static str {
        match self {
            Self::Observe => "aarnn:observe",
            Self::Use => "aarnn:use",
            Self::Control => "aarnn:control",
        }
    }

    /// Parses `aarnn:<level>` (or a bare level).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().trim_start_matches("aarnn:") {
            "observe" => Some(Self::Observe),
            "use" => Some(Self::Use),
            "control" => Some(Self::Control),
            _ => None,
        }
    }
}

/// Risk class of an operation.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub enum Risk {
    /// Read-only.
    R0,
    /// Reversible, own tenant (spends credits).
    R1,
    /// Disruptive or cross-tenant.
    R2,
    /// Financial: denied.
    R3,
    /// Identity or security: denied.
    R4,
    /// Physical actuation or deletion: never automatic.
    R5,
    /// Publishing: denied.
    RP,
}

impl Risk {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::R0 => "R0",
            Self::R1 => "R1",
            Self::R2 => "R2",
            Self::R3 => "R3",
            Self::R4 => "R4",
            Self::R5 => "R5",
            Self::RP => "RP",
        }
    }
}

/// What has to happen before a tool acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    /// Nothing beyond the caller's scope.
    None,
    /// The caller must pass the digest of the estimate a person confirmed.
    Confirm,
    /// A person must approve this exact operation (signed, single-use,
    /// expiring approval token bound to the operation hash).
    Human,
    /// The tool only records a proposal; nothing is changed.
    ProposeOnly,
}

/// The policy of one tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolPolicy {
    pub scope: Scope,
    pub risk: Risk,
    pub approval: Approval,
    /// The chat model may call it. Only R0 tools and proposals qualify;
    /// spending, cancelling and control are human buttons.
    pub chat_callable: bool,
}

/// How the caller reached the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// Local stdio (a developer's own machine).
    Stdio,
    /// Streamable HTTP behind the web UI's authentication.
    Http,
    /// The web or desktop experiment chat (a model acting for a person).
    Chat,
    /// The web UI's own buttons (a person acting directly).
    Ui,
}

/// Who is calling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Caller {
    /// Tenant (runtime owner) whose data the call acts on.
    pub tenant: String,
    /// Authenticated principal (user or service account).
    pub principal: String,
    pub scopes: BTreeSet<Scope>,
    pub channel: Channel,
    /// Session id (MCP session or chat session), for approvals that are
    /// bound to a session.
    pub session: Option<String>,
}

impl Caller {
    /// The highest scope held.
    pub fn level(&self) -> Option<Scope> {
        self.scopes.iter().max().copied()
    }

    pub fn allows(&self, scope: Scope) -> bool {
        self.level().is_some_and(|level| level >= scope)
    }

    /// A local caller for stdio and tests.
    pub fn local(tenant: &str, level: Scope, channel: Channel) -> Self {
        Self {
            tenant: tenant.to_string(),
            principal: tenant.to_string(),
            scopes: [level].into_iter().collect(),
            channel,
            session: None,
        }
    }
}

/// Why a call was refused before it ran.
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PolicyError {
    #[error("this needs the `{needed}` scope")]
    Scope { needed: String },
    #[error("risk class {risk} is not available through agents")]
    Denied { risk: String },
    #[error("the chat assistant cannot run `{tool}`; it is a button for the person")]
    NotForChat { tool: String },
    #[error("unknown tool `{tool}`")]
    UnknownTool { tool: String },
}

/// Checks scope, risk and channel. Approvals are checked by the tool, which
/// knows the operation.
pub fn check(caller: &Caller, tool: &str, policy: &ToolPolicy) -> Result<(), PolicyError> {
    if matches!(policy.risk, Risk::R3 | Risk::R4 | Risk::RP) {
        return Err(PolicyError::Denied {
            risk: policy.risk.as_str().into(),
        });
    }
    if !caller.allows(policy.scope) {
        return Err(PolicyError::Scope {
            needed: policy.scope.claim().into(),
        });
    }
    if caller.channel == Channel::Chat && !policy.chat_callable {
        return Err(PolicyError::NotForChat { tool: tool.into() });
    }
    Ok(())
}

/// Operations never exposed to agents, whatever the scope (estate plan
/// hard-deny list). Tools are named so none of these can be reached; the
/// list is kept for the policy resource and for review.
pub const HARD_DENY: &[&str] = &[
    "shared network reset, new or delete",
    "mirror hold changes on the shared brain",
    "FPAA administration or stop",
    "AMES rhythm on hardware",
    "billing, payment or identity writes",
    "arbitrary code or shell execution",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_are_hierarchical_and_denials_hold() {
        let caller = Caller::local("t", Scope::Use, Channel::Http);
        let read = ToolPolicy {
            scope: Scope::Observe,
            risk: Risk::R0,
            approval: Approval::None,
            chat_callable: true,
        };
        let control = ToolPolicy {
            scope: Scope::Control,
            risk: Risk::R2,
            approval: Approval::Human,
            chat_callable: false,
        };
        assert!(check(&caller, "a", &read).is_ok());
        assert!(matches!(
            check(&caller, "b", &control),
            Err(PolicyError::Scope { .. })
        ));
        let admin = Caller::local("t", Scope::Control, Channel::Chat);
        assert!(matches!(
            check(&admin, "b", &control),
            Err(PolicyError::NotForChat { .. })
        ));
        let financial = ToolPolicy {
            risk: Risk::R3,
            ..read
        };
        assert!(matches!(
            check(&admin, "c", &financial),
            Err(PolicyError::Denied { .. })
        ));
        assert_eq!(Scope::parse("aarnn:use"), Some(Scope::Use));
    }
}
