//! How often a source or an install may be heard: counted per fixed window, with time a
//! parameter. Nothing here is kept on disk, and a source is only ever a key in this table.

use std::collections::HashMap;

struct Slot {
    until_ms: i64,
    used: u64,
}

/// Allowances by key, at most `most_keys` at once. Full of windows still open, it refuses a
/// key it has not seen rather than grow.
pub struct Limiter {
    slots: HashMap<String, Slot>,
    most_keys: usize,
}

impl Limiter {
    pub fn new(most_keys: usize) -> Limiter {
        Limiter { slots: HashMap::new(), most_keys }
    }

    /// Whether `key` has already reached `most` within its active window at `now`.
    pub fn is_exhausted(&self, key: &str, most: u64, now: i64) -> bool {
        self.slots.get(key).is_some_and(|slot| slot.until_ms > now && slot.used >= most)
    }

    /// Takes `cost` from what `key` may use in the window of `window_ms` it is in at `now`:
    /// `most` in all. `false`: it would go over, and nothing is taken.
    pub fn take(&mut self, key: &str, cost: u64, most: u64, window_ms: i64, now: i64) -> bool {
        if let Some(slot) = self.slots.get_mut(key).filter(|slot| slot.until_ms > now) {
            if slot.used.saturating_add(cost) > most {
                return false;
            }
            slot.used += cost;
            return true;
        }
        if cost > most {
            return false;
        }
        if self.slots.len() >= self.most_keys {
            self.slots.retain(|_, slot| slot.until_ms > now);
        }
        if self.slots.len() >= self.most_keys && !self.slots.contains_key(key) {
            return false;
        }
        self.slots.insert(key.to_owned(), Slot { until_ms: now + window_ms, used: cost });
        true
    }

    /// Gives back what a `take` took, when what it was taken for did not happen.
    pub fn give(&mut self, key: &str, cost: u64) {
        if let Some(slot) = self.slots.get_mut(key) {
            slot.used = slot.used.saturating_sub(cost);
        }
    }

    /// How many keys are held, open or not.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}
