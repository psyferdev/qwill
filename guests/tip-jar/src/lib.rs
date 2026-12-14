//! A tip jar: anyone tips coins with a note; the owner empties it.
//!
//! Every `#[call]`, `#[view]` and `#[init]` method becomes callable, with its
//! arguments and results encoded for you; `events(..)` gives each event a
//! topic and an `emit_..` helper. `qwill contract build` compiles it and shows
//! the ABI manifest the macro wrote.

#![cfg_attr(target_os = "none", no_std)]

use qwill_sdk::*;

pub struct TipJar;

#[contract(events(
    "Tipped(address from, amount value, string note)",
    "Emptied(address to, amount value)"
))]
impl TipJar {
    /// Method 0, run once when the contract is deployed.
    #[init]
    fn setup(ctx: &mut Context<'_>, owner: Address) -> Result<()> {
        ctx.init_once(b"tipjar")?;
        ctx.set(&[b"owner"], &owner.0)
    }

    /// Takes the coins sent with the call. Returns how many tips so far.
    #[call(payable)]
    fn tip(ctx: &mut Context<'_>, note: String) -> Result<u64> {
        let value = ctx.value(Asset::NATIVE);
        if value == 0 || note.len() > 200 {
            return Err(Error::BadInput);
        }
        let from = ctx.caller();
        let count = ctx.get_u128(&[b"count"])? as u64 + 1;
        ctx.set_u128(&[b"count"], u128::from(count))?;
        Self::emit_tipped(ctx, from, value, note)?;
        Ok(count)
    }

    /// Sends everything to `to`. Only the owner may.
    #[call]
    fn empty(ctx: &mut Context<'_>, to: Address) -> Result<Amount> {
        let owner = Self::owner_of(ctx)?;
        if ctx.caller() != owner {
            return Err(Error::NotOwner { caller: ctx.caller() });
        }
        let me = ctx.me();
        let all = ctx.balance(me, Asset::NATIVE)?;
        ctx.transfer(to, Asset::NATIVE, all)?;
        Self::emit_emptied(ctx, to, all)?;
        Ok(all)
    }

    /// Tips so far, what the jar holds, and who owns it.
    #[view]
    fn stats(ctx: &Context<'_>) -> Result<(u64, Amount, Address)> {
        let me = ctx.me();
        Ok((
            ctx.get_u128(&[b"count"])? as u64,
            ctx.balance(me, Asset::NATIVE)?,
            Self::owner_of(ctx)?,
        ))
    }

    fn owner_of(ctx: &Context<'_>) -> Result<Address> {
        let bytes = ctx.get(&[b"owner"])?.ok_or(Error::CorruptStorage)?;
        Ok(Address(bytes.try_into().map_err(|_| Error::CorruptStorage)?))
    }
}
