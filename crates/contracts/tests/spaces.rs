//! Tests for the Spaces contract: pages stored on the chain.
//!
//! Dev notes: every test drives the contract through `Spaces::dispatch`, the same
//! bytes a transaction carries, so the call-data layout is tested along with
//! the rules. `create`, `update`, `set` and the readers are checked through
//! helpers that build that call data.

use qwill_contracts::{
    space_file, space_method as method, Address, Error, Event, Outcome, Reader, SpaceInfo, Spaces,
    State, Writer, MAX_SPACE_BYTES, MAX_VALUE_LEN,
};

const GAS: u64 = 1_000_000;
const ALICE: Address = Address::from_byte(0xA1);
const BOB: Address = Address::from_byte(0xB0);

fn deployed() -> State {
    let mut state = State::default();
    let deploy = [method::DEPLOY];
    state
        .call(ALICE, 0, GAS, |ctx| Spaces::dispatch(ctx, &deploy))
        .result
        .expect("deploys");
    state
}

fn call(state: &mut State, who: Address, slot: u64, input: &[u8]) -> Outcome<Vec<u8>> {
    state.call(who, slot, GAS, |ctx| Spaces::dispatch(ctx, input))
}

fn create_input(name: &str, html: &[u8], js: &[u8], css: &[u8]) -> Vec<u8> {
    Writer::new()
        .byte(method::CREATE)
        .bytes(name.as_bytes())
        .bytes(html)
        .bytes(js)
        .bytes(css)
        .finish()
}

fn update_input(id: u64, name: &str, html: &[u8], js: &[u8], css: &[u8]) -> Vec<u8> {
    Writer::new()
        .byte(method::UPDATE)
        .number(id)
        .bytes(name.as_bytes())
        .bytes(html)
        .bytes(js)
        .bytes(css)
        .finish()
}

fn set_input(id: u64, key: &[u8], value: &[u8]) -> Vec<u8> {
    Writer::new()
        .byte(method::SET)
        .number(id)
        .bytes(key)
        .bytes(value)
        .finish()
}

/// Makes a space as `who` and returns its id.
fn create(state: &mut State, who: Address, html: &[u8], js: &[u8], css: &[u8]) -> u64 {
    let outcome = call(state, who, 5, &create_input("my page", html, js, css));
    let bytes = outcome.result.expect("creates");
    Reader::new(&bytes).number().expect("an id")
}

fn file(state: &State, id: u64, which: u8) -> Vec<u8> {
    state
        .view(|ctx| Spaces::read_file(ctx, id, which))
        .expect("reads")
}

fn info(state: &State, id: u64) -> SpaceInfo {
    state.view(|ctx| Spaces::info(ctx, id)).expect("info")
}

#[test]
fn a_space_keeps_its_three_files_exactly() {
    let mut state = deployed();
    // Longer than one piece, and not a multiple of the piece size.
    let html = "<h1>héllo</h1>".repeat(40).into_bytes();
    let js = b"console.log(1)".to_vec();
    let css = vec![b'x'; MAX_VALUE_LEN * 3];
    let id = create(&mut state, ALICE, &html, &js, &css);

    assert_eq!(id, 1);
    assert_eq!(file(&state, id, space_file::HTML), html);
    assert_eq!(file(&state, id, space_file::JS), js);
    assert_eq!(file(&state, id, space_file::CSS), css);

    let about = info(&state, id);
    assert_eq!(about.owner, ALICE);
    assert_eq!((about.created, about.updated), (5, 5));
    assert_eq!(about.name, b"my page");
    assert_eq!(
        about.sizes,
        [html.len() as u32, js.len() as u32, css.len() as u32]
    );
}

#[test]
fn empty_script_and_style_are_fine_but_a_page_needs_html() {
    let mut state = deployed();
    let id = create(&mut state, ALICE, b"<p>hi</p>", b"", b"");
    assert!(file(&state, id, space_file::JS).is_empty());
    assert!(file(&state, id, space_file::CSS).is_empty());

    let nothing = call(
        &mut state,
        ALICE,
        6,
        &create_input("blank", b"", b"x", b"y"),
    );
    assert_eq!(nothing.result, Err(Error::BadInput));
}

#[test]
fn ids_count_up_and_creating_announces_itself() {
    let mut state = deployed();
    let first = call(&mut state, ALICE, 1, &create_input("a", b"<p>", b"", b""));
    assert_eq!(
        first.events,
        vec![Event::SpaceCreated {
            id: 1,
            owner: ALICE
        }]
    );
    assert_eq!(create(&mut state, BOB, b"<p>", b"", b""), 2);
    let count = call(&mut state, BOB, 7, &[method::COUNT]).result.unwrap();
    assert_eq!(Reader::new(&count).number().unwrap(), 2);
}

#[test]
fn only_the_owner_can_change_a_space() {
    let mut state = deployed();
    let id = create(&mut state, ALICE, b"<p>one</p>", b"", b"");

    let theft = call(
        &mut state,
        BOB,
        9,
        &update_input(id, "mine now", b"<p>bob</p>", b"", b""),
    );
    assert_eq!(theft.result, Err(Error::NotOwner { caller: BOB }));
    assert_eq!(file(&state, id, space_file::HTML), b"<p>one</p>");

    let edit = call(
        &mut state,
        ALICE,
        10,
        &update_input(id, "renamed", b"<p>two</p>", b"let a;", b""),
    );
    edit.result.expect("the owner may");
    assert_eq!(file(&state, id, space_file::HTML), b"<p>two</p>");
    assert_eq!(file(&state, id, space_file::JS), b"let a;");
    let about = info(&state, id);
    assert_eq!((about.created, about.updated), (5, 10));
    assert_eq!(about.name, b"renamed");
}

#[test]
fn a_shorter_page_frees_what_it_no_longer_uses() {
    let mut state = deployed();
    let big = vec![b'a'; MAX_VALUE_LEN * 10];
    let id = create(&mut state, ALICE, &big, b"", b"");
    let full = state.len();

    call(
        &mut state,
        ALICE,
        6,
        &update_input(id, "my page", b"<p>", b"", b""),
    )
    .result
    .expect("shrinks");
    assert_eq!(state.len(), full - 9, "nine of the ten pieces are gone");
    assert_eq!(file(&state, id, space_file::HTML), b"<p>");
}

#[test]
fn an_update_pays_only_for_what_changed() {
    let mut state = deployed();
    let mut html = vec![b'a'; MAX_VALUE_LEN * 20];
    let id = create(&mut state, ALICE, &html, b"", b"");

    // Change one byte in the last piece.
    *html.last_mut().unwrap() = b'z';
    let small = call(
        &mut state,
        ALICE,
        6,
        &update_input(id, "my page", &html, b"", b""),
    );
    small.result.expect("updates");

    // Rewriting everything would cost 20 writes; this cost about one.
    let rewrite_all = 20 * (qwill_contracts::gas::WRITE + 2 * (MAX_VALUE_LEN as u64));
    assert!(small.gas_used < rewrite_all / 4, "{} gas", small.gas_used);
}

#[test]
fn cost_grows_with_the_size_of_the_page() {
    let mut state = deployed();
    let small = call(
        &mut state,
        ALICE,
        5,
        &create_input("s", &[b'a'; 1_000], b"", b""),
    );
    let large = call(
        &mut state,
        ALICE,
        5,
        &create_input("l", &[b'a'; 10_000], b"", b""),
    );
    assert!(
        large.gas_used > small.gas_used * 8,
        "{} vs {}",
        large.gas_used,
        small.gas_used
    );
}

#[test]
fn the_biggest_space_still_fits_in_one_transaction() {
    let mut state = deployed();
    let html = vec![b'a'; MAX_SPACE_BYTES - 2];
    let outcome = call(
        &mut state,
        ALICE,
        5,
        &create_input("max", &html, b"1", b"2"),
    );
    outcome.result.expect("the limit is allowed");
    assert!(
        outcome.gas_used < GAS,
        "{} gas is more than a transaction may use",
        outcome.gas_used
    );

    let over = call(
        &mut state,
        ALICE,
        6,
        &create_input("over", &html, b"123", b""),
    );
    assert_eq!(over.result, Err(Error::SpaceTooLarge));
}

#[test]
fn names_are_short_text() {
    let mut state = deployed();
    for bad in ["", &"n".repeat(33), "tab\there", "line\nbreak"] {
        let outcome = call(&mut state, ALICE, 5, &create_input(bad, b"<p>", b"", b""));
        assert_eq!(outcome.result, Err(Error::BadInput), "{bad:?}");
    }
    let not_text = Writer::new()
        .byte(method::CREATE)
        .bytes(&[0xff, 0xfe])
        .bytes(b"<p>")
        .bytes(b"")
        .bytes(b"")
        .finish();
    assert_eq!(
        call(&mut state, ALICE, 5, &not_text).result,
        Err(Error::BadInput)
    );
    let fine = call(
        &mut state,
        ALICE,
        5,
        &create_input(&"é".repeat(16), b"<p>", b"", b""),
    );
    fine.result.expect("32 bytes of text is allowed");
    // A failed create leaves nothing behind, not even a number used up.
    assert_eq!(create(&mut state, ALICE, b"<p>", b"", b""), 2);
}

#[test]
fn everyone_has_their_own_shelf() {
    let mut state = deployed();
    let id = create(&mut state, ALICE, b"<p>", b"", b"");

    call(&mut state, ALICE, 6, &set_input(id, b"score", b"10"))
        .result
        .expect("alice saves");
    call(&mut state, BOB, 6, &set_input(id, b"score", b"99"))
        .result
        .expect("bob saves");

    let read = |who, key: &[u8]| state.view(|ctx| Spaces::get(ctx, id, who, key)).unwrap();
    assert_eq!(read(ALICE, b"score").as_deref(), Some(&b"10"[..]));
    assert_eq!(read(BOB, b"score").as_deref(), Some(&b"99"[..]));
    assert_eq!(read(ALICE, b"other"), None);

    // An empty value deletes, and costs the state nothing afterwards.
    let before = state.len();
    call(&mut state, BOB, 7, &set_input(id, b"score", b""))
        .result
        .expect("deletes");
    assert_eq!(state.len(), before - 1);
    assert_eq!(
        state
            .view(|ctx| Spaces::get(ctx, id, BOB, b"score"))
            .unwrap(),
        None
    );
}

#[test]
fn the_get_call_says_whether_a_value_is_there() {
    let mut state = deployed();
    let id = create(&mut state, ALICE, b"<p>", b"", b"");
    call(&mut state, ALICE, 6, &set_input(id, b"k", b"v"))
        .result
        .unwrap();
    let mut get = |who: Address, key: &[u8]| {
        let input = Writer::new()
            .byte(method::GET)
            .number(id)
            .address(who)
            .bytes(key)
            .finish();
        call(&mut state, ALICE, 7, &input).result.unwrap()
    };
    assert_eq!(get(ALICE, b"k"), b"\x01v");
    assert_eq!(get(BOB, b"k"), b"\x00");
}

#[test]
fn shelf_limits_are_enforced() {
    let mut state = deployed();
    let id = create(&mut state, ALICE, b"<p>", b"", b"");
    let long_key = [b'k'; 33];
    for (key, value, error) in [
        (&b""[..], &b"v"[..], Error::BadInput),
        (&long_key[..], &b"v"[..], Error::BadInput),
        (
            &b"k"[..],
            &[0u8; MAX_VALUE_LEN + 1][..],
            Error::ValueTooLarge,
        ),
    ] {
        let outcome = call(&mut state, ALICE, 6, &set_input(id, key, value));
        assert_eq!(outcome.result, Err(error));
    }
    let full = [7u8; MAX_VALUE_LEN];
    call(&mut state, ALICE, 6, &set_input(id, &[b'k'; 32], &full))
        .result
        .expect("the limit is allowed");
}

#[test]
fn a_space_that_does_not_exist_says_so() {
    let mut state = deployed();
    for input in [
        set_input(1, b"k", b"v"),
        update_input(9, "x", b"<p>", b"", b""),
        Writer::new().byte(method::INFO).number(3).finish(),
        Writer::new().byte(method::FILE).number(3).byte(0).finish(),
    ] {
        assert_eq!(
            call(&mut state, ALICE, 5, &input).result,
            Err(Error::NoSuchSpace)
        );
    }
    let id = create(&mut state, ALICE, b"<p>", b"", b"");
    let bad_file = Writer::new().byte(method::FILE).number(id).byte(3).finish();
    assert_eq!(
        call(&mut state, ALICE, 5, &bad_file).result,
        Err(Error::BadInput)
    );
}

#[test]
fn damaged_call_data_is_bad_input_not_a_panic() {
    let mut state = deployed();
    let good = create_input("a", b"<p>", b"", b"");
    // Every cut of a good call, and one extra byte, and a made-up method.
    for cut in 0..good.len() {
        assert_eq!(
            call(&mut state, ALICE, 5, &good[..cut]).result,
            Err(Error::BadInput),
            "cut {cut}"
        );
    }
    let mut extra = good.clone();
    extra.push(0);
    assert_eq!(
        call(&mut state, ALICE, 5, &extra).result,
        Err(Error::BadInput)
    );
    assert_eq!(
        call(&mut state, ALICE, 5, &[99]).result,
        Err(Error::BadInput)
    );
    // A length that claims more bytes than there are.
    let lie = [&[method::CREATE][..], &[0xff, 0xff, 0xff, 0xff]].concat();
    assert_eq!(
        call(&mut state, ALICE, 5, &lie).result,
        Err(Error::BadInput)
    );
}

#[test]
fn it_can_only_be_deployed_once() {
    let mut state = deployed();
    assert_eq!(
        call(&mut state, ALICE, 1, &[method::DEPLOY]).result,
        Err(Error::AlreadyInitialized)
    );
}
