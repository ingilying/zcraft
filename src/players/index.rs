//! Sparse spatial index mapping chunk coordinates (optionally scoped by dimension)
//! to sets of player UUIDs or world entity IDs.
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    hash::Hash,
};

#[derive(Debug)]
pub(super) struct ChunkIndex<K, V>(pub(super) HashMap<K, HashSet<V>>);

impl<K, V> Default for ChunkIndex<K, V> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K, V> ChunkIndex<K, V>
where
    K: Copy + Eq + Hash,
    V: Copy + Eq + Hash,
{
    pub(super) fn insert(&mut self, key: K, value: V) {
        self.0.entry(key).or_default().insert(value);
    }

    pub(super) fn remove(&mut self, key: K, value: V) {
        if let Entry::Occupied(mut bucket) = self.0.entry(key) {
            bucket.get_mut().remove(&value);
            if bucket.get().is_empty() {
                bucket.remove();
            }
        }
    }

    pub(super) fn at(&self, key: K) -> impl Iterator<Item = V> + '_ {
        self.0.get(&key).into_iter().flatten().copied()
    }

    pub(super) fn take(&mut self, key: K) -> impl Iterator<Item = V> + use<K, V> {
        self.0.remove(&key).into_iter().flatten()
    }
}
