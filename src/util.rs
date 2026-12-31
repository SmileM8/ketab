//! Small helpers: a count-limited cache, path/naming helpers and timing.

use std::collections::HashMap;
use std::hash::Hash;

/// Least-recently-used cache limited by item count (cheap and predictable,
/// which is what old machines need).
pub struct Cache<K, V> {
    map: HashMap<K, (V, u64)>,
    tick: u64,
    max_items: usize,
}

impl<K: Eq + Hash + Clone, V> Cache<K, V> {
    pub fn new(max_items: usize) -> Self {
        Self {
            map: HashMap::new(),
            tick: 0,
            max_items: max_items.max(1),
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        let slot = self.map.get_mut(key)?;
        slot.1 = tick;
        Some(&slot.0)
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.tick += 1;
        self.map.insert(key, (value, self.tick));
        self.evict();
    }

    fn evict(&mut self) {
        while self.map.len() > self.max_items {
            // Caches hold only a handful of entries (pages), so a linear scan
            // for the least recently used slot is cheaper than maintaining a
            // second index; it only runs on the insert that overflows.
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.map.remove(&k);
                }
                None => break,
            }
        }
    }
}

/// Extension (lowercase, without the dot) of a path.
pub fn ext_lower(path: &std::path::Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub fn stem(path: &std::path::Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn human_bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.0} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

/// Natural ordering so "page 2" comes before "page 10".
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0, 0);
    while i < ab.len() && j < bb.len() {
        let ca = ab[i];
        let cb = bb[j];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let si = i;
            let sj = j;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na = std::str::from_utf8(&ab[si..i])
                .unwrap_or("0")
                .trim_start_matches('0');
            let nb = std::str::from_utf8(&bb[sj..j])
                .unwrap_or("0")
                .trim_start_matches('0');
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        } else {
            let la = ca.to_ascii_lowercase();
            let lb = cb.to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            i += 1;
            j += 1;
        }
    }
    // Whatever is left decides: the end of a string sorts before more
    // characters. Comparing the *total* lengths here (the old code) made
    // "page02" compare equal to "page2a" while "page2" was smaller than both,
    // which is not a transitive order and can leave `sort_by` inconsistent.
    match (i < ab.len(), j < bb.len()) {
        (false, false) => std::cmp::Ordering::Equal,
        (false, true) => std::cmp::Ordering::Less,
        (true, false) => std::cmp::Ordering::Greater,
        // Unreachable: the loop only stops when at least one side is exhausted.
        (true, true) => ab[i..].cmp(&bb[j..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn cache_evicts_least_recently_used() {
        let mut c: Cache<&str, u32> = Cache::new(2);
        c.insert("a", 1);
        c.insert("b", 2);
        assert_eq!(c.get(&"a"), Some(&1)); // "a" is now newer than "b"
        assert_eq!(c.get(&"missing"), None);
        c.insert("c", 3); // evicts "b"
        assert_eq!(c.get(&"a"), Some(&1));
        assert_eq!(c.get(&"b"), None);
        assert_eq!(c.get(&"c"), Some(&3));
    }

    #[test]
    fn cache_overwrite_refreshes_without_growing() {
        let mut c: Cache<&str, u32> = Cache::new(2);
        c.insert("a", 1);
        c.insert("b", 2);
        c.insert("a", 10); // update, and "a" becomes the newest again
        c.insert("c", 3); // evicts "b", not "a"
        assert_eq!(c.get(&"b"), None);
        assert_eq!(c.get(&"c"), Some(&3));
        assert_eq!(c.get(&"a"), Some(&10));
        // Recency now: "c" was read before "a", so inserting "d" evicts "c".
        c.insert("d", 4);
        assert_eq!(c.get(&"c"), None);
        assert_eq!(c.get(&"a"), Some(&10));
        assert_eq!(c.get(&"d"), Some(&4));
    }

    #[test]
    fn cache_never_exceeds_capacity_even_at_one() {
        let mut c: Cache<u32, u32> = Cache::new(0); // clamped to one item
        for i in 0..10 {
            c.insert(i, i * 2);
            assert_eq!(c.map.len(), 1);
            assert_eq!(c.get(&i), Some(&(i * 2)));
        }
        let mut c: Cache<u32, u32> = Cache::new(3);
        for i in 0..100 {
            c.insert(i, i);
            assert!(c.map.len() <= 3);
        }
        // Only the three newest survive, newest first.
        assert_eq!(c.get(&99), Some(&99));
        assert_eq!(c.get(&98), Some(&98));
        assert_eq!(c.get(&97), Some(&97));
        assert_eq!(c.get(&96), None);
    }

    #[test]
    fn natural_order_handles_numbers_and_case() {
        let mut v = vec![
            "page10", "page2", "Page1", "page02", "page2b", "page2a", "10", "2",
        ];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            vec!["2", "10", "Page1", "page2", "page02", "page2a", "page2b", "page10"]
        );
        assert_eq!(natural_cmp("a", "A"), Ordering::Equal);
        assert_eq!(natural_cmp("img12", "img9"), Ordering::Greater);
        assert_eq!(natural_cmp("img12", "img12"), Ordering::Equal);
        // Leading zeros are the same number, but they must not make a string
        // that continues afterwards compare equal to a shorter one.
        assert_eq!(natural_cmp("page2", "page02"), Ordering::Equal);
        assert_eq!(natural_cmp("page02", "page2a"), Ordering::Less);
        assert_eq!(natural_cmp("page2a", "page02"), Ordering::Greater);
        assert_eq!(natural_cmp("page02", "page2b"), Ordering::Less);
        assert_eq!(natural_cmp("a", "a1"), Ordering::Less);
        assert_eq!(natural_cmp("a1", "a"), Ordering::Greater);
        // Very long digit runs compare numerically without overflowing.
        assert_eq!(
            natural_cmp("x999999999999999999999999", "x1000000000000000000000000"),
            Ordering::Less
        );
        // Sorting with this comparator is consistent: every pair orders the same
        // way regardless of the order in which it is compared (antisymmetry and
        // transitivity checks on a small confusing corpus).
        let corpus = [
            "page2", "page02", "page2a", "page2b", "Page2", "page2A", "page0002", "page2 ",
            "page10", "page2_", "p2", "page",
        ];
        for a in corpus {
            assert_eq!(natural_cmp(a, a), Ordering::Equal);
            for b in corpus {
                assert_eq!(
                    natural_cmp(a, b),
                    natural_cmp(b, a).reverse(),
                    "{a:?} vs {b:?}"
                );
                for c in corpus {
                    use Ordering::*;
                    let (ab, bc, ac) = (natural_cmp(a, b), natural_cmp(b, c), natural_cmp(a, c));
                    if ab == Less && bc == Less {
                        assert_eq!(ac, Less, "{a:?} < {b:?} < {c:?}");
                    }
                    if ab == Equal && bc == Equal {
                        assert_eq!(ac, Equal, "{a:?} == {b:?} == {c:?}");
                    }
                }
            }
        }
        let mut w = v.clone();
        w.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, w);
    }

    #[test]
    fn path_helpers() {
        let p = std::path::Path::new("C:/Books/My Book.PDF");
        assert_eq!(ext_lower(p), "pdf");
        assert_eq!(file_name(p), "My Book.PDF");
        assert_eq!(stem(p), "My Book");
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2 KB");
        assert_eq!(human_bytes(5 << 20), "5.0 MB");
        assert_eq!(human_bytes(3 << 30), "3.0 GB");
    }
}
