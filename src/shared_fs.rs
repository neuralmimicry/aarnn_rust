// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use anyhow::{Context, anyhow};
use fs2::FileExt;
use serde::{Serialize, de::DeserializeOwned};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create parent dir '{}'", parent.display()))?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", fastrand::u32(..)));
    let mut file = File::create(&tmp_path)
        .with_context(|| format!("failed to create temp file '{}'", tmp_path.display()))?;
    std::io::Write::write_all(&mut file, bytes)
        .with_context(|| format!("failed to write temp file '{}'", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to flush temp file '{}'", tmp_path.display()))?;
    std::fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed to rename temp file '{}' to '{}'",
            tmp_path.display(),
            path.display()
        )
    })?;
    if let Some(parent) = path.parent() {
        File::open(parent)
            .with_context(|| format!("failed to open parent '{}'", parent.display()))?
            .sync_all()
            .with_context(|| format!("failed to flush parent '{}'", parent.display()))?;
    }
    Ok(())
}

/// Write `path` atomically from `write`, which writes into a buffered
/// temporary file in `path`'s directory. The file is flushed, fsynced and
/// renamed over `path`, then the directory is fsynced (best effort), so a
/// crash or an error never leaves a truncated `path`; a failed write
/// removes its temporary file. Returns the bytes written.
///
/// For payloads too large to hold in memory (a snapshot serialised as it is
/// written); [`atomic_write`] writes bytes already in memory.
pub fn atomic_write_streamed<F>(path: &Path, write: F) -> anyhow::Result<u64>
where
    F: FnOnce(&mut std::io::BufWriter<File>) -> anyhow::Result<()>,
{
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create parent dir '{}'", parent.display()))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Hidden and without the target's extension, so nothing that lists the
    // directory's snapshots picks up a partial one. Unique in the process
    // by a counter: imports seed the thread's `fastrand` generator, so two
    // threads can draw the same "random" number.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp_path = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let written = (|| {
        let file = File::create(&tmp_path)
            .with_context(|| format!("failed to create temp file '{}'", tmp_path.display()))?;
        let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
        write(&mut out)
            .with_context(|| format!("failed to write temp file '{}'", tmp_path.display()))?;
        let file = out
            .into_inner()
            .map_err(|error| error.into_error())
            .with_context(|| format!("failed to write temp file '{}'", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to flush temp file '{}'", tmp_path.display()))?;
        let bytes = file
            .metadata()
            .with_context(|| format!("failed to stat temp file '{}'", tmp_path.display()))?
            .len();
        drop(file);
        std::fs::rename(&tmp_path, path).with_context(|| {
            format!(
                "failed to rename temp file '{}' to '{}'",
                tmp_path.display(),
                path.display()
            )
        })?;
        Ok(bytes)
    })();
    match written {
        Ok(bytes) => {
            if let Ok(directory) = File::open(parent) {
                let _ = directory.sync_all();
            }
            Ok(bytes)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(error)
        }
    }
}

pub fn read_if_exists(path: &Path) -> anyhow::Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let data = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read '{}'", path.display()))?;
    Ok(Some(data))
}

pub fn file_modified_ms(path: &Path) -> anyhow::Result<Option<u64>> {
    if !path.exists() {
        return Ok(None);
    }
    let modified = std::fs::metadata(path)
        .with_context(|| format!("failed to stat '{}'", path.display()))?
        .modified()
        .with_context(|| format!("failed to read mtime for '{}'", path.display()))?;
    Ok(Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    ))
}

pub fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .with_context(|| format!("failed to encode JSON for '{}'", path.display()))?;
    atomic_write(path, &bytes)
}

pub fn read_json_if_exists<T: DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    let Some(raw) = read_if_exists(path)? else {
        return Ok(None);
    };
    let value = serde_json::from_str::<T>(&raw)
        .with_context(|| format!("failed to parse JSON from '{}'", path.display()))?;
    Ok(Some(value))
}

pub struct FileLease {
    file: File,
}

impl Drop for FileLease {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub fn try_acquire_lease(path: &Path) -> anyhow::Result<Option<FileLease>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create lease dir '{}'", parent.display()))?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("failed to open lease '{}'", path.display()))?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(FileLease { file })),
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(err) => Err(anyhow!(
            "failed to acquire lease '{}': {}",
            path.display(),
            err
        )),
    }
}

/// [`try_acquire_lease`] for a lease in a directory that must already
/// exist: it never creates the directory, so a deleted workspace stays
/// deleted. `Ok(None)` while another holder has the lease; an error of kind
/// [`std::io::ErrorKind::NotFound`] when the directory is gone.
pub fn try_acquire_existing_lease(path: &Path) -> std::io::Result<Option<FileLease>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(FileLease { file })),
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(err) => Err(err),
    }
}

pub async fn acquire_lease_with_timeout(
    path: PathBuf,
    timeout: Duration,
    retry_interval: Duration,
) -> anyhow::Result<FileLease> {
    let started = Instant::now();
    loop {
        let lease_path = path.clone();
        let lease = tokio::task::spawn_blocking(move || try_acquire_lease(&lease_path))
            .await
            .context("lease acquisition task failed")??;
        if let Some(lease) = lease {
            return Ok(lease);
        }
        if started.elapsed() >= timeout {
            return Err(anyhow!("timed out waiting for lease '{}'", path.display()));
        }
        tokio::time::sleep(retry_interval).await;
    }
}
