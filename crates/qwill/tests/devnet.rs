//! Runs the real `qwill devnet` and checks what a person would see.
//!
//! The devnet is fast (a few hundred milliseconds for 40 slots), so these run
//! the real thing with `--pace 0` instead of faking anything.

use qwill_chain::{COIN_DECIMALS, COIN_UNIT, REWARD_PER_SEAT};
use std::io::{BufRead, BufReader};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn devnet(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_qwill"))
        .arg("devnet")
        .args(args)
        .args(["--pace", "0"])
        .output()
        .expect("run qwill")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// One validator's row of the end-of-run table, as numbers.
struct Row {
    name: String,
    votes: u64,
    missed: u64,
    earned: u128,
}

/// An amount as the log shows it (`10,207.5`) in smallest units.
fn units(cell: &str) -> u128 {
    let cell = cell.replace(',', "");
    let (whole, fraction) = cell.split_once('.').unwrap_or((&cell, ""));
    let padded = format!("{fraction:0<width$}", width = COIN_DECIMALS as usize);
    whole.parse::<u128>().expect("whole coins") * COIN_UNIT
        + padded.parse::<u128>().expect("fraction")
}

/// Reads the end-of-run table: lines like `  alice  37  10  0  602  10.5  27.5%  0.37`.
fn table(text: &str) -> Vec<Row> {
    text.lines()
        .skip_while(|line| !line.trim_start().starts_with("validator"))
        .skip(1)
        .take_while(|line| line.starts_with("  ") && !line.trim().is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split_whitespace().collect();
            Row {
                name: cells[0].to_string(),
                votes: cells[1].parse().expect("votes"),
                missed: cells[3].parse().expect("missed"),
                earned: units(cells[5]),
            }
        })
        .collect()
}

fn row<'a>(rows: &'a [Row], name: &str) -> &'a Row {
    rows.iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("no row for {name}"))
}

#[test]
fn it_runs_and_prints_a_readable_log() {
    let output = devnet(&["--slots", "12"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);

    for needle in [
        "qwill devnet: 4 validators",
        "FINAL",
        "pay ",
        "validator",
        "earned",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    for name in ["alice", "bob", "carol", "dave"] {
        assert!(text.contains(name), "missing {name}");
    }
    // Piped output must stay free of colour codes.
    assert!(!text.contains('\x1b'), "escape codes in piped output");
}

#[test]
fn every_slot_line_starts_with_the_slot_and_a_tag() {
    let text = stdout(&devnet(&["--slots", "40"]));
    let slot_lines: Vec<&str> = text.lines().filter(|l| l.starts_with("slot ")).collect();
    assert!(slot_lines.len() >= 40);
    for line in slot_lines {
        let tag = line.split_whitespace().nth(2).unwrap_or("");
        assert!(
            ["FINAL", "SKIP", "KEY", "EPOCH"].contains(&tag),
            "unexpected tag in `{line}`"
        );
    }
}

#[test]
fn rotation_shows_up_as_key_lines() {
    let text = stdout(&devnet(&["--slots", "40", "--steady"]));
    assert!(text.contains("announced a new vote key"), "{text}");
    assert!(text.contains("new vote key is now live"), "{text}");
    // Everyone was present, so nothing was skipped or missed.
    assert!(!text.contains(" SKIP "), "{text}");
    assert!(!text.contains("absent:"), "{text}");
}

#[test]
fn the_flaky_validator_is_visible_and_earns_less() {
    let text = stdout(&devnet(&["--slots", "40"]));
    assert!(text.contains("SKIP"), "no skipped slot:\n{text}");
    assert!(text.contains("absent: dave"), "{text}");

    let rows = table(&text);
    assert_eq!(rows.len(), 4);
    let dave = row(&rows, "dave");
    assert!(dave.missed > 0);
    for steady in ["alice", "bob", "carol"] {
        let other = row(&rows, steady);
        assert!(dave.earned < other.earned, "dave out-earned {steady}");
        assert!(dave.votes < other.votes);
        assert_eq!(other.missed, 0);
    }
}

#[test]
fn coins_created_match_the_slots_that_became_final() {
    let text = stdout(&devnet(&["--slots", "40"]));
    let summary = text
        .lines()
        .find(|line| line.contains("slots played"))
        .expect("summary line");
    let finals: u128 = summary
        .split("played: ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|n| n.parse().ok())
        .expect("final count");
    let created: u128 = summary
        .split(". ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .map(units)
        .expect("coins created");
    // Four validators, so a pool of four seats' pay every final slot but
    // the last (a slot is paid by the next block).
    assert_eq!(created, (finals - 1) * 4 * REWARD_PER_SEAT);

    // And the table accounts for every coin.
    let earned: u128 = table(&text).iter().map(|row| row.earned).sum();
    assert_eq!(earned, created);
}

#[test]
fn quiet_keeps_the_slot_lines_and_drops_the_detail() {
    let text = stdout(&devnet(&["--slots", "25", "--quiet"]));
    assert!(text.contains("FINAL"));
    assert!(!text.contains("pay "), "{text}");
    assert!(!text.contains(" sent "), "{text}");
}

#[test]
fn more_validators_are_listed_and_paid() {
    let text = stdout(&devnet(&["--slots", "20", "--validators", "7"]));
    let rows = table(&text);
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().all(|row| row.votes > 0));
}

#[test]
fn help_explains_the_options() {
    let output = devnet(&["--help"]);
    assert!(output.status.success());
    let text = stdout(&output);
    for flag in ["--slots", "--validators", "--pace", "--steady", "--quiet"] {
        assert!(text.contains(flag), "missing {flag}");
    }
}

#[test]
fn bad_options_fail_with_a_clear_message() {
    let cases: [(&[&str], &str); 5] = [
        (&["--validators", "3"], "--validators must be between"),
        (&["--validators", "11"], "--validators must be between"),
        (&["--key-height", "4"], "--key-height must be between"),
        (&["--slots", "many"], "invalid digit"),
        (&["--bogus"], "unknown option `--bogus`"),
    ];
    for (args, message) in cases {
        let output = devnet(args);
        assert!(!output.status.success(), "{args:?} was accepted");
        assert!(
            stderr(&output).contains(message),
            "{args:?}: expected `{message}` in `{}`",
            stderr(&output)
        );
    }
}

#[test]
fn a_missing_value_is_explained() {
    // Not through `devnet()`, which would add `--pace 0` after the flag.
    let output = Command::new(env!("CARGO_BIN_EXE_qwill"))
        .args(["devnet", "--slots"])
        .output()
        .expect("run qwill");
    assert!(!output.status.success());
    assert!(stderr(&output).contains("--slots needs a number"));
}

#[test]
fn a_closed_pipe_ends_the_run_quietly() {
    // `qwill devnet --slots 0 | head -3`: runs forever unless the reader leaves.
    let mut child = Command::new(env!("CARGO_BIN_EXE_qwill"))
        .args(["devnet", "--slots", "0", "--pace", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start qwill");

    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("first line");
    assert!(line.starts_with("qwill devnet"));
    drop(reader);

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("qwill kept running after its reader left");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());

    let mut errors = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().expect("stderr"), &mut errors).ok();
    assert!(errors.is_empty(), "unexpected stderr: {errors}");
}

#[test]
fn the_log_marks_each_epoch() {
    // 2,664 slots to an epoch: epoch 1 begins at slot 0 and epoch 2 at 2,664.
    let text = stdout(&devnet(&["--slots", "2700", "--steady"]));
    assert!(text.contains("epoch 1 begins"), "{text}");
    assert!(text.contains("epoch 2 begins"), "{text}");
    let marks = text.lines().filter(|l| l.contains("EPOCH")).count();
    assert_eq!(marks, 2, "one line per epoch start");
}
