// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Cooperative leases, release requests and Gail's remembered VRAM.
//!
//! Everything lives in one directory (`/run/nm-gpu`, mode 1777, created by the
//! package's tmpfiles.d entry). Each user writes only files named after its
//! own uid, so no file is shared between users:
//!
//! - `leases-<uid>.json`: that user's leases (purpose, pid, MiB, time).
//!   A lease whose pid has exited is stale and ignored.
//! - `release-<uid>.req`: that user's latest release request. Holders poll
//!   [`LeaseStore::release_requested_since`]; holders that registered with
//!   [`Notify::Signal`] also get SIGUSR2.
//! - `gail-seen-<uid>.json`: Gail's VRAM per GPU as last observed by that
//!   user, so a llama-server that is restarting (model rotation) keeps its
//!   reservation for `gail_memory_secs`.
//! - `arbiter.lock`: serialises decide-and-lease so two launchers cannot both
//!   take the same spare VRAM.

use crate::host::{Host, current_uid, unix_now, unix_now_ms};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// How a lease holder wants to hear about release requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Notify {
    /// The holder polls the request files (the default; never signalled).
    #[default]
    File,
    /// The holder handles SIGUSR2 and is also signalled.
    Signal,
}

/// One cooperative lease.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub purpose: String,
    pub pid: u32,
    pub mib: u64,
    /// UUID of the leased GPU.
    pub uuid: String,
    pub device_index: u32,
    pub uid: u32,
    /// Seconds since the Unix epoch when the lease was taken.
    pub time_unix: u64,
    #[serde(default)]
    pub notify: Notify,
}

/// One release request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseRequest {
    pub time_unix_ms: u64,
    /// Only holders with this purpose are asked; `None` asks everyone.
    pub purpose: Option<String>,
    /// Only holders of this GPU (index or UUID) are asked; `None` asks all.
    pub device: Option<String>,
    pub requester_pid: u32,
    pub uid: u32,
}

impl ReleaseRequest {
    /// `true` when this request applies to a holder of `purpose` on the GPU
    /// (`index`, `uuid`).
    pub fn applies_to(&self, purpose: &str, index: Option<u32>, uuid: Option<&str>) -> bool {
        let purpose_ok = self.purpose.as_deref().is_none_or(|p| p == purpose);
        let device_ok = self.device.as_deref().is_none_or(|d| {
            Some(d) == uuid || index.is_some_and(|i| i.to_string() == d)
                // A holder that does not know its GPU honours every request.
                || (index.is_none() && uuid.is_none())
        });
        purpose_ok && device_ok
    }
}

/// Outcome of [`LeaseStore::request_release`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReleaseReport {
    /// Live leases the request applies to.
    pub matched: Vec<Lease>,
    /// Pids that were sent SIGUSR2.
    pub signalled: Vec<u32>,
    /// Pids that could not be signalled, with the reason.
    pub signal_errors: Vec<(u32, String)>,
    /// The request file holders poll.
    pub request_file: String,
}

/// Gail's VRAM on one GPU as last observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GailSeen {
    pub mib: u64,
    pub time_unix: u64,
}

/// The lease directory.
#[derive(Clone, Debug)]
pub struct LeaseStore {
    dir: PathBuf,
}

/// Held while deciding and recording a lease; released on drop.
pub struct ArbiterLock {
    _file: std::fs::File,
}

impl LeaseStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn for_host(host: &Host) -> Self {
        Self::new(host.run_dir.clone())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Create the directory if it is missing. A directory created here gets
    /// mode 1777 so other users can add their own files.
    pub fn ensure_dir(&self) -> std::io::Result<()> {
        if self.dir.is_dir() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o1777));
        }
        Ok(())
    }

    fn own_file(&self, prefix: &str, suffix: &str) -> PathBuf {
        self.dir.join(format!("{prefix}-{}{suffix}", current_uid()))
    }

    fn files_with(&self, prefix: &str, suffix: &str) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with(&format!("{prefix}-")) && name.ends_with(suffix)
            })
            .map(|entry| entry.path())
            .collect();
        files.sort();
        files
    }

    /// Take the arbiter lock (blocks until it is free).
    pub fn lock_arbiter(&self) -> std::io::Result<ArbiterLock> {
        self.ensure_dir()?;
        let path = self.dir.join("arbiter.lock");
        let file = match std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => file,
            // Created by another user (0644): a read-only descriptor can
            // still hold the lock.
            Err(_) => std::fs::File::open(&path)?,
        };
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor is valid for the lifetime of `file`.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(ArbiterLock { _file: file })
    }

    /// Every user's leases, stale ones included.
    pub fn all_leases(&self) -> Vec<Lease> {
        self.files_with("leases", ".json")
            .into_iter()
            .filter_map(|path| std::fs::read(path).ok())
            .filter_map(|bytes| serde_json::from_slice::<Vec<Lease>>(&bytes).ok())
            .flatten()
            .collect()
    }

    /// Every user's leases whose holder is still running.
    pub fn live_leases(&self, host: &Host) -> Vec<Lease> {
        self.all_leases()
            .into_iter()
            .filter(|lease| host.pid_alive(lease.pid))
            .collect()
    }

    fn own_leases(&self) -> Vec<Lease> {
        std::fs::read(self.own_file("leases", ".json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write_own_leases(&self, leases: &[Lease]) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(leases).map_err(std::io::Error::other)?;
        write_atomically(&self.own_file("leases", ".json"), &bytes)
    }

    /// Record `lease` in the caller's file, replacing any lease with the same
    /// purpose and pid and dropping the caller's stale leases.
    pub fn add(&self, host: &Host, lease: Lease) -> std::io::Result<()> {
        self.ensure_dir()?;
        let mut leases: Vec<Lease> = self
            .own_leases()
            .into_iter()
            .filter(|old| host.pid_alive(old.pid))
            .filter(|old| !(old.purpose == lease.purpose && old.pid == lease.pid))
            .collect();
        leases.push(lease);
        self.write_own_leases(&leases)
    }

    /// Remove the caller's leases with `purpose` (and `pid`, when given);
    /// stale leases are dropped as well. Returns how many matched.
    pub fn remove(&self, host: &Host, purpose: &str, pid: Option<u32>) -> std::io::Result<usize> {
        let before = self.own_leases();
        let (removed, kept): (Vec<Lease>, Vec<Lease>) = before
            .into_iter()
            .partition(|lease| lease.purpose == purpose && pid.is_none_or(|p| p == lease.pid));
        let kept: Vec<Lease> = kept
            .into_iter()
            .filter(|lease| host.pid_alive(lease.pid))
            .collect();
        if removed.is_empty() && kept.is_empty() && !self.own_file("leases", ".json").exists() {
            return Ok(0);
        }
        self.write_own_leases(&kept)?;
        Ok(removed.len())
    }

    /// Ask lease holders to give their GPU back: write the caller's request
    /// file (polled by every holder) and SIGUSR2 the live holders that asked
    /// for a signal.
    pub fn request_release(
        &self,
        host: &Host,
        purpose: Option<&str>,
        device: Option<&str>,
    ) -> std::io::Result<ReleaseReport> {
        self.ensure_dir()?;
        let request = ReleaseRequest {
            time_unix_ms: unix_now_ms(),
            purpose: purpose.map(str::to_string),
            device: device.map(str::to_string),
            requester_pid: std::process::id(),
            uid: current_uid(),
        };
        let path = self.own_file("release", ".req");
        let bytes = serde_json::to_vec_pretty(&request).map_err(std::io::Error::other)?;
        write_atomically(&path, &bytes)?;
        let mut report = ReleaseReport {
            request_file: path.display().to_string(),
            ..ReleaseReport::default()
        };
        for lease in self.live_leases(host) {
            if !request.applies_to(&lease.purpose, Some(lease.device_index), Some(&lease.uuid)) {
                continue;
            }
            if lease.notify == Notify::Signal {
                match signal_usr2(host, lease.pid) {
                    Ok(()) => report.signalled.push(lease.pid),
                    Err(error) => report.signal_errors.push((lease.pid, error)),
                }
            }
            report.matched.push(lease);
        }
        Ok(report)
    }

    /// The newest release request made after `since_unix_ms` that applies
    /// to a holder of `purpose` on the GPU (`index`, `uuid`).
    pub fn release_requested_since(
        &self,
        since_unix_ms: u64,
        purpose: &str,
        index: Option<u32>,
        uuid: Option<&str>,
    ) -> Option<ReleaseRequest> {
        self.files_with("release", ".req")
            .into_iter()
            .filter_map(|path| std::fs::read(path).ok())
            .filter_map(|bytes| serde_json::from_slice::<ReleaseRequest>(&bytes).ok())
            .filter(|request| request.time_unix_ms > since_unix_ms)
            .filter(|request| request.applies_to(purpose, index, uuid))
            .max_by_key(|request| request.time_unix_ms)
    }

    /// Gail's remembered VRAM per GPU UUID: the largest observation of any
    /// user that is younger than `max_age_secs`.
    pub fn gail_seen(&self, max_age_secs: u64) -> BTreeMap<String, GailSeen> {
        let now = unix_now();
        let mut merged: BTreeMap<String, GailSeen> = BTreeMap::new();
        for path in self.files_with("gail-seen", ".json") {
            let Some(map) = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<BTreeMap<String, GailSeen>>(&b).ok())
            else {
                continue;
            };
            for (uuid, seen) in map {
                if now.saturating_sub(seen.time_unix) > max_age_secs {
                    continue;
                }
                merged
                    .entry(uuid)
                    .and_modify(|best| {
                        if seen.mib > best.mib {
                            *best = seen;
                        }
                    })
                    .or_insert(seen);
            }
        }
        merged
    }

    /// Remember Gail's VRAM now resident per GPU. An observation replaces the
    /// caller's previous one when it is at least as large or the previous one
    /// has expired, so a shrinking or restarting server keeps the larger
    /// reservation until `max_age_secs` has passed. Best effort.
    pub fn remember_gail(&self, resident: &BTreeMap<String, u64>, max_age_secs: u64) {
        if resident.values().all(|&mib| mib == 0) {
            return;
        }
        let path = self.own_file("gail-seen", ".json");
        let now = unix_now();
        let mut map: BTreeMap<String, GailSeen> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let before = map.clone();
        map.retain(|_, seen| now.saturating_sub(seen.time_unix) <= max_age_secs);
        for (uuid, &mib) in resident {
            if mib == 0 {
                continue;
            }
            let replace = map.get(uuid).is_none_or(|seen| mib >= seen.mib);
            if replace {
                map.insert(
                    uuid.clone(),
                    GailSeen {
                        mib,
                        time_unix: now,
                    },
                );
            }
        }
        if map != before
            && self.ensure_dir().is_ok()
            && let Ok(bytes) = serde_json::to_vec_pretty(&map)
        {
            let _ = write_atomically(&path, &bytes);
        }
    }
}

/// Write `bytes` to `path` through a temporary file and a rename, mode 0644.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644));
    }
    std::fs::rename(&tmp, path)
}

fn signal_usr2(host: &Host, pid: u32) -> Result<(), String> {
    if !host.is_real_proc() {
        return Err("not signalled: the proc tree is not the host's".to_string());
    }
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return Err("pid out of range".to_string());
        };
        // SAFETY: kill has no memory-safety preconditions.
        let rc = unsafe { libc::kill(raw, libc::SIGUSR2) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().to_string())
        }
    }
    #[cfg(not(unix))]
    {
        Err("signals are not supported on this platform".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
        host: Host,
        store: LeaseStore,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "nm-gpu-lease-{name}-{}-{}",
                std::process::id(),
                unix_now_ms()
            ));
            let proc_root = root.join("proc");
            std::fs::create_dir_all(&proc_root).unwrap();
            let host = Host {
                proc_root,
                run_dir: root.join("run"),
                ..Host::default()
            };
            let store = LeaseStore::for_host(&host);
            Self { root, host, store }
        }

        fn alive(&self, pid: u32) {
            std::fs::create_dir_all(self.host.proc_root.join(pid.to_string())).unwrap();
        }

        fn dies(&self, pid: u32) {
            let _ = std::fs::remove_dir_all(self.host.proc_root.join(pid.to_string()));
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn lease(purpose: &str, pid: u32, mib: u64) -> Lease {
        Lease {
            purpose: purpose.to_string(),
            pid,
            mib,
            uuid: "GPU-a".to_string(),
            device_index: 0,
            uid: current_uid(),
            time_unix: unix_now(),
            notify: Notify::File,
        }
    }

    #[test]
    fn leases_of_dead_pids_are_stale() {
        let f = Fixture::new("stale");
        f.alive(100);
        f.alive(200);
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        f.store.add(&f.host, lease("webots", 200, 256)).unwrap();
        assert_eq!(f.store.live_leases(&f.host).len(), 2);
        f.dies(200);
        let live = f.store.live_leases(&f.host);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].purpose, "aarnn");
        assert_eq!(f.store.all_leases().len(), 2);
    }

    #[test]
    fn re_leasing_replaces_and_unlease_removes() {
        let f = Fixture::new("replace");
        f.alive(100);
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        f.store.add(&f.host, lease("aarnn", 100, 1024)).unwrap();
        let live = f.store.live_leases(&f.host);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].mib, 1024);
        assert_eq!(f.store.remove(&f.host, "aarnn", Some(999)).unwrap(), 0);
        assert_eq!(f.store.remove(&f.host, "aarnn", None).unwrap(), 1);
        assert!(f.store.live_leases(&f.host).is_empty());
    }

    #[test]
    fn release_requests_reach_matching_holders_only() {
        let f = Fixture::new("release");
        f.alive(100);
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        let before = unix_now_ms().saturating_sub(1);
        assert!(
            f.store
                .release_requested_since(before, "aarnn", Some(0), Some("GPU-a"))
                .is_none()
        );
        let report = f
            .store
            .request_release(&f.host, Some("webots"), None)
            .unwrap();
        assert!(report.matched.is_empty());
        assert!(
            f.store
                .release_requested_since(before, "aarnn", Some(0), Some("GPU-a"))
                .is_none()
        );
        let report = f
            .store
            .request_release(&f.host, None, Some("GPU-a"))
            .unwrap();
        assert_eq!(report.matched.len(), 1);
        // A file-notified holder is never signalled.
        assert!(report.signalled.is_empty());
        let request = f
            .store
            .release_requested_since(before, "aarnn", Some(0), Some("GPU-a"))
            .expect("request visible to the holder");
        assert_eq!(request.device.as_deref(), Some("GPU-a"));
        assert!(
            f.store
                .release_requested_since(request.time_unix_ms, "aarnn", Some(0), Some("GPU-a"))
                .is_none()
        );
        assert!(
            f.store
                .release_requested_since(before, "aarnn", Some(1), Some("GPU-b"))
                .is_none()
        );
    }

    #[test]
    fn a_fake_proc_tree_never_sends_real_signals() {
        let f = Fixture::new("nosignal");
        f.alive(1);
        let mut l = lease("aarnn", 1, 64);
        l.notify = Notify::Signal;
        f.store.add(&f.host, l).unwrap();
        let report = f.store.request_release(&f.host, None, None).unwrap();
        assert!(report.signalled.is_empty());
        assert_eq!(report.signal_errors.len(), 1);
    }

    #[test]
    fn gail_memory_keeps_the_larger_reservation_until_it_expires() {
        let f = Fixture::new("gail");
        let mut now = BTreeMap::new();
        now.insert("GPU-a".to_string(), 8806u64);
        f.store.remember_gail(&now, 900);
        now.insert("GPU-a".to_string(), 0);
        f.store.remember_gail(&now, 900);
        assert_eq!(
            f.store.gail_seen(900).get("GPU-a").map(|s| s.mib),
            Some(8806)
        );
        now.insert("GPU-a".to_string(), 5452);
        f.store.remember_gail(&now, 900);
        assert_eq!(
            f.store.gail_seen(900).get("GPU-a").map(|s| s.mib),
            Some(8806)
        );
        // Expired entries are ignored by readers.
        let path = f.store.own_file("gail-seen", ".json");
        let mut old = BTreeMap::new();
        old.insert(
            "GPU-a".to_string(),
            GailSeen {
                mib: 8806,
                time_unix: unix_now() - 1000,
            },
        );
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        assert!(f.store.gail_seen(900).is_empty());
    }

    #[test]
    fn the_arbiter_lock_can_be_taken_repeatedly() {
        let f = Fixture::new("lock");
        drop(f.store.lock_arbiter().unwrap());
        drop(f.store.lock_arbiter().unwrap());
    }
}
