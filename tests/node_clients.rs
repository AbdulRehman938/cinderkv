//! Runs the tests in tests/clients with Node.js: real node-redis and ioredis.

mod common;

use std::path::Path;
use std::process::Command;

#[test]
fn node_redis_and_ioredis() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/clients");
    assert!(
        folder.join("node_modules").exists(),
        "the Node clients are not installed; run: npm ci --prefix tests/clients --ignore-scripts"
    );
    let output = Command::new("node")
        .args(["--test", "--test-reporter=spec", "clients.test.mjs"])
        .current_dir(folder)
        .env("KV_SERVER", common::PROGRAM)
        .output()
        .expect("node is installed");
    let text = String::from_utf8_lossy(&output.stdout);
    println!("{text}");
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
