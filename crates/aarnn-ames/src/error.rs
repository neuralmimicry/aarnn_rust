// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Typed errors. Nothing in AMES panics on bad input: every user-supplied
//! file, parameter or circuit is validated and rejected with one of these.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum AmesError {
    #[error("i/o error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON error in {context}: {source}")]
    Json {
        context: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("limit exceeded: {0}")]
    Limit(String),
    /// A module or backend exists only as a scaffold. `module` names the AMES
    /// module, `detail` says exactly what is missing and what would be needed.
    #[error("{module}: not yet supported: {detail}")]
    NotYetSupported {
        module: &'static str,
        detail: String,
    },
    /// A real device needs vendor tooling or manual steps that AMES cannot
    /// perform. The steps are listed so an engineer can complete them.
    #[error("{backend}: needs vendor tool or manual steps: {}", steps.join("; "))]
    NeedsVendorTool {
        backend: &'static str,
        steps: Vec<String>,
    },
    #[error("circuit does not fit the device: {0}")]
    DoesNotFit(String),
    #[error("phenotype registry: {0}")]
    Registry(String),
    #[error("job cancelled at a checkpoint boundary; resume with the same checkpoint directory")]
    Cancelled,
    #[error("GNAT analysis: {0}")]
    Gnat(String),
    /// A hardware target (for example `pika serve`) failed or refused.
    #[error("hardware: {0}")]
    Hardware(String),
}

pub type Result<T> = std::result::Result<T, AmesError>;

impl AmesError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        AmesError::Io {
            path: path.into(),
            source,
        }
    }

    pub fn json(context: impl Into<String>, source: serde_json::Error) -> Self {
        AmesError::Json {
            context: context.into(),
            source,
        }
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        AmesError::Invalid(msg.into())
    }

    pub fn unsupported(module: &'static str, detail: impl Into<String>) -> Self {
        AmesError::NotYetSupported {
            module,
            detail: detail.into(),
        }
    }
}
