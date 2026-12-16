//! Any instruction stream: the interpreter never panics, never runs past its
//! gas, and two runs of the same code end in the same state (determinism).
#![no_main]
use libfuzzer_sys::fuzz_target;
use qwill_rv::{Config, Ctx, Flow, Host, Machine};

const GAS: u64 = 20_000;

/// Answers every ecall: echoes a hash of the arguments, sometimes reads and
/// writes guest memory, halts on call 0.
struct Echo(u64);

impl Host for Echo {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
        let n = cx.call();
        if n == 0 {
            return Ok(Flow::Halt);
        }
        let (a0, a1) = (cx.arg(0), cx.arg(1));
        self.0 = self.0.wrapping_mul(31).wrapping_add(n ^ a0 ^ a1);
        match n % 4 {
            1 => {
                let bytes = cx.read(a0, a1 % 64)?.to_vec();
                self.0 = self.0.wrapping_add(bytes.len() as u64);
            }
            2 => cx.write(a0, &self.0.to_le_bytes()[..(a1 % 9) as usize])?,
            3 => cx.charge(a1 % 1000)?,
            _ => {}
        }
        cx.set_ret(self.0);
        Ok(Flow::Continue)
    }
}

fn run(words: &[u32]) -> (Result<String, String>, u64, u64) {
    let config = Config { memory_size: 64 * 1024, stack_size: Some(4096), ..Config::default() };
    let Ok(mut m) = Machine::from_words(words, 0x1000, &config) else {
        return (Err("load".into()), 0, 0);
    };
    let mut host = Echo(0);
    let result = m.run(&mut host, GAS).map(|h| format!("{h:?}")).map_err(|t| format!("{t:?}"));
    assert!(m.gas_left() <= GAS, "gas went up");
    (result, m.gas_left(), host.0)
}

fuzz_target!(|data: &[u8]| {
    let words: Vec<u32> = data
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .take(4096)
        .collect();
    if words.is_empty() {
        return;
    }
    let first = run(&words);
    let second = run(&words);
    assert_eq!(first, second, "same code, different outcome");
});
