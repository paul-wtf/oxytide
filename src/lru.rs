//! A map that forgets what was used least recently once it holds too much.
//!
//! Each entry has a cost (bytes, or 1 to count entries). The caller advances a frame counter; an
//! entry read in the current or the previous frame is never dropped, so what is on screen stays
//! even when it alone is over the budget (then the map holds more until it scrolls away).

use std::borrow::Borrow;
use std::cell::Cell;
use std::collections::HashMap;
use std::hash::Hash;

struct Entry<V> {
    value: V,
    cost: usize,
    used: Cell<u64>,
}

pub struct Lru<K, V> {
    map: HashMap<K, Entry<V>>,
    budget: usize,
    total: usize,
    frame: u64,
}

impl<K: Hash + Eq + Clone, V> Lru<K, V> {
    /// At most `budget` in summed costs.
    pub fn new(budget: usize) -> Self {
        Self { map: HashMap::new(), budget, total: 0, frame: 1 }
    }

    /// A new frame begins: what was read two frames ago may go now.
    pub fn next_frame(&mut self) {
        self.frame += 1;
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let entry = self.map.get(key)?;
        entry.used.set(self.frame);
        Some(&entry.value)
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let entry = self.map.get_mut(key)?;
        entry.used.set(self.frame);
        Some(&mut entry.value)
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.contains_key(key)
    }

    /// Add (or replace) an entry; returns the keys that were dropped to make room.
    #[allow(clippy::needless_pass_by_value, reason = "a map takes its keys")]
    pub fn insert(&mut self, key: K, value: V, cost: usize) -> Vec<K> {
        if let Some(old) = self.map.insert(key.clone(), Entry { value, cost, used: Cell::new(self.frame) }) {
            self.total -= old.cost;
        }
        self.total += cost;
        let mut dropped = Vec::new();
        while self.total > self.budget {
            let oldest = self
                .map
                .iter()
                .filter(|(k, e)| e.used.get() + 1 < self.frame && **k != key)
                .min_by_key(|(_, e)| e.used.get())
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            if let Some(entry) = self.map.remove(&oldest) {
                self.total -= entry.cost;
            }
            dropped.push(oldest);
        }
        dropped
    }

    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let entry = self.map.remove(key)?;
        self.total -= entry.cost;
        Some(entry.value)
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.total = 0;
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// The summed cost of everything held.
    #[cfg(test)]
    pub fn total(&self) -> usize {
        self.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_the_least_recently_used_but_never_what_is_on_screen() {
        let mut lru: Lru<String, u32> = Lru::new(3);
        for (i, k) in ["a", "b", "c"].into_iter().enumerate() {
            assert_eq!(lru.insert(k.into(), i as u32, 1), Vec::<String>::new());
        }
        lru.next_frame();
        lru.next_frame();
        // "a" and "c" are read again: "b" is now the oldest
        assert_eq!(lru.get("a"), Some(&0));
        assert_eq!(lru.get("c"), Some(&2));
        lru.next_frame();
        lru.next_frame();
        assert_eq!(lru.insert("d".into(), 3, 1), vec!["b".to_string()]);
        assert!(lru.contains_key("a") && !lru.contains_key("b"));
        assert_eq!(lru.total(), 3);

        // everything was just used: the map grows instead of dropping it
        for k in ["a", "c", "d"] {
            lru.get(k);
        }
        assert_eq!(lru.insert("e".into(), 4, 1), Vec::<String>::new());
        assert_eq!(lru.len(), 4);
        // a frame later the oldest go again
        lru.next_frame();
        lru.next_frame();
        let dropped = lru.insert("f".into(), 5, 1);
        assert_eq!(dropped.len(), 2);
        assert_eq!(lru.total(), 3);

        // replacing keeps the cost right
        lru.insert("f".into(), 6, 2);
        assert_eq!(lru.get("f"), Some(&6));
        assert!(lru.total() <= 3 || lru.len() == 2);
        assert_eq!(lru.remove("f"), Some(6));
        lru.clear();
        assert_eq!((lru.len(), lru.total()), (0, 0));
    }
}
