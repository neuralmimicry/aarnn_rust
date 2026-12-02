// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A small time-to-live cache whose misses are single-flight.
//!
//! Polled routes (a robot streams frames several times a second) would
//! otherwise repeat the same remote read on every request. Callers that miss
//! the same key at the same time share one fetch: the first runs it, the rest
//! wait for its result. The map lock is held only to find or insert the
//! entry, never across the fetch, so a slow fetch for one key cannot block
//! another key.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

type Slot<V> = Arc<OnceCell<(Instant, V)>>;

pub(crate) struct SingleFlightCache<K, V> {
    ttl: Duration,
    max_entries: usize,
    entries: Mutex<HashMap<K, Slot<V>>>,
}

impl<K, V> SingleFlightCache<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    /// `max_entries` bounds the map: when it is reached, expired entries are
    /// dropped, and if none have expired the map is cleared.
    pub(crate) fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The cached value for `key` if it is younger than the TTL; otherwise
    /// the result of `fetch`, shared with every concurrent caller for `key`.
    /// An error is not cached: it goes to the caller whose fetch failed, and
    /// the next caller (including one already waiting) fetches again.
    pub(crate) async fn get_or_try_fetch<E, F, Fut>(&self, key: &K, fetch: F) -> Result<V, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<V, E>>,
    {
        let slot = self.slot(key);
        slot.get_or_try_init(|| async { fetch().await.map(|value| (Instant::now(), value)) })
            .await
            .map(|(_, value)| value.clone())
    }

    /// Like [`Self::get_or_try_fetch`] for a fetch that cannot fail, so its
    /// result (which may itself describe a failure) is cached for the TTL.
    pub(crate) async fn get_or_fetch<F, Fut>(&self, key: &K, fetch: F) -> V
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = V>,
    {
        let slot = self.slot(key);
        slot.get_or_init(|| async { (Instant::now(), fetch().await) })
            .await
            .1
            .clone()
    }

    /// Forgets `key`, so the next caller fetches afresh.
    pub(crate) fn invalidate(&self, key: &K) {
        self.lock().remove(key);
    }

    /// The live slot for `key`: the cached or in-flight one, or a new empty
    /// slot when the cached value has expired.
    fn slot(&self, key: &K) -> Slot<V> {
        let now = Instant::now();
        let mut entries = self.lock();
        if let Some(slot) = entries.get(key).filter(|slot| self.is_live(slot, now)) {
            return Arc::clone(slot);
        }
        if entries.len() >= self.max_entries {
            entries.retain(|_, slot| self.is_live(slot, now));
            if entries.len() >= self.max_entries {
                entries.clear();
            }
        }
        let slot: Slot<V> = Arc::new(OnceCell::new());
        entries.insert(key.clone(), Arc::clone(&slot));
        slot
    }

    /// In flight, or filled less than the TTL ago.
    fn is_live(&self, slot: &Slot<V>, now: Instant) -> bool {
        slot.get()
            .is_none_or(|(filled, _)| now.saturating_duration_since(*filled) < self.ttl)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<K, Slot<V>>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn concurrent_misses_share_one_fetch() {
        let cache = Arc::new(SingleFlightCache::<String, u32>::new(
            Duration::from_secs(5),
            8,
        ));
        let fetches = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let cache = Arc::clone(&cache);
            let fetches = Arc::clone(&fetches);
            tasks.push(tokio::spawn(async move {
                cache
                    .get_or_fetch(&"net".to_string(), || async move {
                        fetches.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        7
                    })
                    .await
            }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap(), 7);
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn expired_values_are_fetched_again() {
        let cache = SingleFlightCache::<&str, u32>::new(Duration::from_millis(300), 8);
        assert_eq!(cache.get_or_fetch(&"net", || async { 1 }).await, 1);
        assert_eq!(cache.get_or_fetch(&"net", || async { 2 }).await, 1);
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert_eq!(cache.get_or_fetch(&"net", || async { 3 }).await, 3);
        cache.invalidate(&"net");
        assert_eq!(cache.get_or_fetch(&"net", || async { 4 }).await, 4);
    }

    #[tokio::test]
    async fn errors_are_not_cached() {
        let cache = SingleFlightCache::<&str, u32>::new(Duration::from_secs(5), 8);
        let first: Result<u32, &str> = cache
            .get_or_try_fetch(&"net", || async { Err("down") })
            .await;
        assert_eq!(first, Err("down"));
        let second: Result<u32, &str> = cache.get_or_try_fetch(&"net", || async { Ok(9) }).await;
        assert_eq!(second, Ok(9));
        let third: Result<u32, &str> = cache.get_or_try_fetch(&"net", || async { Ok(10) }).await;
        assert_eq!(third, Ok(9), "a success is cached");
    }

    #[tokio::test]
    async fn the_map_stays_bounded() {
        let cache = SingleFlightCache::<u32, u32>::new(Duration::from_secs(5), 4);
        for key in 0..50 {
            cache.get_or_fetch(&key, || async move { key }).await;
        }
        assert!(cache.lock().len() <= 4);
    }
}
