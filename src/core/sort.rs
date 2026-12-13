//! Stable sorting through one non-generic routine.
//!
//! `slice::sort_by` is generic over the element type and the comparator, so
//! every call site instantiates its own copy of the standard library's sort
//! (driftsort, about 4 KB of WASM each). Core sorts through [`StableSort`]
//! instead: it orders a list of indices with a `&dyn` comparator (a single
//! instance shared by every caller), then applies that permutation in place
//! with swaps. The result is exactly what `slice::sort_by` gives: a stable
//! sort, so elements that compare equal keep their input order.
//!
//! Tests may keep using the standard sorts.

use std::cmp::Ordering;

/// Stable sorts for slices (and `Vec`s through deref) that share one sort
/// implementation; drop-in replacements for `sort` and `sort_by`.
pub trait StableSort<T> {
    /// Stable sort by `cmp`, like `slice::sort_by`.
    fn stable_sort_by(&mut self, cmp: impl Fn(&T, &T) -> Ordering);

    /// Stable sort by `Ord`, like `slice::sort`.
    fn stable_sort(&mut self)
    where
        T: Ord,
    {
        self.stable_sort_by(T::cmp)
    }
}

impl<T> StableSort<T> for [T] {
    fn stable_sort_by(&mut self, cmp: impl Fn(&T, &T) -> Ordering) {
        if self.len() < 2 {
            return;
        }
        let order = {
            let items: &[T] = self;
            sorted_indices(items.len(), &|a, b| cmp(&items[a], &items[b]))
        };
        permute(order, &mut |a, b| self.swap(a, b));
    }
}

/// Indices `0..n` stably sorted by `cmp` on the elements they name.
fn sorted_indices(n: usize, cmp: &dyn Fn(usize, usize) -> Ordering) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    #[allow(clippy::disallowed_methods, reason = "the one shared instance")]
    order.sort_by(|&a, &b| cmp(a, b));
    order
}

/// Rearranges a slice so that position `i` holds the element that was at
/// `order[i]`, by following the permutation's cycles with `swap`.
fn permute(mut order: Vec<usize>, swap: &mut dyn FnMut(usize, usize)) {
    for start in 0..order.len() {
        let mut cur = start;
        loop {
            let next = order[cur];
            order[cur] = cur; // marks `cur` as placed
            if next == start || next == cur {
                break;
            }
            swap(cur, next);
            cur = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random sequence (no `rand` dependency).
    fn lcg(seed: u64, n: usize) -> Vec<u64> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                x >> 33
            })
            .collect()
    }

    #[test]
    fn matches_std_stable_sort() {
        for n in 0..200 {
            for seed in 0..5u64 {
                // Few distinct keys, so stability is exercised; the second
                // field records the input position.
                let v: Vec<(u64, usize)> = lcg(seed * 1000 + n as u64, n)
                    .into_iter()
                    .map(|k| k % 7)
                    .zip(0..)
                    .collect();
                let mut want = v.clone();
                want.sort_by_key(|a| a.0);
                let mut got = v.clone();
                got.stable_sort_by(|a, b| a.0.cmp(&b.0));
                assert_eq!(got, want, "n={n} seed={seed}");

                let mut want = v.clone();
                want.sort_by_key(|a| std::cmp::Reverse(a.0));
                let mut got = v;
                got.stable_sort_by(|a, b| b.0.cmp(&a.0));
                assert_eq!(got, want, "reverse n={n} seed={seed}");
            }
        }
    }

    #[test]
    fn sorts_owned_values_by_ord() {
        let mut got: Vec<String> = ["b", "a", "c", "a"].iter().map(|s| s.to_string()).collect();
        got.stable_sort();
        assert_eq!(got, ["a", "a", "b", "c"]);
    }
}
