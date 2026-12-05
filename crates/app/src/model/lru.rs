use std::collections::HashMap;
use std::hash::Hash;

/// Small least-recently-used cache for icons and thumbnails, limited by entry count and,
/// optionally, by total cost (e.g. bytes of image data).
/// Recency is a counter per entry; eviction scans for the oldest, which is fine at the sizes
/// used here (≤ a few thousand) and keeps memory to one map.
pub struct LruCache<K: Hash + Eq + Clone, V> {
    cap: usize,
    budget: Option<usize>,
    used: usize,
    tick: u64,
    /// key → (last use, cost, value)
    map: HashMap<K, (u64, usize, V)>,
}

impl<K: Hash + Eq + Clone, V> LruCache<K, V> {
    /// At most `cap` entries.
    pub fn new(cap: usize) -> Self {
        assert!(cap > 0, "LruCache capacity must be positive");
        Self {
            cap,
            budget: None,
            used: 0,
            tick: 0,
            map: HashMap::with_capacity(cap),
        }
    }

    /// Limited by total cost (see `put_sized`) instead of entry count.
    pub fn with_budget(budget: usize) -> Self {
        Self {
            cap: usize::MAX,
            budget: Some(budget),
            used: 0,
            tick: 0,
            map: HashMap::new(),
        }
    }

    pub fn get(&mut self, k: &K) -> Option<&V> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|(last, _, v)| {
            *last = t;
            &*v
        })
    }

    pub fn put(&mut self, k: K, v: V) {
        self.put_sized(k, v, 0);
    }

    /// Insert with a cost. Least-recently-used entries are evicted until both the count cap and
    /// the budget fit; an entry larger than the whole budget is kept on its own.
    pub fn put_sized(&mut self, k: K, v: V, cost: usize) {
        self.tick += 1;
        if let Some((_, old_cost, _)) = self.map.remove(&k) {
            self.used -= old_cost;
        }
        while !self.map.is_empty()
            && (self.map.len() >= self.cap || self.budget.is_some_and(|b| self.used + cost > b))
        {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, (t, _, _))| *t)
                .map(|(k, _)| k.clone());
            if let Some((_, c, _)) = oldest.and_then(|o| self.map.remove(&o)) {
                self.used -= c;
            }
        }
        self.used += cost;
        self.map.insert(k, (self.tick, cost, v));
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    pub fn clear(&mut self) {
        self.map.clear();
        self.used = 0;
    }
}
