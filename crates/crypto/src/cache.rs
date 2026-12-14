//! A small thread-safe cache with a hard size limit and FIFO eviction.
//!
//! FIFO (oldest entry out first) is deliberately simple. If hit rates matter
//! more than simplicity, swap this for an LRU; the `Verifier` only uses
//! `get` and `insert`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Cache keys are 32-byte fingerprints (BLAKE3).
pub type Fingerprint = [u8; 32];

pub struct BoundedCache<V> {
    capacity: usize,
    inner: Mutex<Inner<V>>,
}

struct Inner<V> {
    map: HashMap<Fingerprint, V>,
    /// Insertion order, oldest first.
    order: VecDeque<Fingerprint>,
}

impl<V: Clone> BoundedCache<V> {
    /// A capacity of 0 disables the cache.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    pub fn get(&self, key: &Fingerprint) -> Option<V> {
        self.lock().map.get(key).cloned()
    }

    pub fn insert(&self, key: Fingerprint, value: V) {
        if self.capacity == 0 {
            return;
        }
        let mut inner = self.lock();
        if inner.map.insert(key, value).is_none() {
            inner.order.push_back(key);
            if inner.order.len() > self.capacity {
                if let Some(oldest) = inner.order.pop_front() {
                    inner.map.remove(&oldest);
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.lock().map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A panic while holding the lock cannot leave the map half-updated, so
    /// recovering from poisoning is safe here.
    fn lock(&self) -> MutexGuard<'_, Inner<V>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> Fingerprint {
        [n; 32]
    }

    #[test]
    fn evicts_oldest_when_full() {
        let cache = BoundedCache::new(2);
        cache.insert(key(1), 1);
        cache.insert(key(2), 2);
        cache.insert(key(3), 3);

        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&key(1)), None);
        assert_eq!(cache.get(&key(2)), Some(2));
        assert_eq!(cache.get(&key(3)), Some(3));
    }

    #[test]
    fn zero_capacity_stores_nothing() {
        let cache = BoundedCache::new(0);
        cache.insert(key(1), 1);
        assert!(cache.is_empty());
        assert_eq!(cache.get(&key(1)), None);
    }

    #[test]
    fn reinserting_a_key_does_not_grow_the_cache() {
        let cache = BoundedCache::new(2);
        cache.insert(key(1), 1);
        cache.insert(key(1), 1);
        cache.insert(key(2), 2);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&key(1)), Some(1));
    }
}
