//! Runs the real `qwill` binary against a throwaway key folder.

use qwill_votes::{PublicKey, Signature};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

/// Small keys: 16 slots, so the tests stay fast.
const HEIGHT: &str = "4";

/// A private `QWILL_HOME` that is removed when the test ends.
struct Sandbox(PathBuf);

impl Sandbox {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        Self(std::env::temp_dir().join(format!("qwill-{name}-{}-{nanos}", std::process::id())))
    }

    fn qwill(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_qwill"))
            .args(args)
            .env("QWILL_HOME", &self.0)
            .output()
            .expect("run qwill")
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Finds the line starting with `label` (like `sig:`) and returns its value.
fn field(text: &str, label: &str) -> String {
    text.lines()
        .find_map(|line| line.strip_prefix(label))
        .unwrap_or_else(|| panic!("no `{label}` line in:\n{text}"))
        .trim()
        .to_string()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

/// Reads the `key:` and `sig:` lines of `qwill sign` back into real objects.
fn parse_signature(text: &str) -> (PublicKey, Signature) {
    let public = PublicKey::from_bytes(&unhex(&field(text, "key:"))).expect("public key");
    // 2^height slots, so the height is the number of trailing zero bits.
    let height = u8::try_from(public.capacity().trailing_zeros()).expect("height");
    let signature = Signature::from_bytes(&unhex(&field(text, "sig:")), height).expect("signature");
    (public, signature)
}

#[test]
fn help_lists_every_command() {
    let sandbox = Sandbox::new("help");
    let output = sandbox.qwill(&[]);
    assert!(output.status.success());
    for command in [
        "qwill test",
        "qwill bench",
        "qwill sign",
        "qwill rotate",
        "qwill devnet",
    ] {
        assert!(stdout(&output).contains(command), "missing {command}");
    }
}

#[test]
fn unknown_command_fails_and_shows_usage() {
    let sandbox = Sandbox::new("unknown");
    let output = sandbox.qwill(&["frobnicate"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("unknown command `frobnicate`"));
}

#[test]
fn sign_without_a_key_says_how_to_make_one() {
    let sandbox = Sandbox::new("nokey");
    let output = sandbox.qwill(&["sign", "hello"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("qwill rotate"));
}

#[test]
fn rotate_then_sign_gives_a_signature_that_verifies() {
    let sandbox = Sandbox::new("sign");
    assert!(sandbox
        .qwill(&["rotate", "--height", HEIGHT])
        .status
        .success());

    let first = sandbox.qwill(&["sign", "hello"]);
    assert!(first.status.success(), "{}", stderr(&first));
    let text = stdout(&first);
    assert!(text.starts_with("slot: 0 (15 left)"));

    let (public, signature) = parse_signature(&text);
    assert!(public.verify(0, b"hello", &signature).is_ok());
    assert!(public.verify(0, b"HELLO", &signature).is_err());

    // The next signature moves on to slot 1.
    let second = sandbox.qwill(&["sign", "again"]);
    assert!(stdout(&second).starts_with("slot: 1 (14 left)"));
}

#[test]
fn a_used_slot_cannot_be_signed_twice() {
    let sandbox = Sandbox::new("reuse");
    sandbox.qwill(&["rotate", "--height", HEIGHT]);
    assert!(sandbox
        .qwill(&["sign", "one", "--slot", "3"])
        .status
        .success());

    let replay = sandbox.qwill(&["sign", "two", "--slot", "3"]);
    assert!(!replay.status.success());
    assert!(stderr(&replay).contains("slot"));
}

#[test]
fn hex_messages_are_signed_as_bytes() {
    let sandbox = Sandbox::new("hex");
    sandbox.qwill(&["rotate", "--height", HEIGHT]);

    let output = sandbox.qwill(&["sign", "00ff10", "--hex"]);
    let text = stdout(&output);
    let (public, signature) = parse_signature(&text);
    assert!(public.verify(0, &[0x00, 0xff, 0x10], &signature).is_ok());
}

#[test]
fn rotate_retires_the_old_key_and_starts_a_fresh_one() {
    let sandbox = Sandbox::new("rotate");
    let first = sandbox.qwill(&["rotate", "--height", HEIGHT]);
    let first_key = field(&stdout(&first), "key:");
    sandbox.qwill(&["sign", "uses slot 0"]);

    let second = sandbox.qwill(&["rotate", "--height", HEIGHT]);
    assert!(second.status.success(), "{}", stderr(&second));
    let second_key = field(&stdout(&second), "key:");
    assert_ne!(first_key, second_key);

    // The old key is archived with its public half only.
    let retired: Vec<_> = std::fs::read_dir(sandbox.path().join("retired"))
        .expect("retired folder")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert_eq!(retired.len(), 1);
    assert!(retired[0].join("public.bin").exists());
    assert!(
        !retired[0].join("secret.bin").exists(),
        "secret must be gone"
    );

    // The new key starts over at slot 0.
    let signed = sandbox.qwill(&["sign", "fresh"]);
    assert!(stdout(&signed).starts_with("slot: 0 (15 left)"));
    assert_eq!(field(&stdout(&signed), "key:"), second_key);
}

#[test]
fn invalid_heights_are_rejected() {
    let sandbox = Sandbox::new("height");
    for bad in ["0", "21", "many"] {
        let output = sandbox.qwill(&["rotate", "--height", bad]);
        assert!(!output.status.success(), "height {bad} was accepted");
    }
}
