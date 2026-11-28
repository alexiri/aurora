//! A bounded cache with one lifetime, for the lookups a connector repeats.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::secret::lock;

/// The most entries a cache keeps.
pub const CACHE_MAX: usize = 2048;

/// A bounded cache with one lifetime.
#[derive(Debug)]
pub struct Cache<K, V> {
    ttl: Duration,
    map: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Hash + Eq, V: Clone> Cache<K, V> {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            map: Mutex::new(HashMap::new()),
        }
    }

    pub fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        lock(&self.map)
            .get(key)
            .filter(|(at, _)| at.elapsed() < self.ttl)
            .map(|(_, v)| v.clone())
    }

    pub fn put(&self, key: K, value: V) {
        let mut m = lock(&self.map);
        m.retain(|_, (at, _)| at.elapsed() < self.ttl);
        if m.len() >= CACHE_MAX && !m.contains_key(&key) {
            m.clear();
        }
        m.insert(key, (Instant::now(), value));
    }
}
