//! Keeps the bytes of keys and values, tightly packed.
//!
//! Asking the allocator for every key and every value costs 16 to 18 extra
//! bytes each, plus 24 bytes in the table to remember where it is. Here, a key
//! and its value share one *cell*. Cells of the same size lie next to each
//! other in large chunks, and a 4-byte number says where a cell is.
//!
//! There are never holes: when a cell is removed, the last cell of the same
//! size moves into its place. So memory really shrinks when keys are deleted.
//! Entries above `MAX_CELL` bytes get an allocation of their own.
//!
//! What a cell holds:
//!
//! ```text
//! [key length] [unused bytes at the end] [long key length: 4 bytes, if needed]
//! [expiry time: 8 bytes, if any] key value
//! ```
//!
//! The highest bit of the first byte says whether there is an expiry time. So
//! keys without one pay nothing for it.

use memmap2::MmapMut;

/// Bytes per chunk. Chunks come directly from the system. The usual allocator
/// would keep much of the memory after chunks are freed, because it puts them
/// between other things in its own heap.
const CHUNK: usize = 256 * 1024;
/// Every cell starts at a multiple of this.
const UNIT: usize = 8;
const UNITS_PER_CHUNK: usize = CHUNK / UNIT;
/// A place is 31 bits: chunk number and unit within the chunk. That is enough
/// for 16 GiB of small entries. Beyond that they are stored like large ones.
const MAX_CHUNKS: usize = (1 << 31) / UNITS_PER_CHUNK;
/// Marks the place of a large entry. The other bits are its index.
const LARGE: u32 = 1 << 31;
/// Large entries are listed in groups, so that the list never has to be copied.
const GROUP: usize = 4096;

/// Cell sizes: steps of 8 bytes at first, then steps of about 1/8, so little
/// is wasted at any size.
#[rustfmt::skip]
const CELL_SIZES: [usize; 32] = [
    8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 88, 96, 104, 112, 120, 128,
    144, 160, 176, 192, 208, 224, 240, 256,
    288, 320, 352, 384, 416, 448, 480, 512,
];
const MAX_CELL: usize = CELL_SIZES[CELL_SIZES.len() - 1];

/// This key length means: the real length follows in 4 bytes.
const LONG_KEY: usize = 127;
/// Set in the first byte of a cell that holds an expiry time.
const EXPIRES: u8 = 1 << 7;

/// Where an entry is stored. It changes when the entry moves.
pub(crate) type Place = u32;

struct Chunk {
    /// Index into `CELL_SIZES` of all cells in this chunk.
    class: u8,
    bytes: MmapMut,
}

/// All cells of one size. They fill the chunks in order, without holes.
#[derive(Clone, Default)]
struct Class {
    chunks: Vec<u32>,
    cells: usize,
}

pub(crate) struct Store {
    chunks: Vec<Option<Chunk>>,
    free_chunks: Vec<u32>,
    classes: Vec<Class>,
    large: Vec<Vec<Box<[u8]>>>,
    max_chunks: usize,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            free_chunks: Vec::new(),
            classes: vec![Class::default(); CELL_SIZES.len()],
            large: Vec::new(),
            max_chunks: MAX_CHUNKS,
        }
    }
}

fn entry_size(key: &[u8], value: &[u8], expires: Option<u64>) -> usize {
    let header = if key.len() < LONG_KEY { 2 } else { 6 };
    header + expires.map_or(0, |_| 8) + key.len() + value.len()
}

/// The smallest cell size that fits, or `None` for large entries.
fn class_for(size: usize) -> Option<usize> {
    let class = CELL_SIZES.partition_point(|&cell| cell < size);
    (class < CELL_SIZES.len()).then_some(class)
}

/// Writes an entry into a cell that is large enough.
fn encode(cell: &mut [u8], key: &[u8], value: &[u8], expires: Option<u64>) {
    let size = entry_size(key, value, expires);
    cell[1] = (cell.len() - size) as u8; // at most one step of CELL_SIZES
    if key.len() < LONG_KEY {
        cell[0] = key.len() as u8;
    } else {
        cell[0] = LONG_KEY as u8;
        cell[2..6].copy_from_slice(&(key.len() as u32).to_le_bytes());
    }
    if let Some(at) = expires {
        cell[0] |= EXPIRES;
        let start = expiry_start(cell);
        cell[start..start + 8].copy_from_slice(&at.to_le_bytes());
    }
    let value_start = size - value.len();
    cell[value_start - key.len()..value_start].copy_from_slice(key);
    cell[value_start..size].copy_from_slice(value);
}

/// Where the expiry time is, or would be.
fn expiry_start(cell: &[u8]) -> usize {
    if cell[0] & !EXPIRES == LONG_KEY as u8 {
        6
    } else {
        2
    }
}

/// Splits a cell into its key and its value.
fn decode(cell: &[u8]) -> (&[u8], &[u8]) {
    let end = cell.len() - cell[1] as usize;
    let mut start = expiry_start(cell);
    let key_len = if start == 6 {
        u32::from_le_bytes([cell[2], cell[3], cell[4], cell[5]]) as usize
    } else {
        (cell[0] & !EXPIRES) as usize
    };
    if cell[0] & EXPIRES != 0 {
        start += 8;
    }
    cell[start..end].split_at(key_len)
}

impl Store {
    pub fn entry(&self, place: Place) -> (&[u8], &[u8]) {
        decode(self.cell(place))
    }

    /// When the entry expires. `None` means never.
    pub fn expires(&self, place: Place) -> Option<u64> {
        let cell = self.cell(place);
        if cell[0] & EXPIRES == 0 {
            return None;
        }
        cell[expiry_start(cell)..]
            .first_chunk()
            .map(|&at| u64::from_le_bytes(at))
    }

    /// Changes the expiry time if the entry already has one. Otherwise there is
    /// no room for it: changes nothing and returns false.
    pub fn change_expiry(&mut self, place: Place, at: u64) -> bool {
        let cell = self.cell_mut(place);
        if cell[0] & EXPIRES == 0 {
            return false;
        }
        let start = expiry_start(cell);
        cell[start..start + 8].copy_from_slice(&at.to_le_bytes());
        true
    }

    fn cell(&self, place: Place) -> &[u8] {
        if place & LARGE != 0 {
            let index = (place & !LARGE) as usize;
            return &self.large[index / GROUP][index % GROUP];
        }
        let chunk = self.chunks[place as usize / UNITS_PER_CHUNK].as_ref();
        let chunk = chunk.expect("a place belongs to a chunk in use");
        let start = place as usize % UNITS_PER_CHUNK * UNIT;
        &chunk.bytes[start..start + CELL_SIZES[chunk.class as usize]]
    }

    fn cell_mut(&mut self, place: Place) -> &mut [u8] {
        if place & LARGE != 0 {
            let index = (place & !LARGE) as usize;
            return &mut self.large[index / GROUP][index % GROUP];
        }
        let chunk = self.chunks[place as usize / UNITS_PER_CHUNK].as_mut();
        let chunk = chunk.expect("a place belongs to a chunk in use");
        let start = place as usize % UNITS_PER_CHUNK * UNIT;
        &mut chunk.bytes[start..start + CELL_SIZES[chunk.class as usize]]
    }

    pub fn add(&mut self, key: &[u8], value: &[u8], expires: Option<u64>) -> Place {
        let size = entry_size(key, value, expires);
        if let Some(place) = class_for(size).and_then(|class| self.add_cell(class)) {
            encode(self.cell_mut(place), key, value, expires);
            return place;
        }

        let mut cell = vec![0; size].into_boxed_slice();
        encode(&mut cell, key, value, expires);
        if self.large.last().is_none_or(|group| group.len() == GROUP) {
            self.large.push(Vec::with_capacity(GROUP));
        }
        self.large.last_mut().expect("just added").push(cell);
        LARGE | (self.large_count() - 1) as u32
    }

    fn large_count(&self) -> usize {
        self.large
            .last()
            .map_or(0, |last| (self.large.len() - 1) * GROUP + last.len())
    }

    /// Takes the next free cell of a class, or `None` if all chunk numbers are
    /// in use or the system gives no more chunks.
    fn add_cell(&mut self, class: usize) -> Option<Place> {
        let per_chunk = CHUNK / CELL_SIZES[class];
        if self.classes[class].cells == self.classes[class].chunks.len() * per_chunk {
            let id = self.add_chunk(class)?;
            self.classes[class].chunks.push(id);
        }
        self.classes[class].cells += 1;
        Some(self.place_of(class, self.classes[class].cells - 1))
    }

    fn add_chunk(&mut self, class: usize) -> Option<u32> {
        let bytes = MmapMut::map_anon(CHUNK).ok()?; // filled with zeros
        let id = match self.free_chunks.pop() {
            Some(id) => id,
            None if self.chunks.len() < self.max_chunks => {
                self.chunks.push(None);
                self.chunks.len() as u32 - 1
            }
            None => return None,
        };
        self.chunks[id as usize] = Some(Chunk {
            class: class as u8,
            bytes,
        });
        Some(id)
    }

    /// The place of the cell with this number within its class.
    fn place_of(&self, class: usize, number: usize) -> Place {
        let per_chunk = CHUNK / CELL_SIZES[class];
        let chunk = self.classes[class].chunks[number / per_chunk] as usize;
        let unit = number % per_chunk * CELL_SIZES[class] / UNIT;
        (chunk * UNITS_PER_CHUNK + unit) as Place
    }

    /// Replaces the value and the expiry time if the entry can stay where it is. Otherwise changes
    /// nothing and returns false.
    pub fn overwrite(
        &mut self,
        place: Place,
        key: &[u8],
        value: &[u8],
        expires: Option<u64>,
    ) -> bool {
        let size = entry_size(key, value, expires);
        let class = class_for(size);
        if place & LARGE == 0 {
            let chunk = self.chunks[place as usize / UNITS_PER_CHUNK].as_ref();
            if chunk.map(|c| c.class as usize) != class {
                return false;
            }
        } else if class.is_some() {
            return false;
        } else if self.cell(place).len() != size {
            *self.large_mut(place) = vec![0; size].into_boxed_slice();
        }
        encode(self.cell_mut(place), key, value, expires);
        true
    }

    fn large_mut(&mut self, place: Place) -> &mut Box<[u8]> {
        let index = (place & !LARGE) as usize;
        &mut self.large[index / GROUP][index % GROUP]
    }

    /// Removes an entry. The last entry of the same kind takes its place. If
    /// that is a different entry, returns where it came from: whoever remembers
    /// that place must now use `place` instead.
    #[must_use]
    pub fn remove(&mut self, place: Place) -> Option<Place> {
        if place & LARGE != 0 {
            let last = LARGE | (self.large_count() - 1) as u32;
            let group = self.large.last_mut().expect("there is a large entry");
            let cell = group.pop().expect("groups are never empty");
            if group.is_empty() {
                self.large.pop();
            }
            if last == place {
                return None;
            }
            *self.large_mut(place) = cell;
            return Some(last);
        }

        let chunk = self.chunks[place as usize / UNITS_PER_CHUNK].as_ref();
        let class = chunk.expect("a place belongs to a chunk in use").class as usize;
        let last = self.place_of(class, self.classes[class].cells - 1);
        if last != place {
            let mut moved = [0; MAX_CELL];
            let moved = &mut moved[..CELL_SIZES[class]];
            moved.copy_from_slice(self.cell(last));
            self.cell_mut(place).copy_from_slice(moved);
        }
        self.classes[class].cells -= 1;
        self.free_unused_chunks(class);
        (last != place).then_some(last)
    }

    /// One empty chunk may stay, so that adding and removing the same key does
    /// not allocate each time. A class without any cells keeps nothing.
    fn free_unused_chunks(&mut self, class: usize) {
        let cells = self.classes[class].cells;
        let per_chunk = CHUNK / CELL_SIZES[class];
        let keep = if cells == 0 {
            0
        } else {
            cells.div_ceil(per_chunk) + 1
        };
        while self.classes[class].chunks.len() > keep {
            let id = self.classes[class].chunks.pop().expect("longer than keep");
            self.chunks[id as usize] = None;
            self.free_chunks.push(id);
        }
    }

    /// Frees one chunk or a few large entries. Only for a store that is no
    /// longer used. Returns false once nothing is left.
    pub fn free_some(&mut self) -> bool {
        if self.chunks.pop().is_some() {
            return true;
        }
        let Some(group) = self.large.last_mut() else {
            return false;
        };
        group.truncate(group.len().saturating_sub(16));
        if group.is_empty() {
            self.large.pop();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Store {
        /// Number of entries.
        pub fn count(&self) -> usize {
            self.classes.iter().map(|class| class.cells).sum::<usize>() + self.large_count()
        }

        /// Number of chunks and large entries that use memory.
        pub fn allocated(&self) -> usize {
            self.chunks.iter().flatten().count() + self.large_count()
        }
    }

    #[test]
    fn entries_of_every_size_survive() {
        let mut store = Store::default();
        let mut places = Vec::new();
        for key_len in [0, 1, 2, 126, 127, 128, 300, 70_000] {
            for value_len in (0..600).chain([5_000, 300_000]) {
                let key = vec![b'k'; key_len];
                let value: Vec<u8> = (0..value_len).map(|n| n as u8).collect();
                places.push((store.add(&key, &value, None), key, value));
            }
        }
        for (place, key, value) in &places {
            assert!(
                store.entry(*place) == (key, value),
                "{} {}",
                key.len(),
                value.len()
            );
        }
    }

    #[test]
    fn removing_moves_the_last_cell_and_frees_chunks() {
        for size in [50, 5_000] {
            let mut store = Store::default();
            let count = 20_000;
            let value = |n: usize| vec![n as u8; size];
            let mut place_of: Vec<Place> = (0..count)
                .map(|n: usize| store.add(&n.to_le_bytes(), &value(n), None))
                .collect();
            // Remove from the front; each time another entry moves.
            for n in 0..count {
                let place = place_of[n];
                if let Some(from) = store.remove(place) {
                    let moved = usize::from_le_bytes(store.entry(place).0.try_into().unwrap());
                    assert_eq!(place_of[moved], from);
                    place_of[moved] = place;
                }
                if n % 997 == 0 {
                    for (m, &place) in place_of.iter().enumerate().skip(n + 1) {
                        assert!(store.entry(place) == (&m.to_le_bytes()[..], &value(m)[..]));
                    }
                }
            }
            assert!(store.chunks.iter().all(Option::is_none));
            assert!(store.large.is_empty());
        }
    }

    #[test]
    fn small_entries_still_fit_when_chunk_numbers_run_out() {
        let mut store = Store {
            max_chunks: 1,
            ..Store::default()
        };
        let places: Vec<Place> = (0..10_000u32)
            .map(|n| store.add(&n.to_le_bytes(), &[7; 100], None))
            .collect();
        assert!(places.iter().any(|p| p & LARGE != 0));
        for (n, &place) in places.iter().enumerate() {
            assert!(store.entry(place) == (&(n as u32).to_le_bytes()[..], &[7; 100][..]));
        }
    }
}
