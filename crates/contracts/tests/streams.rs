//! Tests for the Streams contract: names, profiles and posts. Every call goes
//! through `Streams::dispatch`, so the call-data layout is tested too.

use qwill_contracts::{
    stream_method as method, Address, Error, Event, Reader, State, Streams, Writer,
};

const GAS: u64 = 1_000_000;
const MINA: Address = Address::from_byte(0xA1);
const RUE: Address = Address::from_byte(0xB0);

fn deployed() -> State {
    let mut state = State::default();
    state
        .call(MINA, 0, GAS, |ctx| {
            Streams::dispatch(ctx, &[method::DEPLOY])
        })
        .result
        .unwrap();
    state
}

fn run(state: &mut State, who: Address, input: &[u8]) -> qwill_contracts::Outcome<Vec<u8>> {
    state.call(who, 9, GAS, |ctx| Streams::dispatch(ctx, input))
}

fn claim(name: &str) -> Vec<u8> {
    Writer::new()
        .byte(method::CLAIM_NAME)
        .bytes(name.as_bytes())
        .finish()
}

fn post(text: &str, reply_to: u64) -> Vec<u8> {
    Writer::new()
        .byte(method::POST)
        .bytes(text.as_bytes())
        .number(reply_to)
        .bytes(b"")
        .finish()
}

fn id_of(out: &[u8]) -> u64 {
    Reader::new(out).number().unwrap()
}

#[test]
fn a_name_is_taken_once_and_kept_for_good() {
    let mut state = deployed();
    let first = run(&mut state, MINA, &claim("mina"));
    first.result.expect("free");
    assert_eq!(first.events, vec![Event::NameClaimed { owner: MINA }]);
    assert_eq!(
        run(&mut state, RUE, &claim("mina")).result,
        Err(Error::NameTaken)
    );
    assert_eq!(
        run(&mut state, MINA, &claim("other")).result,
        Err(Error::AlreadyNamed)
    );

    let name = run(
        &mut state,
        RUE,
        &Writer::new().byte(method::NAME_OF).address(MINA).finish(),
    );
    assert_eq!(name.result.unwrap(), b"mina");
    let owner = run(
        &mut state,
        RUE,
        &Writer::new().byte(method::OWNER_OF).bytes(b"mina").finish(),
    );
    let out = owner.result.unwrap();
    assert_eq!(out[0], 1);
    assert_eq!(Address::from_slice(&out[1..]).unwrap(), MINA);
    let nobody = run(
        &mut state,
        RUE,
        &Writer::new().byte(method::OWNER_OF).bytes(b"zed").finish(),
    );
    assert_eq!(nobody.result.unwrap(), vec![0]);
}

#[test]
fn names_follow_the_rules() {
    let mut state = deployed();
    for bad in [
        "ab",
        "Mina",
        "1mina",
        "mi na",
        "mina!",
        "_mina",
        &"a".repeat(21),
        "méa",
    ] {
        assert_eq!(
            run(&mut state, MINA, &claim(bad)).result,
            Err(Error::BadInput),
            "{bad}"
        );
    }
    run(&mut state, MINA, &claim("m_1x"))
        .result
        .expect("letters, digits and _");
}

#[test]
fn shorter_names_cost_more() {
    let gas = |name: &str| {
        let mut state = deployed();
        let outcome = run(&mut state, MINA, &claim(name));
        outcome.result.expect("claims");
        outcome.gas_used
    };
    let (three, four, five, long) = (gas("abc"), gas("abcd"), gas("abcde"), gas("abcdefgh"));
    assert!(
        three > four && four > five && five > long,
        "{three} {four} {five} {long}"
    );
    assert!(three < GAS, "even a 3-letter name fits in one transaction");
}

#[test]
fn a_profile_reads_back_and_can_change() {
    let mut state = deployed();
    let set = |display: &str, bio: &str| {
        Writer::new()
            .byte(method::SET_PROFILE)
            .bytes(display.as_bytes())
            .bytes(bio.as_bytes())
            .bytes(b"https://example.org")
            .bytes(b"")
            .finish()
    };
    let read = |state: &mut State| {
        let out = run(
            state,
            RUE,
            &Writer::new().byte(method::PROFILE).address(MINA).finish(),
        )
        .result
        .unwrap();
        let mut r = Reader::new(&out);
        (r.bytes().unwrap().to_vec(), r.bytes().unwrap().to_vec())
    };
    assert_eq!(read(&mut state), (vec![], vec![]), "nothing yet");
    let long_bio = "a person who codes. ".repeat(13);
    run(&mut state, MINA, &set("Mina ☾", &long_bio))
        .result
        .unwrap();
    assert_eq!(
        read(&mut state),
        ("Mina ☾".as_bytes().to_vec(), long_bio.as_bytes().to_vec())
    );
    let before = state.len();
    run(&mut state, MINA, &set("Mina", "short now"))
        .result
        .unwrap();
    assert_eq!(read(&mut state), (b"Mina".to_vec(), b"short now".to_vec()));
    assert!(state.len() < before, "a shorter profile frees pieces");
    let too_long = set("x", &"b".repeat(281));
    assert_eq!(
        run(&mut state, MINA, &too_long).result,
        Err(Error::BadInput)
    );
}

#[test]
fn posts_replies_and_likes() {
    let mut state = deployed();
    let first = run(&mut state, MINA, &post("hello there", 0));
    assert_eq!(
        first.events,
        vec![Event::Posted {
            id: 1,
            author: MINA,
            reply_to: 0
        }]
    );
    assert_eq!(id_of(&first.result.unwrap()), 1);
    let long = "☾".repeat(166); // 498 bytes
    assert_eq!(
        id_of(&run(&mut state, MINA, &post(&long, 0)).result.unwrap()),
        2
    );
    let reply = id_of(&run(&mut state, RUE, &post("and to you", 1)).result.unwrap());
    assert_eq!(reply, 3);

    for who in [RUE, RUE, MINA] {
        run(
            &mut state,
            who,
            &Writer::new().byte(method::LIKE).number(1).finish(),
        )
        .result
        .unwrap();
    }
    let get = |state: &mut State, id: u64| {
        let out = run(
            state,
            RUE,
            &Writer::new().byte(method::GET_POST).number(id).finish(),
        )
        .result
        .unwrap();
        let mut r = Reader::new(&out);
        let author = r.address().unwrap();
        let (slot, reply_to, likes, replies) = (
            r.number().unwrap(),
            r.number().unwrap(),
            r.number().unwrap(),
            r.number().unwrap(),
        );
        (
            author,
            slot,
            reply_to,
            likes,
            replies,
            r.bytes().unwrap().to_vec(),
        )
    };
    assert_eq!(
        get(&mut state, 1),
        (MINA, 9, 0, 2, 1, b"hello there".to_vec()),
        "a double like counts once"
    );
    assert_eq!(get(&mut state, 2).5, long.as_bytes());
    assert_eq!(get(&mut state, 3).2, 1);
    run(
        &mut state,
        RUE,
        &Writer::new().byte(method::UNLIKE).number(1).finish(),
    )
    .result
    .unwrap();
    assert_eq!(get(&mut state, 1).3, 1);
    let liked = |state: &mut State, who| {
        run(
            state,
            MINA,
            &Writer::new()
                .byte(method::LIKED)
                .number(1)
                .address(who)
                .finish(),
        )
        .result
        .unwrap()
    };
    assert_eq!(liked(&mut state, MINA), vec![1]);
    assert_eq!(liked(&mut state, RUE), vec![0]);

    // Mina's posts, newest first; the thread under post 1, oldest first.
    let mine = run(
        &mut state,
        RUE,
        &Writer::new()
            .byte(method::AUTHOR_POSTS)
            .address(MINA)
            .number(0)
            .number(10)
            .finish(),
    )
    .result
    .unwrap();
    let mut r = Reader::new(&mine);
    assert_eq!(
        (
            r.number().unwrap(),
            r.number().unwrap(),
            r.number().unwrap()
        ),
        (2, 2, 1)
    );
    let thread = run(
        &mut state,
        RUE,
        &Writer::new()
            .byte(method::REPLIES)
            .number(1)
            .number(0)
            .number(10)
            .finish(),
    )
    .result
    .unwrap();
    let mut r = Reader::new(&thread);
    assert_eq!((r.number().unwrap(), r.number().unwrap()), (1, 3));
}

#[test]
fn bad_posts_are_refused() {
    let mut state = deployed();
    assert_eq!(
        run(&mut state, MINA, &post("", 0)).result,
        Err(Error::BadInput),
        "empty"
    );
    assert_eq!(
        run(&mut state, MINA, &post(&"x".repeat(501), 0)).result,
        Err(Error::BadInput)
    );
    assert_eq!(
        run(&mut state, MINA, &post("hi", 7)).result,
        Err(Error::NoSuchPost)
    );
    let like = Writer::new().byte(method::LIKE).number(4).finish();
    assert_eq!(run(&mut state, MINA, &like).result, Err(Error::NoSuchPost));
    let count = run(&mut state, MINA, &[method::POST_COUNT]).result.unwrap();
    assert_eq!(id_of(&count), 0, "failed posts leave nothing behind");
    assert_eq!(run(&mut state, MINA, &[99]).result, Err(Error::BadInput));
}
