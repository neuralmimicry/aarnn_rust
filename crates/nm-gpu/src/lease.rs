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
//! - `release-<uid>.req`: that user's recent release requests (the last
//!   [`RELEASE_KEEP_MS`], so a second request cannot hide the first). Holders
//!   poll [`LeaseStore::release_requested_since`]; holders that registered
//!   with [`Notify::Signal`] also get SIGUSR2.
//! - `gail-seen-<uid>.json`: Gail's VRAM per GPU as last observed by that
//!   user, so a llama-server that is restarting (model rotation) keeps its
//!   reservation for `gail_memory_secs`.
//! - `arbiter.lock`: serialises decide-and-lease so two launchers cannot both
//!   take the same spare VRAM.
//!
//! The directory is writable by everyone, so nothing in it is trusted by
//! name alone. A file counts only when it is a regular file (not a link)
//! owned by the uid in its name, and only its entries carrying that uid. A
//! lease in an ordinary user's file counts only while its pid belongs to
//! that user (root's leases may name any pid: a root launcher starts its
//! payload as another user). So no user can plant leases that block the GPU
//! for others or that get a root `release-request` to signal someone else's
//! process. A file of the caller's name planted by another user makes the
//! caller's writes fail loudly rather than read the planted contents. Files
//! are opened without following links and without blocking, checked on the
//! open descriptor and read up to [`MAX_FILE_BYTES`].
//!
//! Each lease records its pid's start time, so a lease does not pass to an
//! unrelated process that later gets the same pid. A missing or unreadable
//! directory is an error, never "no leases": callers then refuse the GPU.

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
    /// The pid's start time (clock ticks after boot, `/proc/<pid>/stat`
    /// field 22) when the lease was taken: the lease counts only while the
    /// pid still has it, so a reused pid does not inherit the lease.
    #[serde(default)]
    pub start_time: Option<u64>,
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

    /// `true` when this request names the GPU (`index`, `uuid`) or every GPU.
    pub fn applies_to_device(&self, index: u32, uuid: &str) -> bool {
        self.device
            .as_deref()
            .is_none_or(|d| d == uuid || d == index.to_string())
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

/// How long a release request stays in its requester's file.
pub const RELEASE_KEEP_MS: u64 = 10 * 60 * 1000;
/// How long a caller waits for the arbiter lock before giving up.
pub const LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Clock skew tolerated for timestamps written by other processes; a later
/// timestamp is ignored (it would never expire).
pub const MAX_FUTURE_SECS: u64 = 60;
/// At most this many requests are kept per user.
const RELEASE_KEEP_MAX: usize = 64;
/// Files in the shared directory larger than this are ignored.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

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
    /// mode 1777 so other users can add their own files; failing to set it
    /// is an error (the next user would be locked out).
    pub fn ensure_dir(&self) -> std::io::Result<()> {
        if self.dir.is_dir() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o1777))?;
        }
        Ok(())
    }

    /// The caller's file `<prefix>-<uid><suffix>`. When another user has
    /// planted a file of that name, which the caller cannot remove from the
    /// sticky directory (root can, see [`write_atomically`]), the caller
    /// uses an alternate `<prefix>-<uid>.<token><suffix>` instead: its
    /// existing one, else a new unpredictable name. Readers trust either
    /// name only when the file is owned by the uid in it.
    fn own_file(&self, prefix: &str, suffix: &str) -> PathBuf {
        let uid = current_uid();
        let primary = self.dir.join(format!("{prefix}-{uid}{suffix}"));
        // Usable: absent, or the caller's own file or link (a link is
        // replaced). Anything else cannot be replaced by the caller.
        let usable = match std::fs::symlink_metadata(&primary) {
            Err(_) => true,
            Ok(meta) => {
                let kind = meta.file_type();
                (kind.is_file() || kind.is_symlink()) && owner_of(&meta) == uid
            }
        };
        if usable || uid == 0 {
            return primary;
        }
        let stem = format!("{prefix}-{uid}.");
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if name.starts_with(&stem)
                    && name.ends_with(suffix)
                    && file_owner(&entry.path()) == Some(uid)
                {
                    return entry.path();
                }
            }
        }
        self.dir.join(format!("{stem}{}{suffix}", random_token()))
    }

    /// The contents of every file `<prefix>-<uid><suffix>` that really
    /// belongs to `<uid>`, with that uid: regular files owned by the uid in
    /// their name, read through [`read_owned`]. Anything else may have been
    /// planted by another user and is ignored. A missing or unreadable
    /// directory is an error.
    fn owned_files(&self, prefix: &str, suffix: &str) -> std::io::Result<Vec<(u32, Vec<u8>)>> {
        let entries = std::fs::read_dir(&self.dir).map_err(|error| {
            std::io::Error::new(error.kind(), format!("{}: {error}", self.dir.display()))
        })?;
        let mut names: Vec<(u32, PathBuf)> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            // `<uid>` or the alternate `<uid>.<token>` (see `own_file`).
            let Some(uid) = name
                .to_str()
                .and_then(|n| n.strip_prefix(prefix))
                .and_then(|n| n.strip_prefix('-'))
                .and_then(|n| n.strip_suffix(suffix))
                .map(|n| n.split_once('.').map_or(n, |(uid, _)| uid))
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            names.push((uid, entry.path()));
        }
        names.sort();
        Ok(names
            .into_iter()
            .filter_map(|(uid, path)| read_owned(&path, uid).map(|bytes| (uid, bytes)))
            .collect())
    }

    /// The caller's own file, when it is really the caller's.
    fn read_own(&self, prefix: &str, suffix: &str) -> Option<Vec<u8>> {
        read_owned(&self.own_file(prefix, suffix), current_uid())
    }

    /// Take the arbiter lock (blocks until it is free).
    pub fn lock_arbiter(&self) -> std::io::Result<ArbiterLock> {
        self.lock_arbiter_within(LOCK_TIMEOUT)
    }

    /// As [`Self::lock_arbiter`], giving up after `timeout`.
    pub fn lock_arbiter_within(
        &self,
        timeout: std::time::Duration,
    ) -> std::io::Result<ArbiterLock> {
        self.ensure_dir()?;
        let path = self.dir.join("arbiter.lock");
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Never through a planted link; 0644 so every user can open it.
            options
                .mode(0o644)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match options.open(&path) {
            Ok(file) => file,
            // Created by another user (0644): a read-only descriptor can
            // still hold the lock.
            Err(_) => {
                let mut read_only = std::fs::OpenOptions::new();
                read_only.read(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    read_only.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
                }
                read_only.open(&path).map_err(|error| {
                    std::io::Error::new(
                        error.kind(),
                        format!("{}: {error} (its owner must make it 0644)", path.display()),
                    )
                })?
            }
        };
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::other(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        // The creator's umask (077, say) strips bits from the mode given at
        // creation: set 0644 explicitly or other users are locked out.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if meta.uid() == current_uid() && meta.mode() & 0o777 != 0o644 {
                file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
            }
        }
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // Any user can open the lock file, so a stuck or hostile holder
            // must not hang every launcher: give up after `timeout`.
            let deadline = std::time::Instant::now() + timeout;
            loop {
                // SAFETY: the descriptor is valid for the lifetime of `file`.
                let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if rc == 0 {
                    break;
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EWOULDBLOCK) {
                    return Err(error);
                }
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("{} held by another process for {timeout:?}", path.display()),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        Ok(ArbiterLock { _file: file })
    }

    /// Every user's leases, stale ones included (only those in a file owned
    /// by the lease's own uid).
    pub fn all_leases(&self) -> std::io::Result<Vec<Lease>> {
        Ok(self
            .owned_files("leases", ".json")?
            .into_iter()
            .filter_map(|(uid, bytes)| {
                let leases = serde_json::from_slice::<Vec<Lease>>(&bytes).ok()?;
                Some(leases.into_iter().filter(move |lease| lease.uid == uid))
            })
            .flatten()
            .collect())
    }

    /// Every user's leases whose holder is still running: the same process
    /// (pid and start time) as when the lease was taken. An ordinary user's
    /// lease counts only while its pid is that user's; root's may name any.
    pub fn live_leases(&self, host: &Host) -> std::io::Result<Vec<Lease>> {
        Ok(self
            .all_leases()?
            .into_iter()
            .filter(|lease| {
                host.pid_owner(lease.pid)
                    .is_some_and(|owner| lease.uid == 0 || owner == lease.uid)
                    // A lease from an older nm-gpu has no start time: it
                    // still reserves while its pid runs (erring safe) but
                    // is never signalled.
                    && lease
                        .start_time
                        .is_none_or(|start| host.pid_start_time(lease.pid) == Some(start))
            })
            .collect())
    }

    fn own_leases(&self) -> Vec<Lease> {
        self.read_own("leases", ".json")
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
    /// for a signal, except pids `never_signal` names (Gail's servers, which
    /// do not handle SIGUSR2 and would die).
    pub fn request_release(
        &self,
        host: &Host,
        purpose: Option<&str>,
        device: Option<&str>,
        never_signal: &dyn Fn(u32) -> bool,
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
        // Keep the caller's recent requests: holders poll, and a request
        // replacing an unseen one (another purpose or GPU) would cancel it.
        let mut requests: Vec<ReleaseRequest> = self
            .read_own("release", ".req")
            .map(|bytes| parse_requests(&bytes))
            .unwrap_or_default();
        requests.retain(|old| {
            old.uid == request.uid
                && request.time_unix_ms.saturating_sub(old.time_unix_ms) <= RELEASE_KEEP_MS
        });
        requests.push(request.clone());
        if requests.len() > RELEASE_KEEP_MAX {
            requests.drain(..requests.len() - RELEASE_KEEP_MAX);
        }
        let bytes = serde_json::to_vec_pretty(&requests).map_err(std::io::Error::other)?;
        write_atomically(&path, &bytes)?;
        let mut report = ReleaseReport {
            request_file: path.display().to_string(),
            ..ReleaseReport::default()
        };
        for lease in self.live_leases(host)? {
            if !request.applies_to(&lease.purpose, Some(lease.device_index), Some(&lease.uuid)) {
                continue;
            }
            if lease.notify == Notify::Signal && lease.start_time.is_none() {
                report.signal_errors.push((
                    lease.pid,
                    "not signalled: the lease has no start time (older nm-gpu), so the pid may have been reused".to_string(),
                ));
            } else if lease.notify == Notify::Signal && never_signal(lease.pid) {
                report.signal_errors.push((
                    lease.pid,
                    "not signalled: the pid is (or may be) one of Gail's processes".to_string(),
                ));
            } else if lease.notify == Notify::Signal {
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
        self.release_requests_since(since_unix_ms)
            .unwrap_or_default()
            .into_iter()
            .filter(|request| request.applies_to(purpose, index, uuid))
            .max_by_key(|request| request.time_unix_ms)
    }

    /// Every user's release requests made after `since_unix_ms` (and not
    /// in the future).
    pub fn release_requests_since(
        &self,
        since_unix_ms: u64,
    ) -> std::io::Result<Vec<ReleaseRequest>> {
        let latest = unix_now_ms() + MAX_FUTURE_SECS * 1000;
        Ok(self
            .owned_files("release", ".req")?
            .into_iter()
            .flat_map(|(uid, bytes)| {
                parse_requests(&bytes)
                    .into_iter()
                    .filter(move |request| request.uid == uid)
            })
            .filter(|request| request.time_unix_ms > since_unix_ms)
            .filter(|request| request.time_unix_ms <= latest)
            .collect())
    }

    /// Gail's remembered VRAM per GPU UUID: the largest observation of any
    /// user that is younger than `max_age_secs`.
    pub fn gail_seen(&self, max_age_secs: u64) -> std::io::Result<BTreeMap<String, GailSeen>> {
        let now = unix_now();
        let mut merged: BTreeMap<String, GailSeen> = BTreeMap::new();
        for (_, bytes) in self.owned_files("gail-seen", ".json")? {
            let Ok(map) = serde_json::from_slice::<BTreeMap<String, GailSeen>>(&bytes) else {
                continue;
            };
            for (uuid, seen) in map {
                if now.saturating_sub(seen.time_unix) > max_age_secs
                    || seen.time_unix > now + MAX_FUTURE_SECS
                {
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
        Ok(merged)
    }

    /// Remember Gail's VRAM now resident per GPU. An observation replaces the
    /// caller's previous one when it is at least as large or the previous one
    /// has expired, so a shrinking or restarting server keeps the larger
    /// reservation until `max_age_secs` has passed. A failed write is an
    /// error: the next caller would not see Gail's reservation.
    pub fn remember_gail(
        &self,
        resident: &BTreeMap<String, u64>,
        max_age_secs: u64,
    ) -> std::io::Result<()> {
        if resident.values().all(|&mib| mib == 0) {
            return Ok(());
        }
        let path = self.own_file("gail-seen", ".json");
        let now = unix_now();
        let mut map: BTreeMap<String, GailSeen> = self
            .read_own("gail-seen", ".json")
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
        if map == before {
            return Ok(());
        }
        self.ensure_dir()?;
        let bytes = serde_json::to_vec_pretty(&map).map_err(std::io::Error::other)?;
        write_atomically(&path, &bytes)
    }
}

/// A release-request file: a list (current) or a single request (the first
/// format); anything else reads as no requests.
fn parse_requests(bytes: &[u8]) -> Vec<ReleaseRequest> {
    serde_json::from_slice::<Vec<ReleaseRequest>>(bytes)
        .or_else(|_| serde_json::from_slice::<ReleaseRequest>(bytes).map(|r| vec![r]))
        .unwrap_or_default()
}

/// The uid owning the file `meta` describes.
fn owner_of(meta: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        current_uid()
    }
}

/// An unpredictable file-name token (16 hex digits from the kernel's
/// random source, else the pid and the clock).
fn random_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 8];
    let random = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !random {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        bytes = (nanos ^ (u64::from(std::process::id()) << 32)).to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The contents of `path` when it is a regular file owned by `uid` of at
/// most [`MAX_FILE_BYTES`]: opened without following a link or blocking (a
/// planted FIFO), then checked on the descriptor, so the file cannot be
/// swapped between the check and the read.
fn read_owned(path: &Path, uid: u32) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != uid {
            return None;
        }
    }
    #[cfg(not(unix))]
    let _ = uid;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE_BYTES).then_some(bytes)
}

/// The uid owning `path` itself (a link is not followed and counts as no
/// owner), or `None` when it is missing or not a regular file.
fn file_owner(path: &Path) -> Option<u32> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(meta.uid())
    }
    #[cfg(not(unix))]
    {
        Some(current_uid())
    }
}

/// Write `bytes` to `path` through a new temporary file (never one that
/// already exists) and a rename, mode 0644. A file at `path` that is not
/// the caller's (planted in the shared directory) is removed first when the
/// caller may (root); otherwise the write fails and says why.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path).is_ok() && file_owner(path) != Some(current_uid()) {
        std::fs::remove_file(path).map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!(
                    "{} is not owned by uid {} (planted by another user?) and cannot be removed: {error}",
                    path.display(),
                    current_uid()
                ),
            )
        })?;
    }
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), unix_now_ms()));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o644);
        }
        let mut file = options.open(&tmp)?;
        // Readable by every user whatever the umask: other users' launchers
        // must see this user's leases and requests.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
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

        /// `/proc/<pid>/stat` with start time `start` (field 22) and a
        /// command name holding spaces and a parenthesis.
        fn stat(&self, pid: u32, start: u64) {
            std::fs::write(
                self.host.proc_root.join(pid.to_string()).join("stat"),
                format!("{pid} (a b) c) S 1 1 1 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 {start} 1000 100\n"),
            )
            .unwrap();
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
            start_time: None,
        }
    }

    #[test]
    fn leases_of_dead_pids_are_stale() {
        let f = Fixture::new("stale");
        f.alive(100);
        f.alive(200);
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        f.store.add(&f.host, lease("webots", 200, 256)).unwrap();
        assert_eq!(f.store.live_leases(&f.host).unwrap().len(), 2);
        f.dies(200);
        let live = f.store.live_leases(&f.host).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].purpose, "aarnn");
        assert_eq!(f.store.all_leases().unwrap().len(), 2);
    }

    #[test]
    fn re_leasing_replaces_and_unlease_removes() {
        let f = Fixture::new("replace");
        f.alive(100);
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        f.store.add(&f.host, lease("aarnn", 100, 1024)).unwrap();
        let live = f.store.live_leases(&f.host).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].mib, 1024);
        assert_eq!(f.store.remove(&f.host, "aarnn", Some(999)).unwrap(), 0);
        assert_eq!(f.store.remove(&f.host, "aarnn", None).unwrap(), 1);
        assert!(f.store.live_leases(&f.host).unwrap().is_empty());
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
            .request_release(&f.host, Some("webots"), None, &|_| false)
            .unwrap();
        assert!(report.matched.is_empty());
        assert!(
            f.store
                .release_requested_since(before, "aarnn", Some(0), Some("GPU-a"))
                .is_none()
        );
        let report = f
            .store
            .request_release(&f.host, None, Some("GPU-a"), &|_| false)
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
        let report = f
            .store
            .request_release(&f.host, None, None, &|_| false)
            .unwrap();
        assert!(report.signalled.is_empty());
        assert_eq!(report.signal_errors.len(), 1);
    }

    #[test]
    fn gail_memory_keeps_the_larger_reservation_until_it_expires() {
        let f = Fixture::new("gail");
        let mut now = BTreeMap::new();
        now.insert("GPU-a".to_string(), 8806u64);
        f.store.remember_gail(&now, 900).unwrap();
        now.insert("GPU-a".to_string(), 0);
        f.store.remember_gail(&now, 900).unwrap();
        assert_eq!(
            f.store.gail_seen(900).unwrap().get("GPU-a").map(|s| s.mib),
            Some(8806)
        );
        now.insert("GPU-a".to_string(), 5452);
        f.store.remember_gail(&now, 900).unwrap();
        assert_eq!(
            f.store.gail_seen(900).unwrap().get("GPU-a").map(|s| s.mib),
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
        assert!(f.store.gail_seen(900).unwrap().is_empty());
    }

    #[test]
    fn files_and_entries_not_owned_by_their_uid_are_ignored() {
        let f = Fixture::new("planted");
        f.alive(100);
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        let me = current_uid();
        let other = me.wrapping_add(1);
        // A file named after another uid but owned by the caller: planted.
        let mut forged = lease("webots", 100, 99_999);
        forged.uid = other;
        std::fs::write(
            f.store.dir().join(format!("leases-{other}.json")),
            serde_json::to_vec(&vec![forged.clone()]).unwrap(),
        )
        .unwrap();
        // An entry in the caller's own file carrying another uid.
        let mut leases = f.store.own_leases();
        leases.push(forged);
        f.store.write_own_leases(&leases).unwrap();
        let all = f.store.all_leases().unwrap();
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!(all[0].purpose, "aarnn");
        // A release request planted under another uid is not seen either.
        let planted = ReleaseRequest {
            time_unix_ms: unix_now_ms(),
            purpose: None,
            device: None,
            requester_pid: 1,
            uid: other,
        };
        std::fs::write(
            f.store.dir().join(format!("release-{other}.req")),
            serde_json::to_vec(&planted).unwrap(),
        )
        .unwrap();
        assert!(
            f.store
                .release_requested_since(0, "aarnn", Some(0), Some("GPU-a"))
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_a_file_is_ignored_and_replaced() {
        let f = Fixture::new("link");
        f.alive(100);
        f.store.ensure_dir().unwrap();
        let target = f.root.join("elsewhere.json");
        std::fs::write(
            &target,
            serde_json::to_vec(&vec![lease("x", 100, 1)]).unwrap(),
        )
        .unwrap();
        let own = f.store.own_file("leases", ".json");
        std::os::unix::fs::symlink(&target, &own).unwrap();
        assert!(f.store.all_leases().unwrap().is_empty());
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        assert!(
            !std::fs::symlink_metadata(&own)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(f.store.all_leases().unwrap().len(), 1);
        // The link's target was not written through.
        let kept: Vec<Lease> = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(kept[0].purpose, "x");
    }

    #[cfg(unix)]
    #[test]
    fn a_users_lease_on_someone_elses_pid_does_not_count() {
        if current_uid() == 0 {
            return; // root's leases may name any pid
        }
        let root = std::env::temp_dir().join(format!(
            "nm-gpu-lease-foreignpid-{}-{}",
            std::process::id(),
            unix_now_ms()
        ));
        let host = Host {
            run_dir: root.join("run"),
            ..Host::default()
        };
        let store = LeaseStore::for_host(&host);
        // pid 1 (init) belongs to root, the caller's own pid to the caller.
        store.add(&host, lease("forged", 1, 99_999)).unwrap();
        let mut mine = lease("mine", std::process::id(), 64);
        mine.start_time = host.pid_start_time(std::process::id());
        store.add(&host, mine).unwrap();
        let live = store.live_leases(&host).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(live.len(), 1, "{live:?}");
        assert_eq!(live[0].purpose, "mine");
    }

    #[test]
    fn a_second_release_request_does_not_hide_the_first() {
        let f = Fixture::new("tworeq");
        let before = unix_now_ms().saturating_sub(1);
        f.store
            .request_release(&f.host, Some("webots"), None, &|_| false)
            .unwrap();
        f.store
            .request_release(&f.host, Some("aarnn"), None, &|_| false)
            .unwrap();
        for purpose in ["webots", "aarnn"] {
            assert!(
                f.store
                    .release_requested_since(before, purpose, Some(0), Some("GPU-a"))
                    .is_some(),
                "{purpose} request lost"
            );
        }
        // The first file format (one request) is still read.
        let single = ReleaseRequest {
            time_unix_ms: unix_now_ms() + 5,
            purpose: Some("dphys".to_string()),
            device: None,
            requester_pid: 1,
            uid: current_uid(),
        };
        std::fs::write(
            f.store.own_file("release", ".req"),
            serde_json::to_vec(&single).unwrap(),
        )
        .unwrap();
        assert!(
            f.store
                .release_requested_since(before, "dphys", None, None)
                .is_some()
        );
    }

    #[test]
    fn the_arbiter_lock_can_be_taken_repeatedly() {
        let f = Fixture::new("lock");
        drop(f.store.lock_arbiter().unwrap());
        drop(f.store.lock_arbiter().unwrap());
    }

    #[test]
    fn a_held_arbiter_lock_times_out_instead_of_hanging() {
        let f = Fixture::new("locktimeout");
        // flock locks belong to the open file, so a second open in the same
        // process conflicts like another process would.
        let held = f.store.lock_arbiter().unwrap();
        let started = std::time::Instant::now();
        let error = f
            .store
            .lock_arbiter_within(std::time::Duration::from_millis(200))
            .err()
            .expect("the second lock must not be granted");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        drop(held);
        drop(f.store.lock_arbiter().unwrap());
    }

    #[test]
    fn timestamps_from_the_future_are_ignored() {
        let f = Fixture::new("future");
        let far = unix_now() + 10 * MAX_FUTURE_SECS;
        let mut planted = BTreeMap::new();
        planted.insert(
            "GPU-a".to_string(),
            GailSeen {
                mib: 99_999_999,
                time_unix: far,
            },
        );
        f.store.ensure_dir().unwrap();
        std::fs::write(
            f.store.own_file("gail-seen", ".json"),
            serde_json::to_vec(&planted).unwrap(),
        )
        .unwrap();
        assert!(f.store.gail_seen(3600).unwrap().is_empty());
        let request = ReleaseRequest {
            time_unix_ms: far * 1000,
            purpose: None,
            device: None,
            requester_pid: 1,
            uid: current_uid(),
        };
        std::fs::write(
            f.store.own_file("release", ".req"),
            serde_json::to_vec(&vec![request]).unwrap(),
        )
        .unwrap();
        assert!(
            f.store
                .release_requested_since(0, "aarnn", Some(0), Some("GPU-a"))
                .is_none()
        );
    }

    // Review finding 5: a lease passed to whatever process reused its pid.
    #[test]
    fn a_reused_pid_does_not_inherit_a_lease() {
        let f = Fixture::new("reuse");
        f.alive(100);
        f.stat(100, 1111);
        let mut held = lease("webots", 100, 512);
        held.start_time = f.host.pid_start_time(100);
        assert_eq!(held.start_time, Some(1111));
        f.store.add(&f.host, held).unwrap();
        assert_eq!(f.store.live_leases(&f.host).unwrap().len(), 1);
        // The holder exited and pid 100 now belongs to another process.
        f.stat(100, 2222);
        assert!(f.store.live_leases(&f.host).unwrap().is_empty());
    }

    // Review finding 3: a missing lease directory read as "no leases".
    #[test]
    fn a_missing_lease_directory_is_an_error_not_empty() {
        let f = Fixture::new("missing");
        assert!(!f.store.dir().exists());
        assert!(f.store.live_leases(&f.host).is_err());
        assert!(f.store.gail_seen(900).is_err());
        assert!(f.store.release_requests_since(0).is_err());
    }

    // Review finding 3: a failed write of Gail's VRAM was ignored.
    #[cfg(unix)]
    #[test]
    fn a_failed_gail_memory_write_is_an_error() {
        if current_uid() == 0 {
            return; // root writes through a read-only mode
        }
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new("gailro");
        f.store.ensure_dir().unwrap();
        std::fs::set_permissions(f.store.dir(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let mut now = BTreeMap::new();
        now.insert("GPU-a".to_string(), 8806u64);
        let result = f.store.remember_gail(&now, 900);
        std::fs::set_permissions(f.store.dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn an_oversized_file_is_ignored() {
        let f = Fixture::new("big");
        f.alive(100);
        f.store.add(&f.host, lease("aarnn", 100, 512)).unwrap();
        let path = f.store.own_file("leases", ".json");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.resize(MAX_FILE_BYTES as usize + 1, b' ');
        std::fs::write(&path, bytes).unwrap();
        assert!(f.store.all_leases().unwrap().is_empty());
    }

    // Round 2, item 6: leases from the previous version have no start time.
    #[test]
    fn a_lease_without_a_start_time_reserves_but_is_never_signalled() {
        let f = Fixture::new("legacy");
        f.alive(100);
        f.stat(100, 1111);
        let mut old = lease("webots", 100, 512);
        old.notify = Notify::Signal;
        assert!(old.start_time.is_none());
        f.store.add(&f.host, old).unwrap();
        assert_eq!(f.store.live_leases(&f.host).unwrap().len(), 1);
        let report = f
            .store
            .request_release(&f.host, None, None, &|_| false)
            .unwrap();
        assert!(report.signalled.is_empty());
        assert!(
            report.signal_errors[0].1.contains("no start time"),
            "{report:?}"
        );
        f.dies(100);
        assert!(f.store.live_leases(&f.host).unwrap().is_empty());
    }

    // Round 2, item 7: a file planted under the caller's name, which the
    // caller cannot remove, blocked its writes until reboot.
    #[test]
    fn a_planted_file_the_caller_cannot_remove_is_routed_around() {
        let f = Fixture::new("planted-gail");
        f.store.ensure_dir().unwrap();
        // Stand-in for another user's file: a directory remove_file fails on.
        let primary = f
            .store
            .dir()
            .join(format!("gail-seen-{}.json", current_uid()));
        std::fs::create_dir(&primary).unwrap();
        let mut now = BTreeMap::new();
        now.insert("GPU-a".to_string(), 8806u64);
        f.store.remember_gail(&now, 900).unwrap();
        assert_eq!(
            f.store.gail_seen(900).unwrap().get("GPU-a").map(|s| s.mib),
            Some(8806)
        );
        // The same alternate is reused, not a new one per call.
        now.insert("GPU-a".to_string(), 9000u64);
        f.store.remember_gail(&now, 900).unwrap();
        let alternates = std::fs::read_dir(f.store.dir())
            .unwrap()
            .flatten()
            .filter(|e| e.path() != primary)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("gail-seen-{}.", current_uid()))
            })
            .count();
        assert_eq!(alternates, 1);
        assert_eq!(
            f.store.gail_seen(900).unwrap().get("GPU-a").map(|s| s.mib),
            Some(9000)
        );
        // An alternate name of another uid planted by the caller is ignored.
        let other = current_uid().wrapping_add(1);
        std::fs::write(
            f.store.dir().join(format!("gail-seen-{other}.abcd.json")),
            r#"{"GPU-b":{"mib":1,"time_unix":0}}"#,
        )
        .unwrap();
        assert!(!f.store.gail_seen(u64::MAX).unwrap().contains_key("GPU-b"));
    }
}
