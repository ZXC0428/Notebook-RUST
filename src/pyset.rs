//! Iteration order of a CPython 3.12 `set` of `int`s.
//!
//! The original application picks "the first best" element while iterating a
//! set in two places (blank-page matching and the TOC page offset vote), so
//! ties are decided by CPython's hash-table order. This reproduces that order.

const LINEAR_PROBES: usize = 9;
const PERTURB_SHIFT: u32 = 5;
const MIN_SIZE: usize = 8;

#[derive(Clone, Copy, PartialEq)]
enum Slot { Empty, Dummy, Key(i64) }

#[derive(Clone)]
pub struct PySet { table: Vec<Slot>, fill: usize, used: usize }

/// `hash(int)` for values in the range used here.
fn py_hash(v: i64) -> u64 { (if v == -1 { -2 } else { v }) as u64 }

impl Default for PySet { fn default() -> Self { Self::new() } }

impl PySet {
    pub fn new() -> Self { PySet { table: vec![Slot::Empty; MIN_SIZE], fill: 0, used: 0 } }

    fn mask(&self) -> usize { self.table.len() - 1 }

    /// `set(iterable)` / `set.add` in iteration order.
    pub fn from_iter_values(values: impl IntoIterator<Item = i64>) -> Self {
        let mut set = PySet::new();
        for v in values { set.add(v); }
        set
    }

    pub fn add(&mut self, key: i64) {
        let hash = py_hash(key);
        let mask = self.mask();
        let mut i = (hash as usize) & mask;
        let mut perturb = hash;
        let mut freeslot: Option<usize> = None;
        loop {
            let probes = if i + LINEAR_PROBES <= mask { LINEAR_PROBES } else { 0 };
            for j in i..=i + probes {
                match self.table[j] {
                    Slot::Empty => {
                        if let Some(f) = freeslot { self.table[f] = Slot::Key(key); self.used += 1; return; }
                        self.table[j] = Slot::Key(key);
                        self.fill += 1;
                        self.used += 1;
                        if self.fill * 5 >= mask * 3 { self.resize(if self.used > 50000 { self.used * 2 } else { self.used * 4 }); }
                        return;
                    }
                    Slot::Key(k) if k == key => return,
                    Slot::Dummy => { if freeslot.is_none() { freeslot = Some(j); } }
                    Slot::Key(_) => {}
                }
            }
            perturb >>= PERTURB_SHIFT;
            i = (i.wrapping_mul(5).wrapping_add(1).wrapping_add(perturb as usize)) & mask;
        }
    }

    fn insert_clean(table: &mut [Slot], key: i64) {
        let mask = table.len() - 1;
        let hash = py_hash(key);
        let mut perturb = hash;
        let mut i = (hash as usize) & mask;
        loop {
            if table[i] == Slot::Empty { table[i] = Slot::Key(key); return; }
            if i + LINEAR_PROBES <= mask {
                for j in i + 1..=i + LINEAR_PROBES {
                    if table[j] == Slot::Empty { table[j] = Slot::Key(key); return; }
                }
            }
            perturb >>= PERTURB_SHIFT;
            i = (i.wrapping_mul(5).wrapping_add(1).wrapping_add(perturb as usize)) & mask;
        }
    }

    fn resize(&mut self, minused: usize) {
        let mut size = MIN_SIZE;
        while size <= minused { size <<= 1; }
        let mut table = vec![Slot::Empty; size];
        for slot in &self.table { if let Slot::Key(k) = slot { Self::insert_clean(&mut table, *k); } }
        self.table = table;
        self.fill = self.used;
    }

    /// `set(other_set)`: CPython's `set_merge` into an empty set.
    pub fn copy_of(other: &PySet) -> Self {
        let mut set = PySet::new();
        if other.used == 0 { return set; }
        if (set.fill + other.used) * 5 >= set.mask() * 3 { set.resize((set.used + other.used) * 2); }
        if set.table.len() == other.table.len() && other.fill == other.used {
            set.table = other.table.clone();
        } else {
            for slot in &other.table { if let Slot::Key(k) = slot { Self::insert_clean(&mut set.table, *k); } }
        }
        set.fill = other.used;
        set.used = other.used;
        set
    }

    pub fn contains(&self, key: i64) -> bool { self.table.iter().any(|s| *s == Slot::Key(key)) }

    pub fn discard(&mut self, key: i64) {
        if let Some(slot) = self.table.iter_mut().find(|s| **s == Slot::Key(key)) { *slot = Slot::Dummy; self.used -= 1; }
    }

    /// Elements in CPython iteration order.
    pub fn iter(&self) -> impl Iterator<Item = i64> + '_ {
        self.table.iter().filter_map(|s| if let Slot::Key(k) = s { Some(*k) } else { None })
    }

    pub fn len(&self) -> usize { self.used }
    pub fn is_empty(&self) -> bool { self.used == 0 }
}

/// `set(range(1, total + 1)) - content` as CPython builds it.
pub fn range_minus(total: i64, content: &std::collections::HashSet<i64>) -> PySet {
    let all = PySet::from_iter_values(1..=total);
    if (all.len() >> 2) > content.len() {
        // set_copy_and_difference
        let mut result = PySet::copy_of(&all);
        for p in content { result.discard(*p); }
        return result;
    }
    PySet::from_iter_values(all.iter().filter(|p| !content.contains(p)).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn iteration_order_matches_cpython() {
        // Values checked against CPython 3.12.
        assert_eq!(PySet::from_iter_values([7, 300]).iter().collect::<Vec<_>>(), vec![300, 7]);
        assert_eq!(PySet::from_iter_values([12, 300]).iter().collect::<Vec<_>>(), vec![12, 300]);
        assert_eq!(PySet::from_iter_values([-1, 3, 2]).iter().collect::<Vec<_>>(), vec![2, 3, -1]);
        assert_eq!(PySet::from_iter_values([5, 13, 21, 29, 37, 45]).iter().collect::<Vec<_>>(), vec![37, 5, 13, 45, 21, 29]);
        assert_eq!(PySet::from_iter_values([100, 228, 356, 4, 8, 16, 40, 72, 104]).iter().collect::<Vec<_>>(), vec![356, 4, 100, 228, 8, 40, 72, 104, 16]);
        let blanks = [2, 10, 236, 237, 238, 300, 345, 512, 513];
        let content: std::collections::HashSet<i64> = (1..600).filter(|p| !blanks.contains(p)).collect();
        let diff = range_minus(599, &content);
        assert_eq!(diff.iter().collect::<Vec<_>>(), vec![512, 513, 2, 10, 236, 237, 238, 300, 345]);
        assert_eq!(PySet::copy_of(&diff).iter().collect::<Vec<_>>(), vec![512, 513, 2, 10, 236, 237, 238, 300, 345]);
    }
}
