// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Typed errors of the public entry points ([`crate::inspect`],
//! [`crate::import`], [`crate::map::write_snapshot`],
//! [`crate::check::roundtrip`], [`crate::scan`]), so a caller (a person, a
//! UI or an agent over MCP) can act on the kind rather than parse text.
//! Internally the crate uses `anyhow`; errors raised as [`SonataError`]
//! keep their kind through any added context, and library errors
//! (I/O, JSON, HDF5) are classified at the boundary.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What went wrong, as a stable machine-readable kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// A file or directory the request or the circuit names does not exist.
    NotFound,
    /// Reading or writing a file failed.
    Io,
    /// The file is JSON but neither a SONATA circuit configuration nor a
    /// simulation configuration.
    NotSonata,
    /// The circuit or simulation configuration is malformed.
    InvalidConfig,
    /// An HDF5 file cannot be decoded (format, filter or datatype).
    Hdf5,
    /// SONATA data that breaks the specification (columns, indices, CSV,
    /// JSON parameter files, morphologies).
    InvalidData,
    /// The requested node set is not in `node_sets.json`.
    NodeSetNotFound,
    /// A node set expression cannot be evaluated.
    InvalidNodeSet,
    /// The requested node or edge population does not exist.
    PopulationNotFound,
    /// The selection holds no simulated neuron.
    EmptySelection,
    /// The selection is larger than the target network can hold.
    TooLarge,
    /// The caller cancelled the operation.
    Cancelled,
    /// A server-side request named a path outside the allowed root.
    OutsideRoot,
    /// The operation is switched off on this host.
    Disabled,
    /// A valid SONATA feature this importer does not handle.
    Unsupported,
    /// A bug or an unclassified failure.
    Internal,
}

impl ErrorKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Io => "io",
            Self::NotSonata => "not_sonata",
            Self::InvalidConfig => "invalid_config",
            Self::Hdf5 => "hdf5",
            Self::InvalidData => "invalid_data",
            Self::NodeSetNotFound => "node_set_not_found",
            Self::InvalidNodeSet => "invalid_node_set",
            Self::PopulationNotFound => "population_not_found",
            Self::EmptySelection => "empty_selection",
            Self::TooLarge => "too_large",
            Self::Cancelled => "cancelled",
            Self::OutsideRoot => "outside_root",
            Self::Disabled => "disabled",
            Self::Unsupported => "unsupported",
            Self::Internal => "internal",
        }
    }

    /// Whether repeating the same request can succeed (transient I/O).
    pub fn retryable(self) -> bool {
        matches!(self, Self::Io)
    }

    fn default_hint(self) -> Option<&'static str> {
        Some(match self {
            Self::NotFound => {
                "check the path; circuit paths resolve against the configuration's directory and its manifest"
            }
            Self::NotSonata => {
                "pass a circuit_config.json (with `networks`) or a simulation_config.json (with `network`)"
            }
            Self::NodeSetNotFound => {
                "list the circuit's node sets with `inspect` and pick one of them"
            }
            Self::PopulationNotFound => "list the circuit's populations with `inspect`",
            Self::EmptySelection => {
                "widen the selection (node set, populations, sphere) or include non-virtual populations"
            }
            Self::TooLarge => {
                "select a subset (node set, sphere, max_cells) or raise max_hidden; whole-brain circuits stream through `stats` and `topology-scan`"
            }
            Self::OutsideRoot => "place the circuit under the server's SONATA root",
            Self::Disabled => "ask the operator to set AARNN_SONATA_ROOT",
            Self::Cancelled => "run the request again if it is still wanted",
            _ => return None,
        })
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// An error with a kind, a message, the file it concerns (when known),
/// the context it was raised in and a hint on what to do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SonataError {
    pub kind: ErrorKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Context the error passed through, outermost first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub retryable: bool,
}

pub type SonataResult<T> = std::result::Result<T, SonataError>;

impl SonataError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            path: None,
            context: Vec::new(),
            hint: kind.default_hint().map(str::to_string),
            retryable: kind.retryable(),
        }
    }

    pub fn with_path(mut self, p: impl Into<PathBuf>) -> Self {
        self.path = Some(p.into());
        self
    }

    pub fn with_hint(mut self, h: impl Into<String>) -> Self {
        self.hint = Some(h.into());
        self
    }

    /// As an `anyhow` error (internal use: keeps the kind through context).
    pub fn into_anyhow(self) -> anyhow::Error {
        anyhow::Error::new(self)
    }

    /// Classify an internal error.
    pub fn from_anyhow(e: anyhow::Error) -> Self {
        let chain: Vec<String> = e.chain().map(|c| c.to_string()).collect();
        let mut out = if let Some(s) = e.downcast_ref::<SonataError>() {
            s.clone()
        } else if let Some(io) = e.downcast_ref::<std::io::Error>() {
            let kind = if io.kind() == std::io::ErrorKind::NotFound {
                ErrorKind::NotFound
            } else {
                ErrorKind::Io
            };
            Self::new(kind, io.to_string())
        } else if let Some(j) = e.downcast_ref::<serde_json::Error>() {
            Self::new(ErrorKind::InvalidData, j.to_string())
        } else if let Some(h) = e.downcast_ref::<hdf5_reader::error::Error>() {
            Self::new(ErrorKind::Hdf5, h.to_string())
        } else {
            Self::new(
                ErrorKind::Internal,
                chain.last().cloned().unwrap_or_default(),
            )
        };
        // Context layers above the classified error, outermost first.
        let own = out.to_string_plain();
        out.context = chain
            .into_iter()
            .filter(|c| *c != own && *c != out.message)
            .collect();
        out
    }

    fn to_string_plain(&self) -> String {
        format!("{}: {}", self.kind, self.message)
    }
}

impl fmt::Display for SonataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in &self.context {
            write!(f, "{c}: ")?;
        }
        write!(f, "{}: {}", self.kind, self.message)?;
        if let Some(p) = &self.path {
            write!(f, " ({})", p.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for SonataError {}

impl From<anyhow::Error> for SonataError {
    fn from(e: anyhow::Error) -> Self {
        Self::from_anyhow(e)
    }
}

/// A typed error as `anyhow::Error` (for `bail!`-style use inside the
/// crate): `return Err(err(ErrorKind::NodeSetNotFound, ...))`.
pub fn err(kind: ErrorKind, message: impl Into<String>) -> anyhow::Error {
    SonataError::new(kind, message).into_anyhow()
}

/// An HDF5 library error as a typed error.
pub fn h5(e: impl fmt::Display) -> anyhow::Error {
    err(ErrorKind::Hdf5, e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn kind_survives_context_and_io_is_classified() {
        let e: anyhow::Error = err(ErrorKind::NodeSetNotFound, "unknown node set \"x\"");
        let e = e.context("import circuit_config.json");
        let s = SonataError::from(e);
        assert_eq!(s.kind, ErrorKind::NodeSetNotFound);
        assert_eq!(s.context, ["import circuit_config.json"]);
        assert!(s.hint.is_some());
        let io = std::fs::read("/nonexistent/aarnn-sonata").context("read nodes");
        let s = SonataError::from(io.unwrap_err());
        assert_eq!(s.kind, ErrorKind::NotFound);
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["kind"], "not_found");
    }
}
