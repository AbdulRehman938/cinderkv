//! The hash table that holds all keys and values.
//!
//! **Finding a key.** The hash of a key chooses a *bucket*: 64 bytes, exactly
//! what the CPU loads from memory at once. A bucket has 12 slots. For each it
//! keeps a 1-byte *tag* taken from the hash, and the place of the key and value
//! in `Store`. Comparing tags first means that other keys in the bucket are
//! almost never read. A full bucket links to an extra one: a *chain*.
//!
//! **Growing and shrinking.** Moving a million keys at once would freeze the
//! server. Instead there are two sets of buckets for a while, and every write
//! moves one old bucket to the new set. `next` says how far this got. Each key
//! has exactly one home at any time: its old bucket if that has not been moved
//! yet, otherwise its new bucket. So a lookup never searches twice.
//!
//! **Expired keys.** A search walks through all buckets, a few at a time. The
//! table remembers the earliest expiry time, so it searches only when at least
//! one key may be due.

use std::hash::{BuildHasher, RandomState};

use crate::store::{Place, Store};

/// The table doubles when there are more keys than this per bucket, on average.
/// A bucket has 12 slots. Higher: less memory, but longer chains.
const GROW_ABOVE: usize = 9;
/// The table halves when there are fewer keys than this per bucket. Far below
/// half of `GROW_ABOVE`, so that it never swings between two sizes.
const SHRINK_BELOW: usize = 2;
const _: () = assert!(SHRINK_BELOW * 2 < GROW_ABOVE);

/// Milliseconds between two searches for expired keys. Without this, one key
/// expiring every moment would mean searching all the time.
const SEARCH_PAUSE: u64 = 1000;

const SLOTS: usize = 12;
/// Buckets are allocated in groups of this many, only when first used, and
/// freed group by group. So no step ever handles one huge piece of memory.
const SEGMENT: usize = 256;

#[derive(Clone, Copy)]
#[repr(align(64))]
struct Bucket {
    /// 0 means the slot is free. Used slots always come first.
    tags: [u8; SLOTS],
    places: [Place; SLOTS],
    /// Number of the next bucket in this chain plus 1, or 0 at the end.
    next: u32,
}

const _: () = assert!(size_of::<Bucket>() == 64);

const EMPTY: Bucket = Bucket {
    tags: [0; SLOTS],
    places: [0; SLOTS],
    next: 0,
};

type Segment = Box<[Bucket]>;

fn new_segment() -> Segment {
    vec![EMPTY; SEGMENT].into_boxed_slice()
}

/// A bucket is either one of the main ones, chosen by the hash, or an extra one
/// that continues a chain.
#[derive(Clone, Copy)]
enum At {
    Main(usize),
    Extra(usize),
}

/// One set of buckets.
struct Buckets {
    /// Number of main buckets minus 1. It is a power of two, so `hash & mask`
    /// chooses a bucket.
    mask: usize,
    main: Vec<Option<Segment>>,
    extra: Vec<Segment>,
    /// Extra buckets handed out so far, including those that are free again.
    extra_count: usize,
    /// First free extra bucket plus 1; they are linked through `next`.
    extra_free: u32,
}

impl Buckets {
    fn new(count: usize) -> Self {
        Self {
            mask: count - 1,
            main: (0..count.div_ceil(SEGMENT)).map(|_| None).collect(),
            extra: Vec::new(),
            extra_count: 0,
            extra_free: 0,
        }
    }

    fn count(&self) -> usize {
        self.mask + 1
    }

    fn get(&self, at: At) -> &Bucket {
        match at {
            // A group that was never allocated holds only empty buckets.
            At::Main(n) => self.main[n / SEGMENT]
                .as_ref()
                .map_or(&EMPTY, |s| &s[n % SEGMENT]),
            At::Extra(n) => &self.extra[n / SEGMENT][n % SEGMENT],
        }
    }

    fn get_mut(&mut self, at: At) -> &mut Bucket {
        match at {
            At::Main(n) => &mut self.main[n / SEGMENT].get_or_insert_with(new_segment)[n % SEGMENT],
            At::Extra(n) => &mut self.extra[n / SEGMENT][n % SEGMENT],
        }
    }

    /// The bucket after this one in its chain.
    fn after(&self, at: At) -> Option<At> {
        match self.get(at).next {
            0 => None,
            next => Some(At::Extra(next as usize - 1)),
        }
    }

    /// Searches the chain of a hash for a slot with the right tag that also
    /// passes `is_it`.
    fn find(&self, hash: u64, is_it: impl Fn(Place) -> bool) -> Option<(At, usize)> {
        let tag = tag(hash);
        let mut at = At::Main(hash as usize & self.mask);
        loop {
            let bucket = self.get(at);
            for slot in 0..SLOTS {
                if bucket.tags[slot] == tag && is_it(bucket.places[slot]) {
                    return Some((at, slot));
                }
            }
            at = self.after(at)?;
        }
    }

    /// Adds an entry at the end of the chain of its hash.
    fn push(&mut self, hash: u64, place: Place) {
        let mut at = At::Main(hash as usize & self.mask);
        while let Some(next) = self.after(at) {
            at = next;
        }
        let slot = match self.get(at).tags.iter().position(|&t| t == 0) {
            Some(slot) => slot,
            None => {
                let new = self.take_extra();
                self.get_mut(at).next = new as u32 + 1;
                at = At::Extra(new);
                0
            }
        };
        let bucket = self.get_mut(at);
        bucket.tags[slot] = tag(hash);
        bucket.places[slot] = place;
    }

    fn take_extra(&mut self) -> usize {
        if self.extra_free != 0 {
            let n = self.extra_free as usize - 1;
            let bucket = self.get_mut(At::Extra(n));
            let next = std::mem::replace(bucket, EMPTY).next;
            self.extra_free = next;
            return n;
        }
        if self.extra_count == self.extra.len() * SEGMENT {
            self.extra.push(new_segment());
        }
        self.extra_count += 1;
        self.extra_count - 1
    }

    /// Takes the last entry out of a chain, or `None` if the chain is empty.
    fn pop(&mut self, main: usize) -> Option<(u8, Place)> {
        let mut before = None;
        let mut at = At::Main(main);
        while let Some(next) = self.after(at) {
            before = Some(at);
            at = next;
        }
        let used = self.get(at).tags.iter().take_while(|&&t| t != 0).count();
        let slot = used.checked_sub(1)?;
        let bucket = self.get_mut(at);
        let entry = (std::mem::take(&mut bucket.tags[slot]), bucket.places[slot]);
        // An extra bucket never stays behind empty.
        if let (0, At::Extra(n), Some(before)) = (slot, at, before) {
            self.get_mut(before).next = 0;
            self.get_mut(at).next = self.extra_free;
            self.extra_free = n as u32 + 1;
        }
        Some(entry)
    }

    /// Removes one entry; the last one of its chain fills the hole.
    fn remove(&mut self, hash: u64, at: At, slot: usize) {
        let place = self.get(at).places[slot];
        let main = hash as usize & self.mask;
        let (last_tag, last_place) = self.pop(main).expect("the chain has an entry");
        if last_place != place {
            let bucket = self.get_mut(at);
            bucket.tags[slot] = last_tag;
            bucket.places[slot] = last_place;
        }
    }
}

/// One byte of the hash that does not help to choose the bucket. Never 0.
fn tag(hash: u64) -> u8 {
    ((hash >> 56) as u8).max(1)
}

/// The old buckets while the table changes its size.
struct Moving {
    buckets: Buckets,
    /// Old buckets before this one have been moved.
    next: usize,
}

/// `S` makes the hash. The default is SipHash with a random seed for each
/// table: nobody outside can predict which keys share a bucket, so nobody can
/// slow the server down with keys that all land in the same one.
pub struct Table<S = RandomState> {
    hasher: S,
    store: Store,
    len: usize,
    buckets: Buckets,
    moving: Option<Moving>,
    min_buckets: usize,
    /// Number of keys with an expiry time.
    expiring: usize,
    /// No key expires before this moment. `u64::MAX` if none expires at all.
    soonest: u64,
    /// No new search for expired keys starts before this moment.
    search_after: u64,
    /// The bucket where the running search continues.
    search: Option<usize>,
    /// Memory that is no longer needed, freed little by little by `tidy`.
    garbage: Vec<(Store, Vec<Segment>)>,
}

impl Default for Table {
    fn default() -> Self {
        Self::new(RandomState::new(), SEGMENT)
    }
}

impl<S: BuildHasher> Table<S> {
    /// The table never has fewer than `min_buckets`, a power of two.
    fn new(hasher: S, min_buckets: usize) -> Self {
        Self {
            hasher,
            store: Store::default(),
            len: 0,
            buckets: Buckets::new(min_buckets),
            moving: None,
            min_buckets,
            expiring: 0,
            soonest: u64::MAX,
            search_after: 0,
            search: None,
            garbage: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.find(key).map(|place| self.value(place))
    }

    /// Where a key is stored, until the next change of the table.
    pub(crate) fn find(&self, key: &[u8]) -> Option<Place> {
        let hash = self.hasher.hash_one(key);
        let home = self.home(hash);
        let (at, slot) = home.find(hash, |place| self.store.entry(place).0 == key)?;
        Some(home.get(at).places[slot])
    }

    pub(crate) fn value(&self, place: Place) -> &[u8] {
        self.store.entry(place).1
    }

    /// When a key expires. `None` means never.
    pub(crate) fn expires(&self, place: Place) -> Option<u64> {
        self.store.expires(place)
    }

    /// Number of keys with an expiry time.
    pub fn expiring(&self) -> usize {
        self.expiring
    }

    pub fn contains_key(&self, key: &[u8]) -> bool {
        self.get(key).is_some()
    }

    /// Adds a key that never expires, or replaces its value.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) {
        self.insert_until(key, value, None);
    }

    /// Adds a key, or replaces its value and its expiry time.
    pub fn insert_until(&mut self, key: &[u8], value: &[u8], expires: Option<u64>) {
        if let Some(at) = expires {
            self.expiring += 1;
            self.soonest = self.soonest.min(at);
        }
        self.move_buckets(1);
        let hash = self.hasher.hash_one(key);
        let store = &self.store;
        let found = self
            .home(hash)
            .find(hash, |place| store.entry(place).0 == key);
        let Some((at, slot)) = found else {
            let place = self.store.add(key, value, expires);
            self.home_mut(hash).push(hash, place);
            self.len += 1;
            self.start_resize_if_needed();
            return;
        };

        let old = self.home(hash).get(at).places[slot];
        self.expiring -= usize::from(self.store.expires(old).is_some());
        if !self.store.overwrite(old, key, value, expires) {
            let new = self.store.add(key, value, expires);
            self.home_mut(hash).get_mut(at).places[slot] = new;
            self.free_place(old);
        }
    }

    /// Changes only the expiry time. Does nothing if the key does not exist.
    pub fn set_expires(&mut self, key: &[u8], expires: Option<u64>) {
        let Some(place) = self.find(key) else {
            return;
        };
        if let Some(at) = expires
            && self.store.change_expiry(place, at)
        {
            self.soonest = self.soonest.min(at);
            return;
        }
        let value = self.value(place).to_vec();
        self.insert_until(key, &value, expires);
    }

    /// Returns whether the key existed.
    pub fn remove(&mut self, key: &[u8]) -> bool {
        self.move_buckets(1);
        let hash = self.hasher.hash_one(key);
        let store = &self.store;
        let found = self
            .home(hash)
            .find(hash, |place| store.entry(place).0 == key);
        let Some((at, slot)) = found else {
            return false;
        };
        let place = self.home(hash).get(at).places[slot];
        self.expiring -= usize::from(self.store.expires(place).is_some());
        self.home_mut(hash).remove(hash, at, slot);
        self.free_place(place);
        self.len -= 1;
        self.start_resize_if_needed();
        true
    }

    /// Removes everything at once. The memory is freed later by `tidy`, because
    /// freeing gigabytes would take a while. A resize in progress is dropped.
    pub fn clear(&mut self) {
        let store = std::mem::take(&mut self.store);
        let buckets = std::mem::replace(&mut self.buckets, Buckets::new(self.min_buckets));
        let old = self.moving.take().map(|moving| moving.buckets);
        let segments = [Some(buckets), old]
            .into_iter()
            .flatten()
            .flat_map(|b| b.main.into_iter().flatten().chain(b.extra))
            .collect();
        self.garbage.push((store, segments));
        self.len = 0;
        self.expiring = 0;
        self.soonest = u64::MAX;
        self.search = None;
    }

    /// Does one step of the search for expired keys: looks through one bucket.
    /// `None`: nothing to do now. `Some(None)`: no expired key was found there.
    /// `Some(Some(key))`: remove this key, then continue.
    pub(crate) fn next_expired(&mut self, now: u64) -> Option<Option<Vec<u8>>> {
        // While buckets move, the order of the search would not work.
        if self.moving.is_some() || self.next_search()? > now {
            return None;
        }
        let bucket = self.search.unwrap_or_else(|| {
            // From here on, collect the earliest time again.
            self.soonest = u64::MAX;
            0
        });
        let mut soonest = self.soonest;
        let mut next = Some(At::Main(bucket));
        while let Some(at) = next {
            let bucket_data = self.buckets.get(at);
            for (&tag, &place) in bucket_data.tags.iter().zip(&bucket_data.places) {
                if tag == 0 {
                    break;
                }
                match self.store.expires(place) {
                    Some(at) if at <= now => {
                        self.search = Some(bucket); // look here again
                        return Some(Some(self.store.entry(place).0.to_vec()));
                    }
                    Some(at) => soonest = soonest.min(at),
                    None => {}
                }
            }
            next = self.buckets.after(at);
        }
        self.soonest = soonest;
        self.search = Some(bucket + 1);
        if bucket + 1 == self.buckets.count() {
            self.search = None;
            self.search_after = now + SEARCH_PAUSE;
        }
        Some(None)
    }

    /// When the search for expired keys has something to do. `None`: never, as
    /// things are now.
    pub(crate) fn next_search(&self) -> Option<u64> {
        if self.search.is_some() {
            return Some(0);
        }
        (self.soonest != u64::MAX).then(|| self.soonest.max(self.search_after))
    }

    /// Does a small part of the work that is left: moves up to `effort` old
    /// buckets, and frees a little memory. Returns true if there is more to do.
    pub fn tidy(&mut self, effort: usize) -> bool {
        self.move_buckets(effort);
        for _ in 0..effort.div_ceil(16) {
            if let Some((store, segments)) = self.garbage.last_mut()
                && segments.pop().is_none()
                && !store.free_some()
            {
                self.garbage.pop();
            }
        }
        self.moving.is_some() || !self.garbage.is_empty()
    }

    /// The buckets where a hash belongs right now.
    fn home(&self, hash: u64) -> &Buckets {
        match &self.moving {
            Some(old) if hash as usize & old.buckets.mask >= old.next => &old.buckets,
            _ => &self.buckets,
        }
    }

    fn home_mut(&mut self, hash: u64) -> &mut Buckets {
        match &mut self.moving {
            Some(old) if hash as usize & old.buckets.mask >= old.next => &mut old.buckets,
            _ => &mut self.buckets,
        }
    }

    /// Frees an entry in the store. Another entry may move into its place; then
    /// the slot of that entry must be corrected.
    fn free_place(&mut self, place: Place) {
        if let Some(from) = self.store.remove(place) {
            let hash = self.hasher.hash_one(self.store.entry(place).0);
            let home = self.home_mut(hash);
            let (at, slot) = home
                .find(hash, |p| p == from)
                .expect("every entry has a slot");
            home.get_mut(at).places[slot] = place;
        }
    }

    fn start_resize_if_needed(&mut self) {
        if self.moving.is_some() {
            return;
        }
        let count = self.buckets.count();
        let new_count = if self.len > count * GROW_ABOVE {
            count * 2
        } else if self.len < count * SHRINK_BELOW && count > self.min_buckets {
            // The keys of two buckets come together, one of them perhaps not
            // searched yet. After growing this cannot happen: all new buckets
            // with keys that were not searched come later.
            self.search = self.search.map(|_| 0);
            count / 2
        } else {
            return;
        };
        let buckets = std::mem::replace(&mut self.buckets, Buckets::new(new_count));
        self.moving = Some(Moving { buckets, next: 0 });
    }

    /// Moves up to `count` old buckets to where they belong now.
    fn move_buckets(&mut self, count: usize) {
        for _ in 0..count {
            let Some(moving) = &mut self.moving else {
                return;
            };
            while let Some((_, place)) = moving.buckets.pop(moving.next) {
                let hash = self.hasher.hash_one(self.store.entry(place).0);
                self.buckets.push(hash, place);
            }
            moving.next += 1;
            if moving.next.is_multiple_of(SEGMENT) {
                moving.buckets.main[moving.next / SEGMENT - 1] = None;
            }
            if moving.next == moving.buckets.count() {
                let extra = std::mem::take(&mut moving.buckets.extra);
                if !extra.is_empty() {
                    self.garbage.push((Store::default(), extra));
                }
                self.moving = None;
                // Many keys may have come or gone in the meantime.
                self.start_resize_if_needed();
            }
        }
    }
}

#[cfg(test)]
#[path = "table_tests.rs"]
mod tests;
