//! Benchmarks the signature schemes and the verification engine.
//!
//!     cargo run --release -p qwill-bench
//!
//! Part 1 measures each scheme on its own, including how verification splits
//! into "decode the key" and "check the signature".
//! Part 2 measures the engine on a realistic workload: many transactions from
//! a smaller set of active accounts.
//!
//! Part 3 measures forward-secure vote keys: making one, signing (in memory
//! and with the state fsynced to disk), and verifying.
//!
//! Timings are wall-clock means on whatever machine runs this; treat them as
//! indicative, not authoritative.

use qwill_crypto::schemes::ed25519::Ed25519;
use qwill_crypto::schemes::fn_dsa::FnDsa;
use qwill_crypto::schemes::ids;
use qwill_crypto::schemes::ml_dsa::{MlDsaFips204, MlDsaLibcrux};
use qwill_crypto::schemes::slh_dsa::SlhDsa;
use qwill_crypto::{wire, Config, Scheme, SignedTx, Signer, Verifier, SCHEMES};
use qwill_votes::{signature_len, FileStore, MemoryStore, VoteKey, HASH_NAME, PUBLIC_KEY_LEN};
use std::hint::black_box;
use std::time::{Duration, Instant};

// ── Settings ────────────────────────────────────────────────────────────
/// Wall-clock budget per measured operation (part 1).
const BUDGET: Duration = Duration::from_millis(1000);
/// Minimum iterations, even if one call exceeds the budget (slow schemes).
const MIN_ITERS: u32 = 5;
/// Size of the message being signed: a small transaction body.
const MSG_LEN: usize = 128;

/// Part 2: how many transactions, from how many distinct accounts.
const PIPELINE_TXS: usize = 2_000;
const PIPELINE_ACCOUNTS: usize = 200;
/// Part 2: each mode is run this many times; the fastest run is reported.
const PIPELINE_RUNS: usize = 3;
/// Part 2: schemes too slow to sign thousands of transactions with.
const PIPELINE_SKIP: &[u8] = &[ids::SLH_DSA];

/// Part 3: the vote key has `2^VOTE_HEIGHT` slots.
const VOTE_HEIGHT: u8 = 10;
/// Part 3: how many signatures to time (must be at most `2^VOTE_HEIGHT`).
const VOTE_SIGNS: u32 = 256;

/// Part 1: the schemes to measure. Edit freely.
fn candidates() -> Vec<&'static dyn Scheme> {
    vec![&Ed25519, &FnDsa, &MlDsaFips204, &MlDsaLibcrux, &SlhDsa]
}

// ── Entry point ─────────────────────────────────────────────────────────
fn main() {
    print_environment();
    part1_schemes();
    part2_pipeline();
    part3_vote_keys();
}

// ── Part 1: single schemes ──────────────────────────────────────────────
struct SchemeRow {
    name: &'static str,
    tx_overhead: usize,
    keygen: Duration,
    sign: Duration,
    /// Decoding the public key (`Scheme::prepare`).
    decode: Duration,
    /// Checking a signature with an already-decoded key.
    verify: Duration,
}

fn part1_schemes() {
    println!("\n## Part 1: schemes ({MSG_LEN}-byte message)\n");
    let msg = vec![0xAB; MSG_LEN];

    let rows: Vec<SchemeRow> = candidates()
        .into_iter()
        .map(|scheme| {
            eprintln!("part 1: {}", scheme.name());
            bench_scheme(scheme, &msg)
        })
        .collect();

    println!("| Scheme | Tx overhead | Keygen | Sign | Key decode | Verify | Verifies/s cold key | Verifies/s warm key |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    for row in &rows {
        let cold = row.decode + row.verify;
        println!(
            "| {} | {} B | {} | {} | {} | {} | {:.0} | {:.0} |",
            row.name,
            row.tx_overhead,
            fmt_time(row.keygen),
            fmt_time(row.sign),
            fmt_time(row.decode),
            fmt_time(row.verify),
            per_second(cold),
            per_second(row.verify),
        );
    }
    println!("\n*Cold key* = decode + verify, as when a key is seen for the first time.");
    println!("*Warm key* = verify only, as when the key is already in the key cache.");
}

fn bench_scheme(scheme: &dyn Scheme, msg: &[u8]) -> SchemeRow {
    let keygen = mean_time(|| {
        black_box(scheme.generate().expect("keygen"));
    });

    let mut signer = scheme.generate().expect("keygen");
    let pk = signer.public_key();
    let sig = signer.sign(msg).expect("sign");
    let sign = mean_time(|| {
        black_box(signer.sign(black_box(msg)).expect("sign"));
    });

    let decode = mean_time(|| {
        black_box(scheme.prepare(black_box(&pk)).expect("prepare"));
    });

    let key = scheme.prepare(&pk).expect("prepare");
    let verify = mean_time(|| {
        key.verify(black_box(msg), black_box(&sig)).expect("verify");
    });

    SchemeRow {
        name: scheme.name(),
        tx_overhead: scheme.reveal_overhead(),
        keygen,
        sign,
        decode,
        verify,
    }
}

// ── Part 2: verification pipeline ───────────────────────────────────────
fn part2_pipeline() {
    let threads = rayon::current_num_threads();
    println!(
        "\n## Part 2: verification pipeline ({PIPELINE_TXS} txs from {PIPELINE_ACCOUNTS} accounts, {threads} threads)\n"
    );

    for scheme in SCHEMES.iter().filter(|s| !PIPELINE_SKIP.contains(&s.id())) {
        eprintln!("part 2: {}: signing workload", scheme.name());
        let txs = build_workload(*scheme);
        pipeline_table(scheme.name(), &txs, threads);
    }
}

fn pipeline_table(name: &str, txs: &[SignedTx], threads: usize) {
    let no_caches = Config {
        key_cache_size: 0,
        verified_cache_size: 0,
    };
    let key_cache_only = Config {
        key_cache_size: PIPELINE_ACCOUNTS * 2,
        verified_cache_size: 0,
    };

    eprintln!("part 2: {name}: measuring");
    let modes: [(String, Duration); 4] = [
        (
            "Sequential, no caches (baseline)".to_string(),
            run_sequential(txs, no_caches),
        ),
        (
            format!("Parallel, {threads} threads"),
            run_parallel(txs, no_caches),
        ),
        (
            "Parallel + key cache".to_string(),
            run_parallel(txs, key_cache_only),
        ),
        (
            "Re-check after mempool (verified cache)".to_string(),
            run_recheck(txs),
        ),
    ];

    let baseline = modes[0].1;
    println!("### {name}\n");
    println!("| Mode | Time | Txs/s | Speedup |");
    println!("|---|---:|---:|---:|");
    for (mode, time) in &modes {
        println!(
            "| {mode} | {} | {:.0} | {:.1}x |",
            fmt_time(*time),
            txs.len() as f64 / time.as_secs_f64(),
            baseline.as_secs_f64() / time.as_secs_f64(),
        );
    }
    println!();
}

/// `PIPELINE_TXS` signed transactions, spread round-robin over
/// `PIPELINE_ACCOUNTS` accounts.
fn build_workload(scheme: &dyn Scheme) -> Vec<SignedTx> {
    let mut accounts: Vec<(Box<dyn Signer>, Vec<u8>)> = (0..PIPELINE_ACCOUNTS)
        .map(|_| {
            let signer = scheme.generate().expect("keygen");
            let pk = signer.public_key();
            (signer, pk)
        })
        .collect();

    (0..PIPELINE_TXS)
        .map(|i| {
            let (signer, pk) = &mut accounts[i % PIPELINE_ACCOUNTS];

            let mut msg = vec![0u8; MSG_LEN];
            msg[..8].copy_from_slice(&(i as u64).to_le_bytes());

            let sig = signer.sign(&msg).expect("sign");
            SignedTx {
                wire: wire::encode(scheme, pk, &sig),
                msg,
            }
        })
        .collect()
}

fn run_sequential(txs: &[SignedTx], config: Config) -> Duration {
    fastest(|| {
        let verifier = Verifier::new(config);
        let start = Instant::now();
        for tx in txs {
            verifier.verify(&tx.msg, &tx.wire).expect("valid tx");
        }
        start.elapsed()
    })
}

fn run_parallel(txs: &[SignedTx], config: Config) -> Duration {
    fastest(|| {
        let verifier = Verifier::new(config);
        let start = Instant::now();
        let results = verifier.verify_batch(txs);
        let elapsed = start.elapsed();
        assert!(results.iter().all(Result::is_ok));
        elapsed
    })
}

/// Models a node that verified a batch at mempool admission and now sees the
/// same transactions again inside a block. Only the second pass is timed.
fn run_recheck(txs: &[SignedTx]) -> Duration {
    fastest(|| {
        let verifier = Verifier::new(Config::default());
        verifier.verify_batch(txs); // mempool pass, not timed

        let start = Instant::now();
        let results = verifier.verify_batch(txs);
        let elapsed = start.elapsed();
        assert!(results.iter().all(Result::is_ok));
        elapsed
    })
}

// ── Part 3: forward-secure vote keys ────────────────────────────────────
fn part3_vote_keys() {
    println!("\nPart 3: forward-secure vote keys ({HASH_NAME}, 2^{VOTE_HEIGHT} slots)");
    println!(
        "  public key {PUBLIC_KEY_LEN} B, signature {} B\n",
        signature_len(VOTE_HEIGHT)
    );

    // Making a key builds the whole Merkle tree, so time it once, not a mean.
    let started = Instant::now();
    let (mut key, public) =
        VoteKey::generate(VOTE_HEIGHT, MemoryStore::default()).expect("vote key");
    let keygen = started.elapsed();

    // Signing uses up a slot, so each timed call uses the next one.
    let msg = [7u8; MSG_LEN];
    let started = Instant::now();
    let signatures: Vec<_> = (0..VOTE_SIGNS)
        .map(|slot| key.sign(slot, &msg).expect("sign"))
        .collect();
    let sign = started.elapsed() / VOTE_SIGNS;

    let mut slot = 0usize;
    let verify = mean_time(|| {
        let i = slot % signatures.len();
        slot += 1;
        public
            .verify(i as u32, &msg, black_box(&signatures[i]))
            .expect("valid");
    });

    // The same signing, but each slot's new state is fsynced before release.
    let dir = std::env::temp_dir().join(format!("qwill-bench-votes-{}", std::process::id()));
    let (mut durable, _) =
        VoteKey::generate(VOTE_HEIGHT, FileStore::new(&dir).expect("temp folder"))
            .expect("vote key");
    let durable_signs = VOTE_SIGNS.min(64);
    let started = Instant::now();
    for slot in 0..durable_signs {
        durable.sign(slot, &msg).expect("sign");
    }
    let sign_durable = started.elapsed() / durable_signs;
    let _ = std::fs::remove_dir_all(&dir);

    println!("  {:<28}{:>12}", "keygen (once)", fmt_time(keygen));
    println!("  {:<28}{:>12}", "sign (in memory)", fmt_time(sign));
    println!(
        "  {:<28}{:>12}",
        "sign (fsynced to disk)",
        fmt_time(sign_durable)
    );
    println!(
        "  {:<28}{:>12}   {:.0} verifies/s",
        "verify",
        fmt_time(verify),
        per_second(verify)
    );
}

// ── Measurement helpers ─────────────────────────────────────────────────
/// Mean time per call, running for at least `BUDGET` and `MIN_ITERS` calls.
fn mean_time(mut op: impl FnMut()) -> Duration {
    op(); // warm-up: caches, lazy CPU feature detection
    let start = Instant::now();
    let mut iters = 0u32;
    while iters < MIN_ITERS || start.elapsed() < BUDGET {
        op();
        iters += 1;
    }
    start.elapsed() / iters
}

/// The fastest of `PIPELINE_RUNS` runs; least affected by noisy neighbours.
fn fastest(mut run: impl FnMut() -> Duration) -> Duration {
    (0..PIPELINE_RUNS)
        .map(|_| run())
        .min()
        .expect("at least one run")
}

fn per_second(per_op: Duration) -> f64 {
    1.0 / per_op.as_secs_f64()
}

fn fmt_time(d: Duration) -> String {
    let micros = d.as_secs_f64() * 1e6;
    if micros < 1_000.0 {
        format!("{micros:.1} µs")
    } else if micros < 1_000_000.0 {
        format!("{:.2} ms", micros / 1e3)
    } else {
        format!("{:.2} s", micros / 1e6)
    }
}

// ── Environment ─────────────────────────────────────────────────────────
fn print_environment() {
    println!("CPU: {} (AVX2: {})", cpu_model(), has_avx2());
    println!("Cores available to rayon: {}", rayon::current_num_threads());
}

fn cpu_model() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|info| {
            info.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split(':').nth(1))
                .map(|name| name.trim().to_string())
        })
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(target_arch = "x86_64")]
fn has_avx2() -> bool {
    is_x86_feature_detected!("avx2")
}

#[cfg(not(target_arch = "x86_64"))]
fn has_avx2() -> bool {
    false
}
