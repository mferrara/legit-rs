//! Data generators and the list of variants every equivalence test runs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use legit_hamming::{
    HitList, Isa, Mapped, Memory, MultiIndex, Planned, Planning, Records, Scan, Search, Share, Stop, Strategy, Value,
    Verify, snapshot,
};

/// A seeded generator, SplitMix64, so every failure repeats.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: usize) -> usize {
        ((u128::from(self.next()) * bound as u128) >> 64) as usize
    }

    pub fn value<V: Value>(&mut self) -> V {
        let words: Vec<u64> = (0..V::WORDS).map(|_| self.next()).collect();
        V::from_words(&words)
    }

    /// `value` with exactly `flips` distinct bits flipped.
    pub fn flip<V: Value>(&mut self, value: V, flips: u32) -> V {
        let mut words: Vec<u64> = (0..V::WORDS).map(|word| value.word(word)).collect();
        let mut flipped = 0;
        while flipped < flips.min(V::BITS) {
            let bit = self.below(V::BITS as usize);
            let mask = 1u64 << (bit % 64);
            if words[bit / 64] & mask == value.word(bit / 64) & mask {
                words[bit / 64] ^= mask;
                flipped += 1;
            }
        }
        V::from_words(&words)
    }

    /// `value` with exactly `flips` bits flipped, all in the first 64-bit word.
    pub fn flip_first_word<V: Value>(&mut self, value: V, flips: u32) -> V {
        let mut words: Vec<u64> = (0..V::WORDS).map(|word| value.word(word)).collect();
        let first = self.flip(words[0], flips.min(64));
        words[0] = first;
        V::from_words(&words)
    }
}

pub fn ones<V: Value>() -> V {
    V::from_words(&vec![u64::MAX; V::WORDS])
}

pub fn zero<V: Value>() -> V {
    V::from_words(&vec![0; V::WORDS])
}

/// Values built to break a fast path: random values, exact duplicates, a heavy cluster of near
/// copies around one centre, all-zero and all-one values, values exactly `radius` and `radius + 1`
/// bits from each of the `anchors`, and, at 256 bits, values whose every difference from an anchor
/// is in the first word.
pub fn adversarial<V: Value>(rng: &mut Rng, count: usize, anchors: &[V], radius: u32) -> Vec<V> {
    let centre: V = rng.value();
    let mut values: Vec<V> = Vec::with_capacity(count);
    while values.len() < count {
        let value = match rng.below(12) {
            0 if !values.is_empty() => values[rng.below(values.len())],
            1 | 2 => {
                let flips = rng.below(4) as u32;
                rng.flip(centre, flips)
            }
            3 => zero(),
            4 => ones(),
            5 | 6 => {
                let anchor = anchors[rng.below(anchors.len())];
                let flips = radius + rng.below(2) as u32;
                rng.flip(anchor, flips)
            }
            7 => {
                let anchor = anchors[rng.below(anchors.len())];
                let flips = radius.saturating_sub(1) + rng.below(3) as u32;
                rng.flip_first_word(anchor, flips)
            }
            8 => anchors[rng.below(anchors.len())],
            _ => rng.value(),
        };
        values.push(value);
    }
    values
}

/// Queries for the same data: the anchors, the cluster's neighbourhood, zero, all ones, and
/// random values.
pub fn queries<V: Value>(rng: &mut Rng, values: &[V], anchors: &[V]) -> Vec<V> {
    let mut queries: Vec<V> = anchors.to_vec();
    queries.push(zero());
    queries.push(ones());
    for _ in 0..6 {
        queries.push(values[rng.below(values.len())]);
        queries.push(rng.value());
    }
    queries
}

/// Records with rising, gapped ids.
pub fn with_ids<V: Value>(rng: &mut Rng, values: &[V]) -> Records<V> {
    let mut id = rng.below(1000) as u64;
    let mut records = Records::with_ids();
    for &value in values {
        records.push(id, value).expect("ids rise");
        id += 1 + rng.below(5) as u64;
    }
    records
}

/// A directory under the system's temporary directory that's removed when dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "legit-hamming-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Map the snapshot in `dir`, as [`Mapped::open`] does.
pub fn map<V: Value>(dir: &Path, verify: Verify) -> legit_hamming::Result<Mapped<V>> {
    // SAFETY: a test owns the snapshot it maps: it wrote it in a temporary directory of its own,
    // and no process truncates or writes its files until the map is dropped...
    unsafe { Mapped::open(dir, verify) }
}

/// Map the snapshot in `dir` on the path `isa`, as [`Mapped::open_with_isa`] does.
pub fn map_with_isa<V: Value>(dir: &Path, verify: Verify, isa: Isa) -> legit_hamming::Result<Mapped<V>> {
    // SAFETY: as in `map`, the test owns the files, and nothing changes them while mapped...
    unsafe { Mapped::open_with_isa(dir, verify, isa) }
}

/// Every variant over `records`, on every path this CPU has, keeping the snapshot directory of the
/// mapped ones alive with them.
pub fn variants<V: Value>(records: &Arc<Records<V>>) -> (Vec<Box<dyn Search<V>>>, TempDir) {
    let mut variants: Vec<Box<dyn Search<V>>> = Vec::new();
    for isa in Isa::available() {
        variants.push(Box::new(Scan::with_isa(Arc::clone(records), isa).expect("available")));
    }
    let chunk_counts: &[u32] = if V::BITS == 64 { &[4, 8, 16] } else { &[16, 32] };
    for &chunks in chunk_counts {
        variants.push(Box::new(
            MultiIndex::new(Arc::clone(records), chunks, 2).expect("valid chunk count"),
        ));
    }
    for planned in planned_variants(records) {
        variants.push(Box::new(planned));
    }
    let dir = TempDir::new();
    snapshot::write(&dir.0, records, records.len() / 3 + 1).expect("snapshot written");
    for isa in Isa::available() {
        variants.push(Box::new(
            map_with_isa::<V>(&dir.0, Verify::Full, isa).expect("snapshot maps"),
        ));
    }
    if records.len() > 10 {
        // A set that plans nothing over one that does: the planned set plans inside `collect`...
        let base = Planned::new(Arc::clone(records), usize::MAX, 1);
        variants.push(Box::new(Unplanned(base)));
    }
    (variants, dir)
}

/// [`Planned`] every way it runs: choosing on each path this CPU has, forced to scan and to
/// probe, and with no tables.
pub fn planned_variants<V: Value>(records: &Arc<Records<V>>) -> Vec<Planned<V>> {
    let mut variants = Vec::new();
    for isa in Isa::available() {
        let planned = Planned::new(Arc::clone(records), usize::MAX, 2);
        variants.push(planned.with_isa(isa).expect("available"));
    }
    let tables = Planned::new(Arc::clone(records), usize::MAX, 1);
    for strategy in [Strategy::Scan, Strategy::MultiIndex] {
        variants.push(tables.clone().force(Some(strategy)).expect("has tables"));
    }
    variants.push(Planned::new(Arc::clone(records), 0, 1));
    variants
}

/// A variant that records the most hits any one list held when a share's `collect` returned, to
/// check that a bounded search never holds its whole match list.
#[derive(Debug)]
pub struct Watched<S> {
    pub inner: S,
    pub peak: AtomicUsize,
}

impl<S> Watched<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            peak: AtomicUsize::new(0),
        }
    }

    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }
}

impl<V: Value, S: Search<V>> Search<V> for Watched<S> {
    fn variant(&self) -> String {
        self.inner.variant()
    }

    fn len(&self) -> usize {
        self.inner.len()
    }

    fn has_ids(&self) -> bool {
        self.inner.has_ids()
    }

    fn id(&self, position: usize) -> Option<u64> {
        self.inner.id(position)
    }

    fn value(&self, position: usize) -> V {
        self.inner.value(position)
    }

    fn memory(&self) -> Memory {
        self.inner.memory()
    }

    fn plan(&self, queries: &[V], radius: u32, threads: usize, stop: &Stop) -> Planning {
        self.inner.plan(queries, radius, threads, stop)
    }

    fn collect(&self, queries: &[V], radius: u32, share: Share, stop: &Stop, out: &mut [HitList<'_>]) -> bool {
        let stopped = self.inner.collect(queries, radius, share, stop, out);
        let held = out.iter().map(|list| list.hits.len()).max().unwrap_or(0);
        self.peak.fetch_max(held, Ordering::Relaxed);
        stopped
    }
}

/// A variant that passes its lists on to the set it wraps without plans, as a set built over
/// another might: a planned set then plans each query itself, inside `collect`.
#[derive(Debug)]
pub struct Unplanned<S>(pub S);

impl<V: Value, S: Search<V>> Search<V> for Unplanned<S> {
    fn variant(&self) -> String {
        format!("unplanned {}", self.0.variant())
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn has_ids(&self) -> bool {
        self.0.has_ids()
    }

    fn id(&self, position: usize) -> Option<u64> {
        self.0.id(position)
    }

    fn value(&self, position: usize) -> V {
        self.0.value(position)
    }

    fn memory(&self) -> Memory {
        self.0.memory()
    }

    fn collect(&self, queries: &[V], radius: u32, share: Share, stop: &Stop, out: &mut [HitList<'_>]) -> bool {
        self.0.collect(queries, radius, share, stop, out)
    }
}
