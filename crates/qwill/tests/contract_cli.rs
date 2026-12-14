//! `qwill contract` against a real node: read a contract's ABI, deploy it with its
//! setup call, call it (with coins), read it, and find its logs, every
//! argument encoded from the ABI manifest inside the program.
//!
//! The contract is a real `#[contract]` counter compiled for the VM and
//! committed (`crates/vm/tests/fixtures/counter.elf`), so this machine needs no
//! RISC-V toolchain.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

struct Node {
    child: Child,
    port: u16,
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start() -> Node {
    let mut child = Command::new(env!("CARGO_BIN_EXE_qwill"))
        .args([
            "devnet", "--serve", "--port", "0", "--steady", "--pace", "60",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("qwill starts");
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    let port = loop {
        let line = lines.next().expect("an address").expect("a line");
        if let Some(rest) = line.strip_prefix("qwill devnet: open http://127.0.0.1:") {
            break rest.trim().parse().expect("a port");
        }
    };
    std::thread::spawn(move || for _ in lines {});
    Node { child, port }
}

fn home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qwill-contract-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn qwill(home: &Path, node: &Node, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_qwill"))
        .env("QWILL_HOME", home)
        .args(args)
        .args(["--node", &format!("http://127.0.0.1:{}", node.port)])
        .output()
        .expect("qwill runs")
}

fn ok(output: Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "failed:\n{stdout}\n{stderr}");
    stdout
}

/// A counter written with `#[contract]` (crates/vm/fixtures/src/bin/counter.rs),
/// committed as a built RV64IM program: a setup call (0), `add(u64 n)` (1,
/// emits Added), a view `total() -> u64` (2) and a payable `tip()` (3).
fn counter_elf() -> Vec<u8> {
    let path = format!(
        "{}/../vm/tests/fixtures/counter.elf",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn a_contract_is_deployed_called_read_and_logged_from_the_terminal() {
    let node = start();
    let home = home("flow");
    ok(qwill(&home, &node, &["wallet", "new", "--name", "mina"]));
    ok(qwill(&home, &node, &["wallet", "faucet", "--name", "mina"]));
    for _ in 0..200 {
        let balance = ok(qwill(
            &home,
            &node,
            &["wallet", "balance", "--name", "mina"],
        ));
        if balance.contains("300 QWL") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    std::fs::create_dir_all(&home).unwrap();
    let file = home.join("counter");
    std::fs::write(&file, counter_elf()).unwrap();
    let file = file.to_str().unwrap();

    // The manifest, as the CLI reads it.
    let abi = ok(qwill(&home, &node, &["contract", "abi", file]));
    for part in [
        "contract Counter",
        "add(n: u64)  [call]",
        "total() -> u64  [view]",
        "tip()  [call, payable]",
        "event Added(u64)",
    ] {
        assert!(abi.contains(part), "missing `{part}` in:\n{abi}");
    }

    // Deploy (its setup call is method 0, encoded from the manifest).
    let deployed = ok(qwill(
        &home,
        &node,
        &["contract", "deploy", file, "--name", "mina"],
    ));
    assert!(deployed.contains("landed in slot"), "{deployed}");
    let address = deployed
        .split_whitespace()
        .find(|w| w.starts_with("0x") && w.len() == 42)
        .expect("the address")
        .to_string();

    // Call it, twice; read the total.
    for n in ["5", "37"] {
        let called = ok(qwill(
            &home,
            &node,
            &["contract", "call", &address, "add", n, "--name", "mina"],
        ));
        assert!(
            called.contains("called Counter.add") && called.contains("landed"),
            "{called}"
        );
    }
    let total = ok(qwill(
        &home,
        &node,
        &["contract", "read", &address, "total", "--name", "mina"],
    ));
    assert_eq!(total.trim(), "42");

    // Coins: tip 0.5 QWL; the contract holds them.
    ok(qwill(
        &home,
        &node,
        &[
            "contract", "call", &address, "tip", "--pay", "0.5", "--name", "mina",
        ],
    ));
    let info = ok(qwill(&home, &node, &["contract", "info", &address]));
    assert!(info.contains("holds 0.5 QWL"), "{info}");
    assert!(info.contains("riscv"), "{info}");

    // Coins sent to a method that does not take them: refused at the quote.
    let refused = qwill(
        &home,
        &node,
        &[
            "contract", "call", &address, "add", "1", "--pay", "1", "--name", "mina",
        ],
    );
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("not payable"));

    // Logs, decoded with the manifest.
    let logs = ok(qwill(
        &home,
        &node,
        &["contract", "logs", &address, "Added"],
    ));
    assert!(
        logs.contains("Added n=37") && logs.contains("Added n=5"),
        "{logs}"
    );

    // Wrong arguments are explained, not sent.
    let wrong = qwill(
        &home,
        &node,
        &["contract", "call", &address, "add", "--name", "mina"],
    );
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("add takes 1 argument(s): n: u64"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn new_makes_a_contract_crate_to_start_from() {
    let dir = home("new").join("fruit-market");
    let output = Command::new(env!("CARGO_BIN_EXE_qwill"))
        .args([
            "contract",
            "new",
            "fruit-market",
            "--dir",
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cargo = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("name = \"fruit-market\"") && cargo.contains("qwill-sdk"));
    let sdk_path = cargo
        .lines()
        .find_map(|l| l.split("path = \"").nth(1)?.split('"').next())
        .unwrap();
    assert!(
        Path::new(sdk_path).join("Cargo.toml").exists(),
        "the SDK path {sdk_path} is real"
    );
    assert!(std::fs::read_to_string(dir.join("src/lib.rs"))
        .unwrap()
        .contains("#[contract("));
    // It builds for the VM: the target and toolchain are pinned, and main.rs
    // links the contract under its own crate name.
    let config = std::fs::read_to_string(dir.join(".cargo/config.toml")).unwrap();
    assert!(config.contains("riscv64im-unknown-none-elf") && config.contains("build-std"));
    assert!(std::fs::read_to_string(dir.join("rust-toolchain.toml"))
        .unwrap()
        .contains("rust-src"));
    assert!(std::fs::read_to_string(dir.join("src/main.rs"))
        .unwrap()
        .contains("use fruit_market as _;"));
    // Never over an existing folder.
    let again = Command::new(env!("CARGO_BIN_EXE_qwill"))
        .args([
            "contract",
            "new",
            "fruit-market",
            "--dir",
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!again.status.success());
}
