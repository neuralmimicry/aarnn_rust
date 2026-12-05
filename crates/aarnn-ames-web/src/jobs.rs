// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! CPU jobs (ngspice runs, PCB autorouting) on a bounded worker pool, with
//! results cached by content hash and concurrent identical requests
//! deduplicated. A request never waits for a job: it gets the cached result
//! or "pending" (and the job is started if it is not running yet).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::json;
use tokio::sync::{Semaphore, broadcast};

use crate::events::Event;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    Waveform,
    Pcb,
}

impl JobKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Waveform => "waveform",
            Self::Pcb => "pcb",
        }
    }
    pub const ALL: [JobKind; 2] = [JobKind::Waveform, JobKind::Pcb];
}

/// Job duration histogram buckets (seconds).
pub const BUCKETS: [f64; 11] = [0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0];

#[derive(Default)]
pub struct KindMetrics {
    pub inflight: AtomicI64,
    /// cumulative counts per bucket (le), plus +Inf at the end
    pub buckets: [AtomicU64; BUCKETS.len() + 1],
    /// total seconds, in microseconds
    pub sum_us: AtomicU64,
    pub count: AtomicU64,
    pub failures: AtomicU64,
}

impl KindMetrics {
    fn observe(&self, secs: f64) {
        for (i, le) in BUCKETS.iter().enumerate() {
            if secs <= *le {
                self.buckets[i].fetch_add(1, Ordering::Relaxed);
            }
        }
        self.buckets[BUCKETS.len()].fetch_add(1, Ordering::Relaxed);
        self.sum_us
            .fetch_add((secs * 1e6) as u64, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }
}

pub struct Pool {
    sem: Arc<Semaphore>,
    pub workers: usize,
    pub cancel: Arc<AtomicBool>,
    pub waveform: KindMetrics,
    pub pcb: KindMetrics,
    events: broadcast::Sender<Event>,
}

impl Pool {
    pub fn new(workers: usize, events: broadcast::Sender<Event>) -> Self {
        let workers = workers.max(1);
        Self {
            sem: Arc::new(Semaphore::new(workers)),
            workers,
            cancel: Arc::new(AtomicBool::new(false)),
            waveform: KindMetrics::default(),
            pcb: KindMetrics::default(),
            events,
        }
    }

    pub fn metrics(&self, kind: JobKind) -> &KindMetrics {
        match kind {
            JobKind::Waveform => &self.waveform,
            JobKind::Pcb => &self.pcb,
        }
    }
}

/// The outcome of a lookup.
pub enum Lookup<T> {
    Ready(Arc<T>),
    Failed(Arc<String>),
    Pending,
}

enum Slot<T> {
    Running,
    Done(Result<Arc<T>, Arc<String>>),
}

/// Results by key, and keys in completion order (for eviction).
type Slots<T> = (HashMap<String, Slot<T>>, VecDeque<String>);

/// Cache of one kind of job result, bounded (oldest results evicted).
pub struct JobCache<T> {
    kind: JobKind,
    cap: usize,
    inner: Mutex<Slots<T>>,
}

/// A job's error, and whether it may be cached (a timeout or shutdown is
/// worth retrying; a refused netlist is not).
pub struct JobError {
    pub message: String,
    pub cache: bool,
}

impl<T: Send + Sync + 'static> JobCache<T> {
    pub fn new(kind: JobKind, cap: usize) -> Arc<Self> {
        Arc::new(Self {
            kind,
            cap: cap.max(1),
            inner: Mutex::new((HashMap::new(), VecDeque::new())),
        })
    }

    pub fn peek(&self, key: &str) -> Option<Lookup<T>> {
        let inner = self.inner.lock().expect("job cache lock");
        inner.0.get(key).map(|s| match s {
            Slot::Running => Lookup::Pending,
            Slot::Done(Ok(v)) => Lookup::Ready(v.clone()),
            Slot::Done(Err(e)) => Lookup::Failed(e.clone()),
        })
    }

    /// The cached result, or `Pending` after making sure exactly one job
    /// for `key` is running. `circuit` names the record in job events.
    pub fn get_or_start<F>(
        self: &Arc<Self>,
        pool: &Arc<Pool>,
        key: &str,
        circuit: &str,
        job: F,
    ) -> Lookup<T>
    where
        F: FnOnce(&AtomicBool) -> Result<T, JobError> + Send + 'static,
    {
        {
            let mut inner = self.inner.lock().expect("job cache lock");
            match inner.0.get(key) {
                Some(Slot::Running) => return Lookup::Pending,
                Some(Slot::Done(Ok(v))) => return Lookup::Ready(v.clone()),
                Some(Slot::Done(Err(e))) => return Lookup::Failed(e.clone()),
                None => {
                    inner.0.insert(key.to_string(), Slot::Running);
                }
            }
        }
        let cache = self.clone();
        let pool = pool.clone();
        let key = key.to_string();
        let circuit = circuit.to_string();
        let kind = self.kind;
        let _ = pool
            .events
            .send(Event::job(kind.name(), &circuit, "queued", None));
        tokio::spawn(async move {
            let permit = pool.sem.clone().acquire_owned().await;
            let metrics = pool.metrics(kind);
            metrics.inflight.fetch_add(1, Ordering::Relaxed);
            let started = Instant::now();
            let cancel = pool.cancel.clone();
            let outcome = tokio::task::spawn_blocking(move || job(&cancel)).await;
            drop(permit);
            metrics.inflight.fetch_sub(1, Ordering::Relaxed);
            let secs = started.elapsed().as_secs_f64();
            metrics.observe(secs);
            let (slot, status, detail) = match outcome {
                Ok(Ok(v)) => (Some(Slot::Done(Ok(Arc::new(v)))), "ready", None),
                Ok(Err(e)) => {
                    metrics.failures.fetch_add(1, Ordering::Relaxed);
                    let slot = e
                        .cache
                        .then(|| Slot::Done(Err(Arc::new(e.message.clone()))));
                    (slot, "failed", Some(e.message))
                }
                Err(join) => {
                    metrics.failures.fetch_add(1, Ordering::Relaxed);
                    (None, "failed", Some(format!("worker: {join}")))
                }
            };
            cache.finish(&key, slot);
            let _ = pool.events.send(Event::job(
                kind.name(),
                &circuit,
                status,
                Some(json!({"seconds": (secs * 1000.0).round() / 1000.0, "detail": detail})),
            ));
        });
        Lookup::Pending
    }

    fn finish(&self, key: &str, slot: Option<Slot<T>>) {
        let mut inner = self.inner.lock().expect("job cache lock");
        match slot {
            Some(s) => {
                inner.0.insert(key.to_string(), s);
                inner.1.retain(|k| k != key);
                inner.1.push_back(key.to_string());
                while inner.1.len() > self.cap {
                    if let Some(old) = inner.1.pop_front()
                        && !matches!(inner.0.get(&old), Some(Slot::Running))
                    {
                        inner.0.remove(&old);
                    }
                }
            }
            None => {
                inner.0.remove(key);
            }
        }
    }
}
