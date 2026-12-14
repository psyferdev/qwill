//! Tests for the Media contract: files paid for on the chain by CID. Every call
//! goes through `Media::dispatch`, so the call-data layout is tested too.

use qwill_contracts::{
    media_file_gas, media_method as method, Address, Error, Event, Media, Reader, State, Writer,
    MAX_MEDIA_FILE_BYTES, MEDIA_CID_PREFIX,
};

const GAS: u64 = 1_000_000;
const MINA: Address = Address::from_byte(0xA1);
const RUE: Address = Address::from_byte(0xB0);

fn deployed() -> State {
    let mut state = State::default();
    state
        .call(MINA, 0, GAS, |ctx| Media::dispatch(ctx, &[method::DEPLOY]))
        .result
        .unwrap();
    state
}

fn run(state: &mut State, who: Address, input: &[u8]) -> qwill_contracts::Outcome<Vec<u8>> {
    state.call(who, 7, GAS, |ctx| Media::dispatch(ctx, input))
}

fn cid(fill: u8) -> Vec<u8> {
    let mut cid = MEDIA_CID_PREFIX.to_vec();
    cid.extend_from_slice(&[fill; 32]);
    cid
}

fn add(cid: &[u8], size: u64, kind: &str) -> Vec<u8> {
    Writer::new()
        .byte(method::ADD)
        .bytes(cid)
        .number(size)
        .bytes(kind.as_bytes())
        .finish()
}

fn info(cid: &[u8]) -> Vec<u8> {
    Writer::new().byte(method::INFO).bytes(cid).finish()
}

#[test]
fn a_file_is_paid_for_once_and_read_back() {
    let mut state = deployed();
    let first = run(&mut state, MINA, &add(&cid(1), 50_000, "image/webp"));
    first.result.expect("added");
    assert_eq!(
        first.events,
        vec![Event::MediaAdded {
            owner: MINA,
            size: 50_000
        }]
    );
    let out = run(&mut state, RUE, &info(&cid(1))).result.unwrap();
    let mut r = Reader::new(&out);
    assert_eq!(r.byte().unwrap(), 1);
    assert_eq!(r.address().unwrap(), MINA);
    assert_eq!(r.number().unwrap(), 50_000);
    assert_eq!(r.number().unwrap(), 7, "the slot it was added in");
    assert_eq!(r.bytes().unwrap(), b"image/webp");
    r.end().unwrap();

    // The same bytes again, by anyone: refused, the first record stands.
    assert_eq!(
        run(&mut state, RUE, &add(&cid(1), 50_000, "image/webp")).result,
        Err(Error::MediaExists)
    );
    // Unknown files read back as a single 0.
    assert_eq!(
        run(&mut state, RUE, &info(&cid(2))).result.unwrap(),
        vec![0]
    );
}

#[test]
fn the_fee_grows_with_the_size() {
    let mut small = deployed();
    let mut big = deployed();
    let a = run(&mut small, MINA, &add(&cid(1), 1_000, "image/png"));
    let b = run(&mut big, MINA, &add(&cid(1), 1_000_000, "image/png"));
    a.result.unwrap();
    b.result.unwrap();
    assert_eq!(
        b.gas_used - a.gas_used,
        media_file_gas(1_000_000) - media_file_gas(1_000),
        "the only difference is the per-KiB charge"
    );
    // The biggest file still fits in one transaction.
    assert!(media_file_gas(MAX_MEDIA_FILE_BYTES) < GAS);
    let mut state = deployed();
    run(
        &mut state,
        MINA,
        &add(&cid(3), MAX_MEDIA_FILE_BYTES, "video/webm"),
    )
    .result
    .expect("a 32 MiB video fits");
}

#[test]
fn bad_files_are_refused() {
    let mut state = deployed();
    let mut wrong_codec = cid(1);
    wrong_codec[1] = 0x70; // dag-pb, not raw
    for input in [
        add(&wrong_codec, 10, "image/png"),
        add(&cid(1)[..35], 10, "image/png"),
        add(&cid(1), 0, "image/png"),
        add(&cid(1), MAX_MEDIA_FILE_BYTES + 1, "image/png"),
        add(&cid(1), 10, "text/html"),
        add(&cid(1), 10, "image/"),
        add(&cid(1), 10, "Image/PNG"),
        add(&cid(1), 10, "image/svg+xml;charset=x"),
        add(&cid(1), 10, "image/png/x"),
        add(&cid(1), 10, "application/pdfx"),
    ] {
        assert_eq!(run(&mut state, MINA, &input).result, Err(Error::BadInput));
    }
    let kinds = [
        "image/svg+xml",
        "video/mp4",
        "audio/ogg",
        "font/woff2",
        "application/pdf",
    ];
    for (fill, kind) in (10u8..).zip(kinds) {
        run(&mut state, MINA, &add(&cid(fill), 10, kind))
            .result
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    }
}

#[test]
fn an_owner_lists_their_files_newest_first() {
    let mut state = deployed();
    for fill in 1..=5 {
        run(&mut state, MINA, &add(&cid(fill), 10, "image/png"))
            .result
            .unwrap();
    }
    run(&mut state, RUE, &add(&cid(9), 10, "image/png"))
        .result
        .unwrap();
    let page = Writer::new()
        .byte(method::BY_OWNER)
        .address(MINA)
        .number(1)
        .number(2)
        .finish();
    let out = run(&mut state, RUE, &page).result.unwrap();
    let mut r = Reader::new(&out);
    assert_eq!(r.number().unwrap(), 5);
    assert_eq!(r.bytes().unwrap(), cid(4).as_slice());
    assert_eq!(r.bytes().unwrap(), cid(3).as_slice());
    r.end().unwrap();
}
