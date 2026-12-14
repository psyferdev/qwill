//! A counter written with `#[contract]`, for the CLI tests: a setup call (0),
//! `add(u64 n)` (1, emits `Added`), a view `total() -> u64` (2) and a payable
//! `tip()` (3).
#![no_std]
#![no_main]

use qwill_sdk::*;

pub struct Counter;

#[contract(events("Added(u64 n)"))]
impl Counter {
    #[init]
    fn setup(_ctx: &mut Context<'_>) -> Result<()> {
        Ok(())
    }

    #[call]
    fn add(ctx: &mut Context<'_>, n: u64) -> Result<()> {
        let total = ctx.get_u128(&[b"total"])? + u128::from(n);
        ctx.set_u128(&[b"total"], total)?;
        Self::emit_added(ctx, n)
    }

    #[view]
    fn total(ctx: &Context<'_>) -> Result<u64> {
        Ok(ctx.get_u128(&[b"total"])? as u64)
    }

    #[call(payable)]
    fn tip(_ctx: &mut Context<'_>) -> Result<()> {
        Ok(())
    }
}
