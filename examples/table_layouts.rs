//! The experiment behind the design of our table: three ways to store keys and
//! values without `unsafe`. Each has the same buckets of 64 bytes and the same
//! average fill; only the storage differs.
//!
//! cargo run --release --example table_layouts LAYOUT [keys]
//!   boxes  each slot holds a 16-byte pointer to one allocation (key and value)
//!   index  each slot holds a 4-byte index into a list of such pointers
//!   cells  each slot holds a 4-byte place in our own packed storage

#[path = "../src/store.rs"]
#[allow(dead_code)]
mod store;

use std::hash::{BuildHasher, RandomState};
use std::hint::black_box;
use std::time::Instant;

use store::Store;

fn resident_mib() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<f64>()
        .unwrap()
        / 1024.0
}

/// One allocation: key length, key, value.
fn pack(key: &[u8], value: &[u8]) -> Box<[u8]> {
    let mut all = Vec::with_capacity(1 + key.len() + value.len());
    all.push(key.len() as u8);
    all.extend_from_slice(key);
    all.extend_from_slice(value);
    all.into_boxed_slice()
}

fn unpack(all: &[u8]) -> (&[u8], &[u8]) {
    all[1..].split_at(all[0] as usize)
}

/// 3 slots in the first layout, 12 in the others; both fit in 64 bytes.
#[repr(align(64))]
struct Bucket<T, const N: usize> {
    tags: [u8; N],
    slots: [T; N],
    next: u32,
}

trait Layout {
    type Slot: Default;
    fn add(&mut self, key: &[u8], value: &[u8]) -> Self::Slot;
    fn entry<'a>(&'a self, slot: &'a Self::Slot) -> (&'a [u8], &'a [u8]);
    /// Removes an entry; returns the old and new slot of an entry that moved.
    fn remove(&mut self, slot: Self::Slot) -> Option<(Self::Slot, Self::Slot)>;
}

struct Boxes;
impl Layout for Boxes {
    type Slot = Box<[u8]>;
    fn add(&mut self, key: &[u8], value: &[u8]) -> Box<[u8]> {
        pack(key, value)
    }
    fn entry<'a>(&'a self, slot: &'a Box<[u8]>) -> (&'a [u8], &'a [u8]) {
        unpack(slot)
    }
    fn remove(&mut self, _: Box<[u8]>) -> Option<(Box<[u8]>, Box<[u8]>)> {
        None
    }
}

#[derive(Default)]
struct Index {
    groups: Vec<Vec<Box<[u8]>>>,
}
impl Layout for Index {
    type Slot = u32;
    fn add(&mut self, key: &[u8], value: &[u8]) -> u32 {
        if self.groups.last().is_none_or(|g| g.len() == 4096) {
            self.groups.push(Vec::with_capacity(4096));
        }
        self.groups.last_mut().unwrap().push(pack(key, value));
        ((self.groups.len() - 1) * 4096 + self.groups.last().unwrap().len() - 1) as u32
    }
    fn entry<'a>(&'a self, slot: &'a u32) -> (&'a [u8], &'a [u8]) {
        unpack(&self.groups[*slot as usize / 4096][*slot as usize % 4096])
    }
    fn remove(&mut self, slot: u32) -> Option<(u32, u32)> {
        // The list keeps an empty entry; good enough to measure the memory.
        self.groups[slot as usize / 4096][slot as usize % 4096] = Box::default();
        None
    }
}

impl Layout for Store {
    type Slot = u32;
    fn add(&mut self, key: &[u8], value: &[u8]) -> u32 {
        Store::add(self, key, value, None)
    }
    fn entry<'a>(&'a self, slot: &'a u32) -> (&'a [u8], &'a [u8]) {
        Store::entry(self, *slot)
    }
    fn remove(&mut self, slot: u32) -> Option<(u32, u32)> {
        Store::remove(self, slot).map(|from| (from, slot))
    }
}

/// A table of fixed size: enough to compare the storage.
struct Table<L: Layout, const N: usize> {
    layout: L,
    /// First the main buckets, then the overflow buckets.
    buckets: Vec<Bucket<L::Slot, N>>,
    main: usize,
    hasher: RandomState,
}

impl<L: Layout, const N: usize> Table<L, N>
where
    L::Slot: PartialEq,
{
    fn new(layout: L, keys: usize) -> Self {
        assert_eq!(size_of::<Bucket<L::Slot, N>>(), 64);
        // The smallest power of two with at most 3/4 of the slots in use: the
        // size a growing table would have.
        let main = (keys * 4 / 3 / N + 1).next_power_of_two();
        let buckets = (0..main).map(|_| Self::empty()).collect();
        Self {
            layout,
            buckets,
            main,
            hasher: RandomState::new(),
        }
    }

    fn empty() -> Bucket<L::Slot, N> {
        Bucket {
            tags: [0; N],
            slots: std::array::from_fn(|_| L::Slot::default()),
            next: 0,
        }
    }

    fn hash(&self, key: &[u8]) -> (usize, u8) {
        let hash = self.hasher.hash_one(key);
        (hash as usize & (self.main - 1), ((hash >> 56) as u8).max(1))
    }

    /// Goes through a chain until a slot matches. Returns bucket and slot.
    fn find(&self, home: usize, matches: impl Fn(u8, &L::Slot) -> bool) -> Option<(usize, usize)> {
        let mut at = home;
        loop {
            let bucket = &self.buckets[at];
            if let Some(i) = (0..N).find(|&i| matches(bucket.tags[i], &bucket.slots[i])) {
                return Some((at, i));
            }
            if bucket.next == 0 {
                return None;
            }
            at = bucket.next as usize;
        }
    }

    fn find_key(&self, key: &[u8]) -> Option<(usize, usize)> {
        let (home, tag) = self.hash(key);
        self.find(home, |t, slot| t == tag && self.layout.entry(slot).0 == key)
    }

    fn insert(&mut self, key: &[u8], value: &[u8]) {
        let (home, tag) = self.hash(key);
        let slot = self.layout.add(key, value);
        let (at, free) = self.find(home, |t, _| t == 0).unwrap_or_else(|| {
            let new = self.buckets.len();
            self.buckets.push(Self::empty());
            let mut last = home;
            while self.buckets[last].next != 0 {
                last = self.buckets[last].next as usize;
            }
            self.buckets[last].next = new as u32;
            (new, 0)
        });
        self.buckets[at].tags[free] = tag;
        self.buckets[at].slots[free] = slot;
    }

    fn get(&self, key: &[u8]) -> Option<&[u8]> {
        let (at, i) = self.find_key(key)?;
        Some(self.layout.entry(&self.buckets[at].slots[i]).1)
    }

    fn remove(&mut self, key: &[u8]) {
        let (at, i) = self.find_key(key).expect("the key exists");
        self.buckets[at].tags[i] = 0;
        let slot = std::mem::take(&mut self.buckets[at].slots[i]);
        if let Some((from, to)) = self.layout.remove(slot) {
            let (home, _) = self.hash(self.layout.entry(&to).0);
            let moved = self.find(home, |t, slot| t != 0 && *slot == from);
            let (at, i) = moved.expect("the moved entry is in the table");
            self.buckets[at].slots[i] = to;
        }
    }
}

fn measure<L: Layout, const N: usize>(name: &str, layout: L, count: usize)
where
    L::Slot: PartialEq,
{
    let key = |n: usize| format!("memtier-{n}");
    let before = resident_mib();
    let mut table = Table::<L, N>::new(layout, count);
    let start = Instant::now();
    for n in 1..=count {
        table.insert(key(n).as_bytes(), &[b'x'; 64]);
    }
    let insert = start.elapsed();
    let full = resident_mib() - before;

    // Keys in an order that caches cannot guess.
    let order = |n: usize| (n * 7_368_787) % count + 1;
    let start = Instant::now();
    for n in 0..count {
        assert_eq!(
            black_box(table.get(key(order(n)).as_bytes()))
                .unwrap()
                .len(),
            64
        );
    }
    let get = start.elapsed();

    for n in 0..count / 10 * 9 {
        table.remove(key(order(n)).as_bytes());
    }
    let after_delete = resident_mib() - before;
    let ns = |t: std::time::Duration| t.as_nanos() / count as u128;
    println!(
        "{name}: {full:.1} MiB, {:.1} bytes per key | insert {} ns, get {} ns | {after_delete:.1} MiB after deleting 90%",
        full * 1048576.0 / count as f64,
        ns(insert),
        ns(get),
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let layout = args.next().unwrap_or_default();
    let count = args.next().map_or(1_000_000, |n| n.parse().unwrap());
    match &layout[..] {
        "boxes" => measure::<_, 3>("boxes", Boxes, count),
        "index" => measure::<_, 12>("index", Index::default(), count),
        "cells" => measure::<_, 12>("cells", Store::default(), count),
        _ => eprintln!("usage: table_layouts boxes|index|cells [keys]"),
    }
}
