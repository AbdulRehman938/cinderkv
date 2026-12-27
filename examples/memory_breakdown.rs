//! Where does the memory of `HashMap<Vec<u8>, Vec<u8>>` go? This was the
//! server's table until Phase 4.
//!
//! cargo run --release --example memory_breakdown [keys]

use std::collections::HashMap;

/// Memory of this process in bytes, as Linux sees it.
fn resident() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<f64>()
        .unwrap()
        * 1024.0
}

fn main() {
    let count: usize = std::env::args()
        .nth(1)
        .map_or(1_000_000, |n| n.parse().unwrap());
    let per_key = |bytes: f64| bytes / count as f64;
    let show = |what: &str, bytes: f64| {
        println!(
            "{what:<52} {:>7.1} MiB {:>7.1} bytes per key",
            bytes / 1048576.0,
            per_key(bytes)
        );
    };

    let start = resident();
    let mut keys = vec![Vec::new(); count];
    let mut values = vec![Vec::new(); count];
    for i in 0..count {
        keys[i] = Vec::with_capacity(0);
        values[i] = Vec::with_capacity(0);
    }
    let lists = resident();
    // The same keys as memtier: "memtier-1" and so on.
    for (i, key) in keys.iter_mut().enumerate() {
        *key = format!("memtier-{}", i + 1).as_bytes().to_vec();
    }
    let with_keys = resident();
    values.iter_mut().for_each(|value| *value = vec![b'x'; 64]);
    let with_values = resident();
    let key_bytes: usize = keys.iter().map(Vec::len).sum();
    let value_bytes: usize = values.iter().map(Vec::len).sum();
    let spare: usize = keys
        .iter()
        .chain(&values)
        .map(|v| v.capacity() - v.len())
        .sum();

    let mut map = HashMap::new();
    for (key, value) in keys.iter_mut().zip(&mut values) {
        map.insert(std::mem::take(key), std::mem::take(value));
    }
    let table = resident() - with_values;
    // hashbrown keeps 1/8 of its slots free and adds 1 control byte per slot.
    let slots = (map.capacity() * 8 / 7).next_power_of_two();

    show("key bytes", key_bytes as f64);
    show("value bytes", value_bytes as f64);
    show(
        "allocator overhead for keys",
        with_keys - lists - key_bytes as f64,
    );
    show(
        "allocator overhead for values",
        with_values - with_keys - value_bytes as f64,
    );
    show("unused capacity inside keys and values", spare as f64);
    show("table, measured", table);
    show(
        "  of which key and value headers of used slots",
        (count * 48) as f64,
    );
    show("  of which empty slots", ((slots - count) * 48) as f64);
    show("  of which control bytes", slots as f64);
    show("total", with_values - lists + table);
    println!(
        "slots: {slots}, used: {:.0}%",
        100.0 * count as f64 / slots as f64
    );
    show("(program before any data)", start);
}
