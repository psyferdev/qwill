// Shared by the guest (compiled to RV64IM) and the test (compiled natively):
// both must produce the same 64 bytes. Exercises 64- and 128-bit arithmetic,
// division, shifts, recursion, a static table, and stack arrays.

static PRIMES: [u64; 8] = [2, 3, 5, 7, 11, 13, 17, 19];

fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn collatz_steps(mut n: u64) -> u64 {
    let mut steps = 0;
    while n > 1 && steps < 10_000 {
        n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 };
        steps += 1;
    }
    steps
}

fn ackermann(m: u64, n: u64) -> u64 {
    match (m, n) {
        (0, n) => n + 1,
        (m, 0) => ackermann(m - 1, 1),
        (m, n) => ackermann(m - 1, ackermann(m, n - 1)),
    }
}

pub fn work(input: &[u8], out: &mut [u8; 64]) {
    let h = fnv1a(input);
    let wide = (h as u128) * (h.rotate_left(29) as u128) + 0x1234_5678_9abc_def0_u128;
    let mut arr = [0i64; 24];
    for (i, x) in arr.iter_mut().enumerate() {
        *x = (h.wrapping_mul(i as u64 + 1) >> 3) as i64 / (i as i64 - 11).max(1) - (i as i64) * 1000;
    }
    // insertion sort
    for i in 1..arr.len() {
        let mut j = i;
        while j > 0 && arr[j - 1] > arr[j] {
            arr.swap(j - 1, j);
            j -= 1;
        }
    }
    let mut mix: u64 = 0;
    for (i, &v) in arr.iter().enumerate() {
        mix = mix.rotate_left(7) ^ (v as u64) ^ PRIMES[i % PRIMES.len()];
    }
    let words = [
        h,
        (wide >> 64) as u64,
        wide as u64,
        collatz_steps(h % 100_000 + 27),
        ackermann(2, 3 + (h % 5)),
        mix,
        (h as i64 / -7) as u64,
        (h as u32 as i32 % -13) as i64 as u64,
    ];
    for (chunk, w) in out.chunks_mut(8).zip(words) {
        chunk.copy_from_slice(&w.to_le_bytes());
    }
}
