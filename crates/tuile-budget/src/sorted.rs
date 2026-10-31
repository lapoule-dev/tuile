// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The maps the budget keeps from one step to the next, changed by what a
//! step touches.
//!
//! [`SortedMap`] is an ordered map whose change costs its own path in the
//! tree: a B-tree whose nodes live in a slab (`btree-slab`), so a node freed
//! is the next one taken and nothing is allocated once the maps have grown
//! to the view. A sorted vector (what it replaced) keeps its room too, but
//! an insertion or a removal shifts every entry after it: O(view) per
//! change, which the step's `work` did not count.
//!
//! Why `btree-slab`, pre-1.0, in the wasm path (rule 8). The standard
//! library's `BTreeMap` allocates a node on a split and frees one on a
//! merge: measured on the tour, the internal allocations per step go
//! p99 31 -> 335. No 1.0 crate keeps a B-tree's nodes in a pool. Of the
//! pooled ones, `btree-slab` (MIT OR Apache-2.0, 6.6 M downloads, last
//! release 2023-10) builds on `slab` and `smallvec`, both established; its
//! 28 `unsafe` are its items' `MaybeUninit`, the re-borrows of its mutable
//! iterators and one pointer re-borrow in its entry API.
//! `btree-plus-store` (0.2.1) carries 166 `unsafe` and an arena crate of
//! its own (`rustc-arena-modified`). Two bugs found in 0.6.1 — `range` on a
//! bound that is not a key ran off the tree, `retain` stopped early — are
//! fixed in lapoule-dev's fork, which also grows the slab by eighths (the
//! map's room stays within an eighth of its nodes) and is pinned by rev.
//! The map is checked against the standard library's by random sequences
//! (the tests below), the fork's own tests likewise.
//!
//! Every map counts what keeping its order costs, in a counter of its own
//! that its owner takes ([`SortedMap::take_upkeep`]) into the step's
//! `work`. What a tree walks for one change is not measured: it is taken
//! from the B-tree's bound, its path, ⌈log2(n + 2)⌉ for n entries. So the
//! decision bound P6.4 holds over (`decide_work_grows_with_changes_not_
//! with_the_view`) bounds the *number* of structural changes — a key added
//! or removed — at the B-tree's cost each; what can be O(view), a pass over
//! a whole map (`retain`, `rebuild`, the keys between two bounds), counts
//! the entries it passes, one by one.

/// A change's path in a tree of `n` entries, the B-tree's bound:
/// ⌈log2(n + 2)⌉.
fn path(n: usize) -> usize {
    (usize::BITS - (n + 1).leading_zeros()) as usize
}

/// The slab a map's nodes live in.
type Nodes<K, V> = btree_slab::SlabByEighths<btree_slab::generic::Node<K, V>>;

/// An ordered map kept from one step to the next. Its accessors mirror
/// `BTreeMap`'s: entries come as `(&K, &V)`, in key order.
pub(super) struct SortedMap<K, V> {
    map: btree_slab::BTreeMapByEighths<K, V>,
    /// What keeping the order cost since the owner last took it.
    upkeep: u64,
}

/// Two neighbours holding this many entries or fewer become one block.
const MERGE: usize = BLOCK - BLOCK / 8;

/// Emptied blocks a map keeps for its next split: one (none: a merge then
/// a split allocate, motion's p99 36 against 30 blocks a step; more: room
/// held for nothing).
const POOL: usize = 1;

/// A block: its keys and its values, as two columns at the same places —
/// a search reads the keys alone, a dense column, however large the values.
#[derive(Clone, Debug)]
struct Block<K, V> {
    keys: Vec<K>,
    vals: Vec<V>,
}

impl<K, V> Default for Block<K, V> {
    fn default() -> Self {
        SortedMap {
            map: btree_slab::BTreeMapByEighths::default(),
            upkeep: 0,
        }
    }
}

impl<K: Ord + Copy + std::fmt::Debug, V: std::fmt::Debug> std::fmt::Debug for SortedMap<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.map.iter()).finish()
    }
}

impl<K: Ord + Copy, V: Clone> Clone for SortedMap<K, V> {
    fn clone(&self) -> Self {
        SortedMap {
            map: self.map.iter().map(|(k, v)| (*k, v.clone())).collect(),
            upkeep: 0,
        }
    }
}

impl<K: Ord + Copy, V: PartialEq> PartialEq for SortedMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.map.len() == other.map.len() && self.map.iter().eq(other.map.iter())
    }
}

impl<K: Ord + Copy, V> SortedMap<K, V> {
    /// Counts `n` entries passed over to keep the order.
    fn kept(&mut self, n: usize) {
        self.upkeep = self.upkeep.saturating_add(n as u64);
    }

    /// What keeping the order cost since the last call: for the step's
    /// `work`.
    pub fn take_upkeep(&mut self) -> u64 {
        std::mem::take(&mut self.upkeep)
    }

    /// The value at `k`.
    pub fn get(&self, k: &K) -> Option<&V> {
        self.map.get(k)
    }

    /// Whether `k` has a value.
    pub fn contains_key(&self, k: &K) -> bool {
        self.map.contains_key(k)
    }

    /// The entries, in key order.
    pub fn iter(&self) -> btree_slab::generic::map::Iter<'_, K, V, Nodes<K, V>> {
        self.map.iter()
    }

    /// The keys, in order.
    pub fn keys(&self) -> impl Iterator<Item = &K> + '_ {
        self.map.keys()
    }

    /// How many entries.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// The entries with keys in `r`, in order.
    pub fn range(&self, r: std::ops::RangeInclusive<K>) -> impl Iterator<Item = (&K, &V)> + '_ {
        self.map.range(r)
    }

    /// Whether the map is empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The value at `k`, to change in place.
    pub fn get_mut(&mut self, k: &K) -> Option<&mut V> {
        self.map.get_mut(k)
    }

    /// Sets `k` to `v`; returns the value it replaces. A new key costs its
    /// path in the tree; a value replaced, none beyond finding it.
    pub fn insert(&mut self, k: K, v: V) -> Option<V> {
        if let Some(x) = self.map.get_mut(&k) {
            return Some(std::mem::replace(x, v));
        }
        self.kept(path(self.map.len()));
        self.map.insert(k, v)
    }
}

    /// Removes `k`; returns its value.
    pub fn remove(&mut self, k: &K) -> Option<V> {
        let v = self.map.remove(k);
        if v.is_some() {
            self.kept(path(self.map.len()));
        }
        v
    }
}

    /// Empties the map, keeping its nodes' room.
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

    /// The map made of `entries`, in place of its own: what a step that
    /// rebuilds it whole passes over.
    pub fn rebuild(&mut self, entries: impl IntoIterator<Item = (K, V)>) {
        self.map.clear();
        for (k, v) in entries {
            self.kept(path(self.map.len()));
            self.map.insert(k, v);
        }
    }

    /// The values, in key order, to change in place (their keys stay).
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> + '_ {
        self.map.values_mut()
    }

    /// Keeps the entries `f` keeps: a pass over every entry.
    pub fn retain(&mut self, mut f: impl FnMut(&K, &mut V) -> bool) {
        self.kept(self.map.len());
        self.map.retain(|k, v| f(k, v));
    }

    /// The keys strictly between `after` and `before` (`None`: unbounded),
    /// in order, into `out`.
    pub fn keys_between(&mut self, after: Option<K>, before: Option<K>, out: &mut Vec<K>) {
        use std::ops::Bound::{Excluded, Unbounded};
        out.clear();
        let lo = after.map_or(Unbounded, Excluded);
        let hi = before.map_or(Unbounded, Excluded);
        if let (Excluded(l), Excluded(h)) = (lo, hi) {
            if l >= h {
                return;
            }
            self.heads[b + 1] = self.blocks[b + 1].head();
            return None;
        }
        if b > 0 && self.blocks[b - 1].len() < BLOCK && i > 0 {
            // The same toward the block before: half its room's worth of
            // the first entries pass to it.
            let room = BLOCK - self.blocks[b - 1].len();
            // The key itself goes before when it falls among the entries
            // passed, which leaves room for it there only when `m < room`.
            let m = room.div_ceil(2).min(i);
            let (left, right) = self.blocks.split_at_mut(b);
            let (prev, cur) = (&mut left[b - 1], &mut right[0]);
            self.upkeep = self.upkeep.saturating_add((BLOCK + m) as u64);
            cur.pass_front(m, prev);
            if i < m {
                let at = prev.len() - m + i;
                self.upkeep = self.upkeep.saturating_add((prev.len() - at + 1) as u64);
                prev.insert(at, k, v);
            } else {
                let at = i - m;
                self.upkeep = self.upkeep.saturating_add((cur.len() - at + 1) as u64);
                cur.insert(at, k, v);
            }
            self.heads[b] = self.blocks[b].head();
            return None;
        }
        // Full, the key past its last: a new block for it, this one left
        // full (keys that come in order fill their blocks).
        if i == BLOCK {
            let mut blk = self.fresh();
            blk.push(k, v);
            self.kept(1 + self.blocks.len() - b);
            self.heads.insert(b + 1, k);
            self.blocks.insert(b + 1, blk);
            return None;
        }
        // Full: its upper half goes to a new block after it.
        let mut upper = self.fresh();
        self.blocks[b].move_from(BLOCK / 2, &mut upper);
        self.kept(BLOCK - BLOCK / 2 + self.blocks.len() - b);
        self.heads.insert(b + 1, upper.head());
        self.blocks.insert(b + 1, upper);
        let (into, i) = if i <= BLOCK / 2 {
            (b, i)
        } else {
            (b + 1, i - BLOCK / 2)
        };
        self.kept(self.blocks[into].len() - i + 1);
        self.blocks[into].insert(i, k, v);
        self.heads[into] = self.blocks[into].head();
        None
    }

    /// Removes `k`; returns its value. Costs the entries it shifts in its
    /// block, and a merge's entries and the index's when its block and a
    /// neighbour fit in [`MERGE`] entries.
    pub fn remove(&mut self, k: &K) -> Option<V> {
        let (b, Ok(i)) = self.find(k)? else {
            return None;
        };
        self.len -= 1;
        self.kept(self.blocks[b].len() - i);
        let (_, v) = self.blocks[b].remove(i);
        if self.blocks[b].is_empty() {
            self.drop_block(b);
            return Some(v);
        }
        self.heads[b] = self.blocks[b].head();
        // Two neighbours that fit in 7/8 of a block become one.
        let fits = MERGE;
        if b + 1 < self.blocks.len() && self.blocks[b].len() + self.blocks[b + 1].len() <= fits {
            self.merge(b);
        } else if b > 0 && self.blocks[b - 1].len() + self.blocks[b].len() <= fits {
            self.merge(b - 1);
        }
        Some(v)
    }

    /// Block `b + 1` appended to block `b`, and dropped.
    fn merge(&mut self, b: usize) {
        let mut next = std::mem::take(&mut self.blocks[b + 1]);
        self.kept(next.len());
        next.move_from(0, &mut self.blocks[b]);
        self.blocks[b + 1] = next;
        self.drop_block(b + 1);
    }

    /// Empty block `b` out of the map, into the pool.
    fn drop_block(&mut self, b: usize) {
        self.kept(self.blocks.len() - b);
        let mut blk = self.blocks.remove(b);
        self.heads.remove(b);
        blk.clear();
        if self.pool.len() < POOL {
            self.pool.push(blk);
        }
        out.extend(self.map.range((lo, hi)).map(|(k, _)| *k));
        self.kept(out.len());
    }

    /// Applies `changes` — a value to set at a key, or `None` to remove the
    /// key — in order, the last change of a key winning; `changes` is left
    /// empty. `spent` receives each value replaced or removed.
    pub fn apply(&mut self, changes: &mut Vec<(K, Option<V>)>, mut spent: impl FnMut(V)) {
        if changes.is_empty() {
            return;
        }
        let used = changes.len();
        for (k, v) in changes.drain(..) {
            let old = match v {
                Some(v) => self.insert(k, v),
                None => self.remove(&k),
            };
            if let Some(o) = old {
                spent(o);
            }
        }
        trim(changes, used);
    }
}

impl<'a, K: Ord + Copy, V> IntoIterator for &'a SortedMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = btree_slab::generic::map::Iter<'a, K, V, Nodes<K, V>>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

/// Gives back most of `v`'s room when it is four times what was `used` of
/// it: a buffer grown by one large step does not stay that large, and one
/// used about as much each step is left alone.
pub(super) fn trim<T>(v: &mut Vec<T>, used: usize) {
    if v.capacity() > 4 * used + 256 {
        v.shrink_to(2 * used + 64);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    /// One operation on a map of small keys.
    #[derive(Clone, Debug)]
    enum Op {
        Insert(u16, u32),
        Remove(u16),
        Apply(Vec<(u16, Option<u32>)>),
        Rebuild(Vec<u16>),
        Retain(u16),
        Clear,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            8 => (0u16..300, any::<u32>()).prop_map(|(k, v)| Op::Insert(k, v)),
            6 => (0u16..300).prop_map(Op::Remove),
            4 => prop::collection::vec((0u16..300, prop::option::of(any::<u32>())), 0..40)
                .prop_map(Op::Apply),
            1 => prop::collection::btree_set(0u16..300, 0..80)
                .prop_map(|s| Op::Rebuild(s.into_iter().collect())),
            1 => (1u16..7).prop_map(Op::Retain),
            1 => Just(Op::Clear),
        ]
    }

    proptest! {
        /// Any sequence of changes leaves the map as the standard library's
        /// ordered map: its entries, lookups, ranges and the keys between
        /// two bounds, and the values a change replaces or removes.
        #[test]
        fn a_sorted_map_is_the_standard_ordered_map(
            ops in prop::collection::vec(op(), 1..120),
            probes in prop::collection::vec((0u16..320, 0u16..40), 8),
        ) {
            let mut m: SortedMap<u16, u32> = SortedMap::default();
            let mut o: BTreeMap<u16, u32> = BTreeMap::new();
            for op in ops {
                match op {
                    Op::Insert(k, v) => prop_assert_eq!(m.insert(k, v), o.insert(k, v)),
                    Op::Remove(k) => prop_assert_eq!(m.remove(&k), o.remove(&k)),
                    Op::Apply(mut c) => {
                        let mut want = Vec::new();
                        for (k, v) in &c {
                            let old = match v {
                                Some(v) => o.insert(*k, *v),
                                None => o.remove(k),
                            };
                            want.extend(old);
                        }
                        let mut spent = Vec::new();
                        m.apply(&mut c, |v| spent.push(v));
                        prop_assert!(c.is_empty());
                        prop_assert_eq!(spent, want);
                    }
                    Op::Rebuild(keys) => {
                        m.rebuild(keys.iter().map(|k| (*k, u32::from(*k))));
                        o = keys.iter().map(|k| (*k, u32::from(*k))).collect();
                    }
                    Op::Retain(d) => {
                        m.retain(|k, _| k % d == 0);
                        o.retain(|k, _| k % d == 0);
                    }
                    Op::Clear => {
                        m.clear();
                        o.clear();
                    }
                }
                prop_assert_eq!(m.len(), o.len());
                prop_assert!(m.iter().eq(o.iter()));
            }
            let mut between = Vec::new();
            for (lo, span) in probes {
                let hi = lo + span;
                prop_assert_eq!(m.get(&lo), o.get(&lo));
                prop_assert_eq!(m.contains_key(&hi), o.contains_key(&hi));
                prop_assert!(m.range(lo..=hi).eq(o.range(lo..=hi)));
                m.keys_between(Some(lo), Some(hi), &mut between);
                let want: Vec<u16> = if lo < hi {
                    o.range((std::ops::Bound::Excluded(lo), std::ops::Bound::Excluded(hi)))
                        .map(|(k, _)| *k)
                        .collect()
                } else {
                    Vec::new()
                };
                prop_assert_eq!(&between, &want);
                m.keys_between(None, Some(hi), &mut between);
                prop_assert!(between.iter().eq(o.range(..hi).map(|(k, _)| k)));
                m.keys_between(Some(lo), None, &mut between);
                prop_assert!(between.iter().eq(o.range((std::ops::Bound::Excluded(lo), std::ops::Bound::Unbounded)).map(|(k, _)| k)));
            }
        }
    }
}
