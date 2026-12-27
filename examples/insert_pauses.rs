//! Measures single inserts while a table grows, and the memory it uses.
//!
//! cargo run --release --example insert_pauses -- pauses ours|hashmap|nothing KEYS [CSV]
//! cargo run --release --example insert_pauses -- memory ours|hashmap
//! cargo run --release --example insert_pauses -- delete ours|hashmap KEYS
//!
//! `nothing` waits 650 ns instead of inserting, so that it runs about as long
//! as the others. It shows how long the system itself interrupts a program that
//! uses no table and asks for no memory.

use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant};

use kv_server::table::Table;

/// The tables under test, with the same simple interface.
enum Map {
    Ours(Box<Table>),
    HashMap(HashMap<Vec<u8>, Vec<u8>>),
    Nothing,
}

impl Map {
    fn new(name: &str) -> Self {
        match name {
            "ours" => Self::Ours(Box::default()),
            "hashmap" => Self::HashMap(HashMap::new()),
            "nothing" => Self::Nothing,
            _ => panic!("unknown table {name}"),
        }
    }

    fn insert(&mut self, key: &[u8], value: &[u8]) {
        match self {
            Self::Ours(table) => table.insert(key, value),
            Self::HashMap(map) => drop(map.insert(key.to_vec(), value.to_vec())),
            Self::Nothing => {
                let start = Instant::now();
                while start.elapsed() < Duration::from_nanos(650) {}
            }
        }
    }

    fn remove(&mut self, key: &[u8]) {
        match self {
            Self::Ours(table) => drop(table.remove(key)),
            Self::HashMap(map) => drop(map.remove(key)),
            Self::Nothing => {}
        }
    }

    /// What the event loop does when nobody needs anything.
    fn finish(&mut self) {
        if let Self::Ours(table) = self {
            while table.tidy(128) {}
        }
    }
}

/// The same shape as in the benchmark: `memtier-` and a number, 64 bytes.
fn key(n: usize) -> String {
    format!("memtier-{n}")
}

fn memory_mib() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("Linux");
    let line = status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .expect("VmRSS");
    let kib: f64 = line
        .split_whitespace()
        .nth(1)
        .expect("a number")
        .parse()
        .expect("a number");
    kib / 1024.0
}

/// Every table does the same work at the same insert each time, but the system
/// interrupts at random moments. So each insert is measured in several runs.
/// "Worst" is the slowest of the runs. "Repeated" is the middle one: a pause
/// counts only if the same insert was slow at least twice, which a random
/// interruption hardly ever achieves.
const RUNS: usize = 3;

fn pauses(name: &str, keys: usize, csv: Option<&String>) {
    // Ones, so that the memory really exists before the measurement.
    let mut runs: [Vec<u32>; RUNS] = std::array::from_fn(|_| vec![1; keys]);
    for times in &mut runs {
        let mut map = Map::new(name);
        for (n, time) in times.iter_mut().enumerate() {
            let key = key(n);
            let start = Instant::now();
            map.insert(key.as_bytes(), &[b'x'; 64]);
            *time = start.elapsed().as_nanos() as u32;
        }
    }
    let (mut worst, mut repeated) = (Vec::new(), Vec::new());
    let [a, b, c] = &runs;
    for ((&a, &b), &c) in a.iter().zip(b).zip(c) {
        let mut times = [a, b, c];
        times.sort_unstable();
        repeated.push(times[1]);
        worst.push(times[2]);
    }

    // The slowest insert in each of 500 equal parts.
    if let Some(path) = csv {
        let mut file = std::fs::File::create(path).expect("the CSV file");
        writeln!(file, "keys,worst_us,repeated_us").expect("write");
        let part = keys.div_ceil(500);
        let slowest = |times: &[u32]| f64::from(*times.iter().max().expect("not empty")) / 1000.0;
        for (n, (w, r)) in worst.chunks(part).zip(repeated.chunks(part)).enumerate() {
            let (w, r) = (slowest(w), slowest(r));
            writeln!(file, "{},{w:.1},{r:.1}", (n + 1) * part).expect("write");
        }
    }

    for (what, mut times) in [("worst", worst), ("repeated", repeated)] {
        let average = times.iter().map(|&t| f64::from(t)).sum::<f64>() / keys as f64;
        let over_1_ms = times.iter().filter(|&&t| t > 1_000_000).count();
        times.sort_unstable();
        let us = |n: usize| f64::from(times[n]) / 1000.0;
        println!(
            "{name:8} {what:8} of {RUNS} runs, {keys} inserts: average {average:.0} ns, p99.9 {:.1} us, slowest {:.1} us, over 1 ms: {over_1_ms}",
            us(keys - keys / 1000),
            us(keys - 1),
        );
    }
}

fn memory(name: &str) {
    let before = memory_mib();
    let mut map = Map::new(name);
    let mut n = 0;
    for keys in [
        1_000, 10_000, 100_000, 250_000, 500_000, 750_000, 1_000_000, 1_250_000, 1_500_000,
        2_000_000, 2_500_000, 3_000_000, 4_000_000, 5_000_000,
    ] {
        while n < keys {
            map.insert(key(n).as_bytes(), &[b'x'; 64]);
            n += 1;
        }
        map.finish();
        let used = memory_mib() - before;
        println!(
            "{name},{keys},{used:.1},{:.1}",
            used * 1048576.0 / keys as f64
        );
    }
}

fn delete(name: &str, keys: usize) {
    let mut map = Map::new(name);
    for n in 0..keys {
        map.insert(key(n).as_bytes(), &[b'x'; 64]);
    }
    map.finish();
    println!("{name}: {:.1} MiB with {keys} keys", memory_mib());
    // Nine of ten keys, spread over the whole table.
    for n in (0..keys).filter(|n| n % 10 != 0) {
        map.remove(key(n).as_bytes());
    }
    map.finish();
    std::thread::sleep(Duration::from_millis(100));
    println!("{name}: {:.1} MiB after deleting 90%", memory_mib());
    for n in (0..keys).filter(|n| n % 10 == 0) {
        map.remove(key(n).as_bytes());
    }
    map.finish();
    println!("{name}: {:.1} MiB after deleting everything", memory_mib());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let keys = || args[2].parse().expect("a number of keys");
    match args[0].as_str() {
        "pauses" => pauses(&args[1], keys(), args.get(3)),
        "memory" => memory(&args[1]),
        "delete" => delete(&args[1], keys()),
        other => panic!("unknown measurement {other}"),
    }
}
