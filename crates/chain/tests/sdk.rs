//! A contract written with `qwill-sdk`'s `#[contract]` macro, run natively against
//! the real registry and ledger: the generated dispatcher, the payable rule,
//! views, events with topics, and the ABI manifest.

use qwill_chain::{Coin, Ledger, Registry};
use qwill_sdk::*;
use sha3::{Digest, Keccak256};

const GAS: u64 = 1_000_000;
const ALICE: Address = Address([0xA1; 20]);
const BOB: Address = Address([0xB0; 20]);

/// A tip jar with an owner who can take the tips out.
pub struct TipJar;

#[contract(
    name = "TipJar",
    events(
        "Tipped(address from, amount value, string note)",
        "Emptied(address to, amount value)"
    )
)]
impl TipJar {
    #[init]
    fn setup(ctx: &mut Context<'_>, owner: Address) -> Result<()> {
        ctx.init_once(b"tipjar")?;
        ctx.set(&[b"owner"], &owner.0)
    }

    #[call(payable)]
    fn tip(ctx: &mut Context<'_>, note: String) -> Result<u64> {
        let value = ctx.value(Asset::NATIVE);
        if value == 0 {
            return Err(Error::BadInput);
        }
        let from = ctx.caller();
        let count = ctx.get_u128(&[b"count"])? as u64 + 1;
        ctx.set_u128(&[b"count"], u128::from(count))?;
        Self::emit_tipped(ctx, from, value, note)?;
        Ok(count)
    }

    #[call]
    fn empty(ctx: &mut Context<'_>, to: Address) -> Result<Amount> {
        let owner = Self::owner_of(ctx)?;
        if ctx.caller() != owner {
            return Err(Error::NotOwner {
                caller: ctx.caller(),
            });
        }
        let me = ctx.me();
        let all = ctx.balance(me, Asset::NATIVE)?;
        ctx.transfer(to, Asset::NATIVE, all)?;
        Self::emit_emptied(ctx, to, all)?;
        Ok(all)
    }

    #[view]
    fn stats(ctx: &Context<'_>) -> Result<(u64, Amount, Address)> {
        let me = ctx.me();
        Ok((
            ctx.get_u128(&[b"count"])? as u64,
            ctx.balance(me, Asset::NATIVE)?,
            Self::owner_of(ctx)?,
        ))
    }

    #[view(id = 9)]
    fn echo(
        _ctx: &Context<'_>,
        flag: bool,
        word: [u8; 32],
        blob: Vec<u8>,
    ) -> Result<(bool, [u8; 32], Vec<u8>)> {
        Ok((flag, word, blob))
    }

    /// An ordinary helper: no attribute, so not callable.
    fn owner_of(ctx: &Context<'_>) -> Result<Address> {
        let bytes = ctx.get(&[b"owner"])?.ok_or(Error::CorruptStorage)?;
        Ok(Address(
            bytes.try_into().map_err(|_| Error::CorruptStorage)?,
        ))
    }
}

fn setup() -> (Registry, Ledger, Address) {
    let mut registry = Registry::default();
    let mut ledger = Ledger::default();
    ledger.mint_coin(Coin::Native, ALICE, 1_000_000).unwrap();
    ledger.mint_coin(Coin::Native, BOB, 1_000_000).unwrap();
    let init = Writer::new().byte(0).address(ALICE).finish();
    let jar = registry
        .deploy_native(ALICE, 0, "tipjar", TipJar::dispatch, &init, 0, GAS)
        .unwrap()
        .address;
    (registry, ledger, jar)
}

#[test]
fn the_macro_writes_a_working_dispatcher() {
    let (mut registry, mut ledger, jar) = setup();
    // Method ids: init 0, then tip 1, empty 2, stats 3, echo 9 (chosen).
    let tip = Writer::new()
        .byte(1)
        .bytes(b"for the rooftop garden")
        .finish();
    let done = registry
        .call_tx(
            &mut ledger,
            jar,
            BOB,
            &[(Asset::NATIVE, 2_500)],
            1,
            GAS,
            &tip,
        )
        .unwrap();
    assert_eq!(
        done.result.unwrap(),
        1u64.to_be_bytes().to_vec(),
        "returns the count"
    );

    // The event: topic = keccak256("Tipped(address,amount,string)").
    let topic: [u8; 32] = Keccak256::digest(b"Tipped(address,amount,string)").into();
    assert_eq!(TipJar::TIPPED, topic);
    let Event::Log { topics, data } = &done.events[0] else {
        panic!("not a log: {:?}", done.events)
    };
    assert_eq!(topics, &vec![topic]);
    let mut r = Reader::new(data);
    assert_eq!(r.address().unwrap(), BOB);
    assert_eq!(r.amount().unwrap(), 2_500);
    assert_eq!(r.bytes().unwrap(), b"for the rooftop garden");

    // A view returns a tuple, encoded in order.
    let stats = registry
        .dry_run_with(Some(&ledger), jar, BOB, &[], 1, GAS, &[3])
        .unwrap();
    let out = stats.result.unwrap();
    let mut r = Reader::new(&out);
    assert_eq!(r.number().unwrap(), 1);
    assert_eq!(r.amount().unwrap(), 2_500);
    assert_eq!(r.address().unwrap(), ALICE);

    // Every argument type round-trips.
    let echo = Writer::new()
        .byte(9)
        .byte(1)
        .bytes(&[7; 32])
        .bytes(b"xyz")
        .finish();
    let out = registry
        .dry_run(jar, BOB, 1, GAS, &echo)
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        out,
        Writer::new().byte(1).bytes(&[7; 32]).bytes(b"xyz").finish()
    );
}

#[test]
fn coins_sent_to_a_method_that_does_not_take_them_are_refused_and_returned() {
    let (mut registry, mut ledger, jar) = setup();
    let empty = Writer::new().byte(2).address(ALICE).finish();
    let done = registry
        .call_tx(
            &mut ledger,
            jar,
            ALICE,
            &[(Asset::NATIVE, 10)],
            1,
            GAS,
            &empty,
        )
        .unwrap();
    assert_eq!(done.result, Err(Error::NotPayable));
    assert_eq!(ledger.balance_of(Coin::Native, ALICE), 1_000_000);
}

#[test]
fn only_the_owner_empties_the_jar() {
    let (mut registry, mut ledger, jar) = setup();
    let tip = Writer::new().byte(1).bytes(b"").finish();
    registry
        .call_tx(&mut ledger, jar, BOB, &[(Asset::NATIVE, 900)], 1, GAS, &tip)
        .unwrap()
        .result
        .unwrap();
    let empty = Writer::new().byte(2).address(BOB).finish();
    let refused = registry
        .call_tx(&mut ledger, jar, BOB, &[], 1, GAS, &empty)
        .unwrap();
    assert!(matches!(refused.result, Err(Error::NotOwner { .. })));
    let empty_to_alice = Writer::new().byte(2).address(ALICE).finish();
    let done = registry
        .call_tx(&mut ledger, jar, ALICE, &[], 1, GAS, &empty_to_alice)
        .unwrap();
    assert_eq!(done.result.unwrap(), 900u128.to_be_bytes().to_vec());
    assert_eq!(ledger.balance_of(Coin::Native, ALICE), 1_000_900);
    assert_eq!(ledger.balance_of(Coin::Native, jar), 0);
}

#[test]
fn bad_calls_are_refused() {
    let (mut registry, mut ledger, jar) = setup();
    // Unknown method, extra bytes, a second setup.
    for input in [
        vec![77],
        vec![3, 0],
        Writer::new().byte(0).address(BOB).finish(),
    ] {
        let done = registry
            .call_tx(&mut ledger, jar, BOB, &[], 1, GAS, &input)
            .unwrap();
        assert!(done.result.is_err(), "{input:?} should fail");
    }
}

#[test]
fn the_manifest_describes_the_contract() {
    let abi = TipJar::ABI;
    for part in [
        r#""qwill_abi":1"#,
        r#""name":"TipJar""#,
        r#"{"id":0,"name":"setup","kind":"init","payable":false,"args":[{"name":"owner","type":"address"}],"returns":[]}"#,
        r#"{"id":1,"name":"tip","kind":"call","payable":true,"args":[{"name":"note","type":"string"}],"returns":["u64"]}"#,
        r#"{"id":3,"name":"stats","kind":"view","payable":false,"args":[],"returns":["u64","amount","address"]}"#,
        r#"{"id":9,"name":"echo","kind":"view""#,
        r#""signature":"Tipped(address,amount,string)""#,
        r#""signature":"Emptied(address,amount)""#,
    ] {
        assert!(abi.contains(part), "missing {part} in {abi}");
    }
    assert!(!abi.contains("owner_of"), "helpers are not in the manifest");
    let topic: String = TipJar::EMPTIED.iter().map(|b| format!("{b:02x}")).collect();
    assert!(abi.contains(&topic));
}
