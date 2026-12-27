//! Tests of the table. They compare it with Rust's own HashMap, which is not
//! used anywhere in the server.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::*;

impl<S: BuildHasher> Table<S> {
    /// Checks everything that must always be true inside the table.
    fn check(&self) {
        let (mut entries, mut expiring) = (0, 0);
        let old = self.moving.as_ref().map(|m| (&m.buckets, m.next));
        for (buckets, first) in [Some((&self.buckets, 0)), old].into_iter().flatten() {
            let mut extra_used = 0;
            for main in 0..buckets.count() {
                let mut at = At::Main(main);
                loop {
                    let bucket = buckets.get(at);
                    let used = bucket.tags.iter().take_while(|&&t| t != 0).count();
                    assert!(
                        bucket.tags[used..].iter().all(|&t| t == 0),
                        "hole in a bucket"
                    );
                    for slot in 0..used {
                        let place = bucket.places[slot];
                        if let Some(at) = self.store.expires(place) {
                            expiring += 1;
                            assert!(self.search.is_some() || self.soonest <= at, "forgotten");
                        }
                        let hash = self.hasher.hash_one(self.store.entry(place).0);
                        assert_eq!(tag(hash), bucket.tags[slot], "wrong tag");
                        assert_eq!(hash as usize & buckets.mask, main, "wrong bucket");
                        assert!(
                            std::ptr::eq(self.home(hash), buckets),
                            "wrong set of buckets"
                        );
                    }
                    assert!(
                        used == 0 || main >= first,
                        "bucket was moved but is not empty"
                    );
                    entries += used;
                    let Some(next) = buckets.after(at) else { break };
                    assert_eq!(
                        used, SLOTS,
                        "chain continues after a bucket with free slots"
                    );
                    assert_ne!(buckets.get(next).tags[0], 0, "empty extra bucket");
                    extra_used += 1;
                    at = next;
                }
            }
            let mut extra_free = 0;
            let mut free = buckets.extra_free;
            while free != 0 {
                extra_free += 1;
                free = buckets.get(At::Extra(free as usize - 1)).next;
            }
            assert_eq!(
                extra_used + extra_free,
                buckets.extra_count,
                "lost an extra bucket"
            );
        }
        assert_eq!((entries, expiring), (self.len, self.expiring));
        assert_eq!(self.store.count(), self.len, "store and table disagree");
    }

    fn finish(&mut self) {
        while self.tidy(100) {}
    }
}

/// Small random numbers that can be repeated: the same seed gives the same
/// numbers (the SplitMix64 method).
struct Random(u64);

impl Random {
    /// A number from 0 up to, but not including, `below`.
    fn below(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut n = self.0;
        n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((n ^ (n >> 31)) % below as u64) as usize
    }
}

/// Gives every key one of only three hashes.
#[derive(Default)]
struct BadHasher(u64);

impl Hasher for BadHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 + u64::from(byte)) % 3;
        }
    }
    fn finish(&self) -> u64 {
        self.0 << 56 | 5
    }
}

type BadTable = Table<BuildHasherDefault<BadHasher>>;

fn value_of(random: &mut Random) -> Vec<u8> {
    let len = match random.below(100) {
        0 => 513 + random.below(3000), // an allocation of its own
        1..10 => 0,
        10..40 => random.below(600),
        _ => random.below(40),
    };
    vec![random.below(256) as u8; len]
}

/// Runs random operations on our table and on HashMap, and compares every
/// answer. Returns how many operations ran while the table was growing, and
/// while it was shrinking.
fn compare_with_hash_map<S: BuildHasher>(
    mut table: Table<S>,
    seed: u64,
    operations: usize,
    different_keys: usize,
) -> (usize, usize) {
    let mut random = Random(seed);
    let mut model: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    let (mut growing, mut shrinking) = (0, 0);
    let mut inserts = 80; // percent; changes from time to time
    for n in 0..operations {
        if n % (operations / 10) == 0 {
            // Mostly adding, then mostly removing, so the table grows and
            // shrinks several times.
            inserts = if inserts > 50 { 5 } else { 80 };
            table.check();
        }
        if let Some(moving) = &table.moving {
            if moving.buckets.mask < table.buckets.mask {
                growing += 1
            } else {
                shrinking += 1
            }
        }
        let number = random.below(different_keys);
        let mut key = format!("key-{number}").into_bytes();
        if number.is_multiple_of(50) {
            key.resize(100 + number % 200, b'k');
        }
        match random.below(100) {
            r if r < inserts => {
                let value = value_of(&mut random);
                table.insert(&key, &value);
                model.insert(key, value);
            }
            r if r < 95 => assert_eq!(table.remove(&key), model.remove(&key).is_some()),
            99 => {
                table.tidy(random.below(20));
            }
            _ => assert_eq!(table.get(&key), model.get(&key).map(Vec::as_slice)),
        }
        // Rarely, and only while a resize is going on.
        if table.moving.is_some() && random.below(operations / 3) == 0 {
            table.clear();
            model.clear();
        }
        assert_eq!(table.len(), model.len());
    }
    table.check();
    for (key, value) in &model {
        assert_eq!(table.get(key), Some(&value[..]));
    }
    (growing, shrinking)
}

/// Runs a test with several random seeds. A failure prints the seed; put it in
/// KV_TEST_SEED to repeat exactly that run.
fn with_seeds(count: usize, test: impl Fn(u64) + std::panic::RefUnwindSafe) {
    let given = std::env::var("KV_TEST_SEED")
        .ok()
        .map(|s| s.parse().expect("a number"));
    for n in 0..count {
        let seed = given.unwrap_or_else(|| RandomState::new().hash_one(n));
        if let Err(error) = std::panic::catch_unwind(|| test(seed)) {
            eprintln!("failed with KV_TEST_SEED={seed}");
            std::panic::resume_unwind(error);
        }
    }
}

#[test]
fn random_operations_match_hash_map() {
    // 4 x 300,000 operations.
    with_seeds(4, |seed| {
        let table = Table::new(RandomState::new(), 1);
        let (growing, shrinking) = compare_with_hash_map(table, seed, 300_000, 6_000);
        println!("seed {seed}: {growing} operations while growing, {shrinking} while shrinking");
        assert!(growing > 1000 && shrinking > 1000);
    });
}

#[test]
fn random_operations_with_few_keys_match_hash_map() {
    with_seeds(20, |seed| {
        compare_with_hash_map(Table::new(RandomState::new(), 1), seed, 10_000, 60);
    });
}

#[test]
fn random_operations_match_hash_map_when_hashes_collide() {
    with_seeds(4, |seed| {
        compare_with_hash_map(
            BadTable::new(BuildHasherDefault::default(), 1),
            seed,
            20_000,
            400,
        );
    });
}

#[test]
fn colliding_keys_are_all_kept() {
    let mut table = BadTable::new(BuildHasherDefault::default(), 1);
    let key = |n: usize| format!("{n}").into_bytes();
    for n in 0..500 {
        table.insert(&key(n), &key(n + 1));
    }
    table.check();
    for n in 0..500 {
        assert_eq!(table.get(&key(n)), Some(&key(n + 1)[..]));
    }
    assert_eq!(table.get(b"500"), None);
    for n in (0..500).step_by(2) {
        assert!(table.remove(&key(n)));
    }
    table.check();
    for n in 0..500 {
        assert_eq!(table.contains_key(&key(n)), n % 2 == 1);
    }
}

#[test]
fn a_real_table_spreads_keys_evenly() {
    let mut table = Table::default();
    for n in 0..100_000 {
        table.insert(format!("user:{n}").as_bytes(), b"");
    }
    table.finish();
    let extra = table.buckets.extra_count;
    assert!(extra < table.buckets.count() / 4, "{extra} extra buckets");
}

#[test]
fn two_tables_use_different_seeds() {
    let (a, b) = (Table::default(), Table::default());
    let same = (0..100u8).filter(|n| a.hasher.hash_one([*n]) == b.hasher.hash_one([*n]));
    assert_eq!(same.count(), 0);
}

#[test]
fn empty_and_large_keys_and_values() {
    let mut table = Table::new(RandomState::new(), 1);
    let sizes = [0, 1, 126, 127, 128, 500, 511, 512, 513, 5_000, 1_000_000];
    for key_len in sizes {
        for value_len in sizes {
            let (key, value) = (vec![b'k'; key_len], vec![b'v'; value_len]);
            table.insert(&key, &value);
            assert!(table.get(&key) == Some(&value), "{key_len} {value_len}");
        }
    }
    table.check();
    assert_eq!(table.len(), sizes.len());
}

#[test]
fn overwriting_with_larger_and_smaller_values() {
    let mut table = Table::new(RandomState::new(), 1);
    // Neighbours in every cell size, which must not be disturbed.
    for n in 0..2000usize {
        table.insert(&n.to_le_bytes(), &vec![n as u8; n % 700]);
    }
    let sizes = [
        0, 1, 7, 8, 100, 101, 500, 600, 601, 100_000, 600, 500, 100, 8, 0,
    ];
    for size in sizes {
        table.insert(b"key", &vec![size as u8; size]);
        assert!(table.get(b"key") == Some(&vec![size as u8; size]));
        assert_eq!(table.len(), 2001);
    }
    table.check();
    for n in 0..2000usize {
        assert!(table.get(&n.to_le_bytes()) == Some(&vec![n as u8; n % 700]));
    }
}

#[test]
fn growing_and_shrinking_end_by_themselves() {
    let mut table = Table::new(RandomState::new(), 1);
    for n in 0..50_000u32 {
        table.insert(&n.to_le_bytes(), b"value");
    }
    table.finish();
    assert!(table.len() <= table.buckets.count() * GROW_ABOVE);
    for n in 0..50_000u32 {
        assert!(table.remove(&n.to_le_bytes()));
    }
    table.finish();
    table.check();
    assert_eq!((table.len(), table.buckets.count()), (0, 1));
    assert_eq!(table.store.allocated(), 0);
}

#[test]
fn clear_during_a_resize_leaves_nothing_behind() {
    for growing in [true, false] {
        let mut table = Table::new(RandomState::new(), 1);
        let mut n = 0u32;
        while !(table.len() > 10_000 && table.moving.is_some()) {
            table.insert(&n.to_le_bytes(), &[1; 600]);
            table.insert(&(n + 1).to_le_bytes(), b"small");
            n += 2;
        }
        if !growing {
            table.finish();
            while table.moving.is_none() {
                n -= 1;
                table.remove(&n.to_le_bytes());
            }
        }
        table.clear();
        assert!(table.moving.is_none());
        assert_eq!((table.len(), table.buckets.count()), (0, 1));
        assert_eq!(table.get(&0u32.to_le_bytes()), None);
        // It can be used at once, while the old memory is still being freed.
        table.insert(b"new", b"value");
        let mut steps = 0;
        while table.tidy(1) {
            steps += 1;
        }
        assert!(steps > 10, "freed in {steps} steps");
        table.check();
        assert_eq!(table.get(b"new"), Some(&b"value"[..]));
        assert_eq!(table.len(), 1);
    }
}

/// Every write moves at most one bucket, and a resize is finished long before
/// the next one would be due.
#[test]
fn each_write_does_little_resize_work() {
    let mut table = Table::new(RandomState::new(), 1);
    let mut resizes = 0;
    for n in 0..200_000u32 {
        let before = table.moving.as_ref().map(|m| m.next);
        table.insert(&n.to_le_bytes(), b"");
        match (before, table.moving.as_ref().map(|m| m.next)) {
            (Some(before), Some(after)) => assert_eq!(after, before + 1),
            (None, Some(after)) => {
                assert_eq!(after, 0);
                resizes += 1;
            }
            _ => {}
        }
        assert!(table.len() <= table.buckets.count() * GROW_ABOVE + 1);
    }
    assert!(resizes > 10);
}

/// Random expiry times on a random table, compared with HashMap: no key may
/// disappear early, and none may be forgotten, also while the table resizes.
#[test]
fn searching_finds_every_expired_key_and_no_other() {
    with_seeds(8, |seed| {
        let mut random = Random(seed);
        let mut table = Table::new(RandomState::new(), 1);
        let mut model: HashMap<Vec<u8>, (Vec<u8>, Option<u64>)> = HashMap::new();
        for now in 1..20_000 {
            // Many new keys in one half of the time, few in the other.
            for _ in 0..if now / 5000 % 2 == 0 { 3 } else { 1 } {
                let mut key = random.below(8_000).to_string().into_bytes();
                if key.len() == 1 {
                    key.resize(150, b'k');
                }
                let expires = (random.below(4) > 0).then(|| now + 1 + random.below(3000) as u64);
                match random.below(4) {
                    0 => {
                        table.set_expires(&key, expires);
                        if let Some(entry) = model.get_mut(&key) {
                            entry.1 = expires;
                        }
                    }
                    1 => assert_eq!(table.remove(&key), model.remove(&key).is_some()),
                    _ => {
                        let value = value_of(&mut random);
                        table.insert_until(&key, &value, expires);
                        model.insert(key, (value, expires));
                    }
                }
            }
            table.tidy(1);
            for _ in 0..8 {
                if let Some(Some(key)) = table.next_expired(now) {
                    let (_, expires) = model.remove(&key).expect("the key exists");
                    assert!(expires.unwrap() <= now, "removed too early");
                    assert!(table.remove(&key));
                }
            }
            if now % 1000 == 0 {
                table.check();
            }
        }
        table.finish();
        while table.next_expired(100_000).is_some_and(|key| {
            key.is_none_or(|key| table.remove(&key) && model.remove(&key).is_some())
        }) {
            table.finish();
        }
        table.check();
        model.retain(|_, (_, expires)| expires.is_none());
        assert_eq!((table.len(), table.expiring()), (model.len(), 0));
        for (key, (value, _)) in &model {
            assert_eq!(table.get(key), Some(&value[..]));
        }
    });
}
