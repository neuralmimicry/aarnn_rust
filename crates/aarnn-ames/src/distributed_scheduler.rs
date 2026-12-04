// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Distributed scheduler (AMES module `distributed-scheduler`).
//!
//! Phase 1 ships [`LocalScheduler`]: a bounded pool of scoped threads that
//! evaluates independent jobs, returns results in input order (so results
//! never depend on scheduling) and stops taking new jobs once cancelled.
//!
//! Cluster execution is scaffolded behind [`RemoteScheduler`]. The
//! connectome explorer already has a Slurm path (`aarnn-explorer/src/slurm.rs`);
//! wiring AMES jobs to it (or to NMC/Conductor work items) is a follow-up,
//! and [`SlurmScheduler`] says so instead of pretending.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{AmesError, Result};
use crate::util::CancelToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalScheduler {
    pub threads: usize,
}

impl LocalScheduler {
    /// `threads == 0` uses the available parallelism (bounded to 64).
    pub fn new(threads: usize) -> Self {
        let avail = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            threads: if threads == 0 { avail } else { threads }.clamp(1, 64),
        }
    }

    /// Run `f(0..n)`; `None` for jobs skipped after cancellation.
    pub fn map<T, F>(&self, n: usize, cancel: &CancelToken, f: F) -> Vec<Option<T>>
    where
        T: Send,
        F: Fn(usize) -> T + Sync,
    {
        let slots: Vec<Mutex<Option<T>>> = (0..n).map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        let workers = self.threads.min(n.max(1));
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    loop {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        if i >= n {
                            break;
                        }
                        let r = f(i);
                        if let Ok(mut slot) = slots[i].lock() {
                            *slot = Some(r);
                        }
                    }
                });
            }
        });
        slots
            .into_iter()
            .map(|m| m.into_inner().ok().flatten())
            .collect()
    }
}

/// A job description a remote scheduler would ship (self-contained, so a
/// remote worker needs only the AMES binary and this JSON).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteJob {
    pub kind: String,
    pub payload: serde_json::Value,
    pub memory_mb: u64,
    pub cpus: u32,
}

pub trait RemoteScheduler {
    fn name(&self) -> &'static str;
    fn submit(&self, job: &RemoteJob) -> Result<String>;
    fn poll(&self, handle: &str) -> Result<Option<serde_json::Value>>;
}

/// Slurm via the explorer's dispatcher. Scaffold only.
#[derive(Debug, Clone, Default)]
pub struct SlurmScheduler;

impl RemoteScheduler for SlurmScheduler {
    fn name(&self) -> &'static str {
        "slurm"
    }

    fn submit(&self, job: &RemoteJob) -> Result<String> {
        Err(AmesError::unsupported(
            "distributed-scheduler",
            format!(
                "Slurm submission of `{}` jobs is not wired: it needs an `ames worker` entry point, \
                 a shared checkpoint store and reuse of aarnn-explorer's slurm.rs batch scripts",
                job.kind
            ),
        ))
    }

    fn poll(&self, _handle: &str) -> Result<Option<serde_json::Value>> {
        Err(AmesError::unsupported(
            "distributed-scheduler",
            "Slurm polling is not wired",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_in_input_order() {
        let s = LocalScheduler::new(4);
        let r = s.map(100, &CancelToken::new(), |i| i * i);
        assert!(r.iter().enumerate().all(|(i, x)| *x == Some(i * i)));
    }

    #[test]
    fn cancellation_stops_new_work() {
        let s = LocalScheduler::new(2);
        let c = CancelToken::new();
        c.cancel();
        let r = s.map(10, &c, |i| i);
        assert!(r.iter().all(Option::is_none));
        assert!(
            SlurmScheduler
                .submit(&RemoteJob {
                    kind: "x".into(),
                    payload: serde_json::Value::Null,
                    memory_mb: 1,
                    cpus: 1
                })
                .is_err()
        );
    }
}
