//! `qwill devnet --serve`, end to end: start the real binary, talk to it over
//! TCP like a browser would, and check what comes back. If one of these
//! fails, run `qwill devnet --serve` and open the printed address.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A running node. Dropping it stops the process.
struct Node {
    child: Child,
    port: u16,
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(extra: &[&str]) -> Node {
    let mut child = Command::new(env!("CARGO_BIN_EXE_qwill"))
        .args([
            "devnet", "--serve", "--port", "0", "--steady", "--pace", "40",
        ])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("qwill starts");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    let port = loop {
        let line = lines
            .next()
            .expect("the node printed its address")
            .expect("readable line");
        if let Some(rest) = line.strip_prefix("qwill devnet: open http://127.0.0.1:") {
            break rest.trim().parse().expect("a port number");
        }
    };
    // Keep reading so the node never blocks on a full pipe.
    std::thread::spawn(move || for _ in lines {});
    Node { child, port }
}

/// One request, one response: `(status, body)`.
fn call(node: &Node, method: &str, target: &str, headers: &[(&str, &str)]) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let mut request = format!("{method} {target} HTTP/1.1\r\n");
    if !headers.iter().any(|(name, _)| *name == "Host") {
        request.push_str(&format!("Host: 127.0.0.1:{}\r\n", node.port));
    }
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).expect("writes");
    let mut text = String::new();
    stream.read_to_string(&mut text).expect("reads");
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("a status code");
    let body = text
        .split_once("\r\n\r\n")
        .map_or("", |(_, b)| b)
        .to_string();
    (status, body)
}

fn get(node: &Node, target: &str) -> (u16, String) {
    call(node, "GET", target, &[])
}

fn post(node: &Node, target: &str) -> (u16, String) {
    call(node, "POST", target, &[])
}

/// Waits until `check` is true of the state, or fails after half a minute.
fn wait_for(node: &Node, what: &str, check: impl Fn(&str) -> bool) -> String {
    for _ in 0..600 {
        let (_, state) = get(node, "/api/state");
        if check(&state) {
            return state;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("gave up waiting for {what}");
}

#[test]
fn the_page_and_the_state_are_served() {
    let node = start(&[]);
    let (status, page) = get(&node, "/");
    assert_eq!(status, 200);
    assert!(page.contains("<html"), "{page}");
    let (status, state) = get(&node, "/api/state");
    assert_eq!(status, 200);
    for needle in [
        "\"validators\":[",
        "\"alice\"",
        "\"epoch\":{",
        "\"symbol\":\"QWL\"",
        "\"decimals\":6",
        "\"network\":\"testnet\"",
        "\"upcoming\":[",
    ] {
        assert!(state.contains(needle), "missing {needle}");
    }
    let (status, runtime) = get(&node, "/api/runtime");
    assert_eq!(status, 200);
    for needle in ["\"version\":1", "\"open\":null", "\"history\":[]"] {
        assert!(runtime.contains(needle), "missing {needle} in {runtime}");
    }
}

#[test]
fn the_chain_keeps_playing_slots() {
    let node = start(&[]);
    wait_for(&node, "ten slots", |s| {
        s.contains("\"played\":1") && !s.contains("\"played\":1,")
    });
    let state = wait_for(&node, "finalized slots", |s| {
        s.contains("\"result\":\"final\"")
    });
    assert!(state.contains("\"issued\":\""), "{state}");
}

/// The value of `key` in the first object that follows `"name":"<name>"`.
fn field(state: &str, name: &str, key: &str) -> String {
    let at = state
        .find(&format!("\"name\":\"{name}\""))
        .unwrap_or_else(|| panic!("no account {name}"));
    let rest = &state[at..];
    let needle = format!("\"{key}\":\"");
    let from = rest.find(&needle).unwrap_or_else(|| panic!("no {key}")) + needle.len();
    rest[from..].split('"').next().unwrap_or("").to_string()
}

#[test]
fn a_wallet_can_be_made_funded_and_can_send() {
    let node = start(&[]);
    let (status, body) = post(&node, "/api/wallet?name=Mina");
    assert_eq!(status, 200, "{body}");
    // The testnet faucet has its own stock: it pays at once, no rewards needed.
    let (status, body) = post(&node, "/api/faucet?to=mina");
    assert_eq!(status, 200, "{body}");
    let state = wait_for(&node, "the faucet payment", |s| {
        s.contains("\"name\":\"mina\",\"kind\":\"wallet\"")
            && field(s, "mina", "coins") == "300000000"
    });
    assert_eq!(field(&state, "mina", "coins"), "300000000"); // 300 QWL

    // Tapping again straight away is refused and says when it will work.
    let (status, body) = post(&node, "/api/faucet?to=mina");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("can again at slot"), "{body}");

    let (status, body) = post(&node, "/api/send?from=mina&to=bob&amount=30");
    assert_eq!(status, 200, "{body}");
    // Amounts have up to six decimals.
    let (status, body) = post(&node, "/api/send?from=mina&to=bob&amount=0.25");
    assert_eq!(status, 200, "{body}");
    // 300 - 30 - 0.25 sent, and two base fees of 0.001.
    wait_for(&node, "the transfers", |s| {
        field(s, "mina", "coins") == "269748000"
    });
}

#[test]
fn a_wallet_with_no_coins_cannot_send() {
    let node = start(&[]);
    post(&node, "/api/wallet?name=mina");
    let (status, body) = post(&node, "/api/send?from=mina&to=bob&amount=1");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("fee"), "{body}");
}

#[test]
fn the_mainnet_rehearsal_has_the_full_supply_and_no_faucet() {
    let node = start(&["--network", "mainnet"]);
    let (_, state) = get(&node, "/api/state");
    assert!(state.contains("\"network\":\"mainnet\""), "{state}");
    // 100,000,000 QWL (six decimals) at genesis, plus whatever rewards the
    // slots played so far created (0.006 QWL per seat per slot).
    let issued: u128 = state
        .split("\"issued\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .and_then(|n| n.parse().ok())
        .expect("issued");
    assert!(
        (100_000_000_000_000..100_000_100_000_000).contains(&issued),
        "{issued}"
    );
    post(&node, "/api/wallet?name=mina");
    let (status, body) = post(&node, "/api/faucet?to=mina");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("no faucet"), "{body}");
    // The allocation wallets belong to the chain: nobody sends from them by hand.
    let (status, body) = post(&node, "/api/send?from=treasury&to=bob&amount=1");
    assert_eq!(status, 400, "{body}");
}

#[test]
fn mistakes_are_explained_not_crashed_on() {
    let node = start(&[]);
    for (target, fragment) in [
        ("/api/send?from=nobody&to=bob&amount=1", "not an account"),
        (
            "/api/send?from=alice&to=bob&amount=1.0000001",
            "decimal places",
        ),
        ("/api/send?from=alice&to=bob", "missing `amount`"),
        ("/api/send?from=alice&to=0x12&amount=1", "40 hex digits"),
        ("/api/wallet?name=has%20space", "not usable"),
        ("/api/rotate?validator=nobody", "validator"),
    ] {
        let (status, body) = post(&node, target);
        assert_eq!(status, 400, "{target}: {body}");
        assert!(body.contains(fragment), "{target}: {body}");
    }
    assert_eq!(post(&node, "/api/nothing").0, 404);
    assert_eq!(get(&node, "/nothing").0, 404);
}

#[test]
fn a_vote_key_can_be_rotated_on_demand() {
    let node = start(&[]);
    wait_for(&node, "a slot", |s| s.contains("\"result\":\"final\""));
    let (status, body) = post(&node, "/api/rotate?validator=alice");
    assert_eq!(status, 200, "{body}");
    let (status, body) = post(&node, "/api/rotate?validator=alice");
    assert_eq!(status, 400, "a second rotation should be refused: {body}");
    wait_for(&node, "the announcement", |s| {
        s.contains("announced a new vote key")
    });
}

#[test]
fn pausing_stops_the_clock_and_stepping_moves_it() {
    let node = start(&[]);
    assert_eq!(post(&node, "/api/control?action=pause").0, 200);
    let first = wait_for(&node, "pause", |s| s.contains("\"paused\":true"));
    std::thread::sleep(Duration::from_millis(300));
    let (_, later) = get(&node, "/api/state");
    let slot = |s: &str| {
        let rest = s.split("\"slot\":").nth(1).expect("a slot");
        rest.split(',').next().unwrap_or("").to_string()
    };
    assert_eq!(slot(&first), slot(&later), "the chain moved while paused");
    assert_eq!(post(&node, "/api/control?action=step").0, 200);
    let (_, after) = get(&node, "/api/state");
    assert_ne!(slot(&later), slot(&after), "stepping should play a slot");
}

#[test]
fn other_sites_and_other_hosts_are_refused() {
    let node = start(&[]);
    let (status, _) = call(&node, "GET", "/api/state", &[("Host", "evil.example")]);
    assert_eq!(status, 403);
    let (status, _) = call(
        &node,
        "POST",
        "/api/control?action=pause",
        &[("Origin", "http://evil.example")],
    );
    assert_eq!(status, 403);
    // The same call from the node's own page is fine.
    let own = format!("http://127.0.0.1:{}", node.port);
    let (status, _) = call(
        &node,
        "POST",
        "/api/control?action=resume",
        &[("Origin", own.as_str())],
    );
    assert_eq!(status, 200);
}

#[test]
fn the_event_stream_pings_when_slots_play() {
    let node = start(&[]);
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    write!(
        stream,
        "GET /api/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        node.port
    )
    .expect("writes");
    let mut reader = BufReader::new(stream);
    let mut ticks = 0;
    let mut line = String::new();
    while ticks < 3 {
        line.clear();
        assert!(
            reader.read_line(&mut line).expect("reads") > 0,
            "stream ended"
        );
        if line.starts_with("event: tick") {
            ticks += 1;
        }
    }
}

#[test]
fn a_wallet_can_take_a_seat_and_give_it_up() {
    // The real unbonding is 3 days; `--unbond-epochs 0` lets the test see it end.
    // An epoch is 2,664 slots and seats only change at the start of an epoch, so the node
    // plays as fast as it can (about 4 ms a slot) to get there in seconds.
    let node = start(&["--unbond-epochs", "0", "--pace", "1"]);
    post(&node, "/api/wallet?name=mina");

    // A seat costs 200 QWL (`SEAT_BOND`) and one faucet tap gives 300.
    let (status, body) = post(&node, "/api/faucet?to=mina");
    assert_eq!(status, 200, "{body}");
    wait_for(&node, "the faucet payment", |s| {
        field(s, "mina", "coins") == "300000000"
    });

    let (status, body) = post(&node, "/api/join?name=mina");
    assert_eq!(status, 200, "{body}");
    // Once the chain accepts it, the wallet is a validator holding the bond.
    let state = wait_for(&node, "the seat", |s| {
        s.contains("\"name\":\"mina\",\"kind\":\"validator\"")
    });
    assert!(state.contains("\"status\":\"seated\""), "{state}");
    assert!(
        state.contains("\"seats\":{\"bond\":\"200000000\""),
        "{state}"
    );

    // Asking again, or asking for a seat nobody can hold, is explained.
    for (target, fragment) in [
        ("/api/join?name=mina", "already holds a seat"),
        ("/api/join?name=nobody", "account name"),
        ("/api/leave?name=nobody", "account name"),
    ] {
        let (status, body) = post(&node, target);
        assert_eq!(status, 400, "{target}: {body}");
        assert!(body.contains(fragment), "{target}: {body}");
    }

    let (status, body) = post(&node, "/api/leave?name=mina");
    assert_eq!(status, 200, "{body}");
    // At the start of the next epoch the seat closes and the bond is back in the balance.
    // (The `leaving` state in between can be over in a blink, so it is not
    // waited for: the slot history keeps the leave and the release.)
    // The slot history keeps only the last few hundred slots and an epoch is
    // thousands, so the leave line is caught as soon as it appears.
    wait_for(&node, "the leave to land", |s| {
        s.contains("will leave the validator set at the start of the next epoch")
    });
    let state = wait_for(&node, "the seat to close", |s| {
        s.contains("\"status\":\"left\"")
    });
    assert!(
        state.contains("\"released\":[{\"who\":\"mina\",\"amount\":\"200000000\"}]"),
        "{state}"
    );
}

/// The first `"key":"value"` string in `text`.
fn first(text: &str, key: &str) -> String {
    let needle = format!("\"{key}\":\"");
    let from = text
        .find(&needle)
        .unwrap_or_else(|| panic!("no {key} in {text}"))
        + needle.len();
    text[from..].split('"').next().unwrap_or("").to_string()
}

#[test]
fn the_explorer_finds_blocks_transactions_and_accounts() {
    let node = start(&[]);
    post(&node, "/api/wallet?name=mina");
    post(&node, "/api/faucet?to=mina");
    let state = wait_for(&node, "twenty slots", |s| {
        s.contains("\"stats\":{\"slot\":2") || s.contains("\"stats\":{\"slot\":3")
    });

    // The stats are in the state every page already reads.
    for needle in [
        "\"observed_slot_ms\":",
        "\"finality_permille\":",
        "\"txs_per_block_x100\":",
        "\"participation_permille\":",
        "\"txs_total\":",
    ] {
        assert!(state.contains(needle), "missing {needle}");
    }

    // Blocks, newest first, and one of them in full.
    let (status, blocks) = get(&node, "/api/explorer/blocks?limit=5");
    assert_eq!(status, 200, "{blocks}");
    assert!(blocks.contains("\"blocks\":[{"), "{blocks}");
    let slot = blocks
        .split("\"slot\":")
        .nth(1)
        .and_then(|rest| rest.split([',', '}']).next())
        .expect("a slot")
        .to_string();
    let (status, block) = get(&node, &format!("/api/explorer/block?slot={slot}"));
    assert_eq!(status, 200, "{block}");
    for needle in ["\"txs_list\":[", "\"voters_list\":[", "\"rewards\":["] {
        assert!(block.contains(needle), "{needle} missing in {block}");
    }
    // The same block by its hash.
    let hash = first(&block, "hash");
    let (status, again) = get(&node, &format!("/api/explorer/block?hash={hash}"));
    assert_eq!(status, 200, "{again}");

    // A transaction, found in the list and then by id.
    let (status, txs) = get(&node, "/api/explorer/txs?limit=5");
    assert_eq!(status, 200, "{txs}");
    let id = first(&txs, "id");
    let (status, one) = get(&node, &format!("/api/explorer/tx?id={id}"));
    assert_eq!(status, 200, "{one}");
    assert!(one.contains(&id), "{one}");

    // An account by name has its balance and its history; the faucet's
    // payment to mina is in hers.
    wait_for(&node, "the faucet payment", |s| {
        field(s, "mina", "coins") == "300000000"
    });
    let (status, mina) = get(&node, "/api/explorer/address?address=mina");
    assert_eq!(status, 200, "{mina}");
    assert!(mina.contains("\"kind\":\"wallet\""), "{mina}");
    assert!(mina.contains("\"tx_count\":1"), "{mina}");
    assert!(mina.contains("\"balance\":\"300000000\""), "{mina}");
    let (_, alice) = get(&node, "/api/explorer/address?address=alice");
    assert!(alice.contains("\"kind\":\"validator\""), "{alice}");
    assert!(alice.contains("\"utility\":{"), "{alice}");

    // The biggest holders.
    let (status, holders) = get(&node, "/api/explorer/holders?limit=3");
    assert_eq!(status, 200, "{holders}");
    assert!(holders.contains("\"top\":[{"), "{holders}");

    // What the search box understands.
    for (q, kind) in [
        (slot.as_str(), "block"),
        ("mina", "address"),
        (id.as_str(), "tx"),
        (hash.as_str(), "block"),
    ] {
        let (status, found) = get(&node, &format!("/api/explorer/search?q={q}"));
        assert_eq!(status, 200, "{q}: {found}");
        assert!(
            found.contains(&format!("\"kind\":\"{kind}\"")),
            "{q}: {found}"
        );
    }
    for (target, fragment) in [
        ("/api/explorer/search?q=zzz", "nothing matches"),
        ("/api/explorer/search?q=99999999", "no block at slot"),
        ("/api/explorer/block?slot=abc", "not valid"),
        ("/api/explorer/tx?id=0x12", "not valid"),
        (
            "/api/explorer/address?address=nobody",
            "not an account name",
        ),
        ("/api/explorer/blocks?limit=3&before=x", "not valid"),
    ] {
        let (status, body) = get(&node, target);
        assert_eq!(status, 400, "{target}: {body}");
        assert!(body.contains(fragment), "{target}: {body}");
    }
}

/// Like `call`, with a body, and the response's headers too:
/// `(status, headers, body)`.
fn raw(
    node: &Node,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let mut request = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n",
        node.port,
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).expect("writes");
    let mut text = String::new();
    stream.read_to_string(&mut text).expect("reads");
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("a status code");
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    (status, head.to_string(), body.to_string())
}

/// A form body: `name=…&html=…`, escaped the way a browser does.
fn form(fields: &[(&str, &str)]) -> String {
    let escape = |text: &str| {
        text.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                b' ' => "+".to_string(),
                other => format!("%{other:02X}"),
            })
            .collect::<String>()
    };
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", escape(k), escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[test]
fn a_space_is_made_served_sandboxed_and_can_save_values() {
    let node = start(&[]);
    let page = form(&[
        ("name", "Rooftop garden"),
        (
            "html",
            "<html><head></head><body><h1>Hi & welcome</h1></body></html>",
        ),
        ("js", "document.title = 'garden';"),
        ("css", "h1 { color: plum }"),
    ]);

    // The quote is a dry run: exact gas, and nothing is queued.
    let (status, _, quote) = raw(&node, "POST", "/api/space/quote?from=alice", &[], &page);
    assert_eq!(status, 200, "{quote}");
    assert!(quote.contains("\"gas\":"), "{quote}");

    // The chain's own accounts cannot make one.
    let (status, _, refused) = raw(&node, "POST", "/api/space/create?from=faucet", &[], &page);
    assert_eq!(status, 400, "{refused}");
    assert!(refused.contains("belongs to the chain"), "{refused}");

    let (status, _, made) = raw(&node, "POST", "/api/space/create?from=alice", &[], &page);
    assert_eq!(status, 200, "{made}");
    assert!(made.contains("\"expected_id\":1"), "{made}");

    // It exists once the next block lands.
    let mut listed = String::new();
    for _ in 0..200 {
        listed = get(&node, "/api/spaces").1;
        if listed.contains("\"id\":1") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(listed.contains("\"name\":\"Rooftop garden\""), "{listed}");
    assert!(listed.contains("\"count\":1"), "{listed}");

    // The page: its own HTML, with the SDK, style and script linked in, and a
    // sandbox policy that keeps it away from everything else.
    let (status, head, html) = raw(&node, "GET", "/spaces/1/", &[], "");
    assert_eq!(status, 200, "{html}");
    assert!(html.contains("<h1>Hi & welcome</h1>"), "{html}");
    assert!(html.contains("/spaces-sdk.js"), "{html}");
    assert!(html.contains("href=\"style.css\""), "{html}");
    assert!(html.contains("src=\"app.js\""), "{html}");
    assert!(
        head.contains("Content-Security-Policy: sandbox allow-scripts"),
        "{head}"
    );
    assert!(!head.contains("allow-same-origin"), "{head}");
    assert!(
        head.contains(&format!(
            "connect-src http://127.0.0.1:{}/spaces/1/api/;",
            node.port
        )),
        "{head}"
    );
    assert_eq!(
        get(&node, "/spaces/1/app.js").1,
        "document.title = 'garden';"
    );
    assert_eq!(get(&node, "/spaces/1/style.css").1, "h1 { color: plum }");
    let (status, head, _) = raw(&node, "GET", "/spaces/1", &[], "");
    assert_eq!(status, 301);
    assert!(head.contains("Location: /spaces/1/"), "{head}");

    // A sandboxed page sends `Origin: null`. It may read its own space...
    let null = [("Origin", "null")];
    let (status, head, info) = raw(&node, "GET", "/spaces/1/api/info", &null, "");
    assert_eq!(status, 200, "{info}");
    assert!(head.contains("Access-Control-Allow-Origin: *"), "{head}");
    assert!(info.contains("\"name\":\"Rooftop garden\""), "{info}");
    let (status, _, blocks) = raw(
        &node,
        "GET",
        "/spaces/1/api/explorer/blocks?limit=2",
        &null,
        "",
    );
    assert_eq!(status, 200, "{blocks}");
    assert!(blocks.contains("\"blocks\":["), "{blocks}");
    // ...and nothing else: no writes, no node state.
    for (method, target) in [
        ("POST", "/api/send?from=alice&to=bob&amount=1"),
        ("POST", "/api/space/set?from=alice&id=1&key=k&value=v"),
        ("GET", "/api/state"),
        ("POST", "/spaces/1/api/info"),
    ] {
        let (status, _, body) = raw(&node, method, target, &null, "");
        assert_eq!(status, 403, "{method} {target}: {body}");
    }

    // Saving a value (the front end does this after the visitor approves).
    let (status, _, saved) = raw(
        &node,
        "POST",
        "/api/space/set?from=bob&id=1&key=note&value=hello+there",
        &[],
        "",
    );
    assert_eq!(status, 200, "{saved}");
    let mut read = String::new();
    for _ in 0..200 {
        read = get(&node, "/spaces/1/api/kv?key=note&who=bob").1;
        if read.contains("\"exists\":true") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(read.contains("\"value\":\"hello there\""), "{read}");
    // Alice's shelf is her own: bob's note is not on it.
    let (_, alices) = get(&node, "/spaces/1/api/kv?key=note");
    assert!(alices.contains("\"exists\":false"), "{alices}");

    // Only the owner may change it (the dry run says so before anything is sent).
    let (status, _, theft) = raw(&node, "POST", "/api/space/update?from=bob&id=1", &[], &page);
    assert_eq!(status, 400, "{theft}");
    assert!(theft.contains("only the owner"), "{theft}");

    // Mistakes are explained.
    let too_big = form(&[("name", "big"), ("html", &"a".repeat(140_000))]);
    for (target, body, fragment) in [
        (
            "/api/space/create?from=alice",
            too_big.as_str(),
            "at most 128 KB",
        ),
        (
            "/api/space/create?from=alice",
            "name=x&html=",
            "add some HTML",
        ),
        (
            "/api/space/create?from=alice",
            "html=%3Cp%3E",
            "give the space a name",
        ),
        (
            "/api/space/set?from=bob&id=9&key=k&value=v",
            "",
            "no such space",
        ),
    ] {
        let (status, _, body) = raw(&node, "POST", target, &[], body);
        assert_eq!(status, 400, "{target}: {body}");
        assert!(body.contains(fragment), "{target}: {body}");
    }
    assert_eq!(get(&node, "/spaces/9/").0, 404);
    assert_eq!(get(&node, "/spaces/abc/").0, 404);
    assert_eq!(get(&node, "/spaces/1/nope").0, 404);
}

#[test]
fn a_node_with_a_data_directory_picks_up_where_it_left_off() {
    let dir = std::env::temp_dir().join(format!("qwill-serve-data-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.to_str().expect("a path");

    let node = start(&["--data", data]);
    post(&node, "/api/wallet?name=mina");
    post(&node, "/api/faucet?to=mina");
    let page = form(&[("name", "kept"), ("html", "<p>still here</p>")]);
    let (status, _, made) = raw(&node, "POST", "/api/space/create?from=alice", &[], &page);
    assert_eq!(status, 200, "{made}");
    let before = wait_for(&node, "the faucet payment", |s| {
        field(s, "mina", "coins") == "300000000"
    });
    let slot_before: u64 = before
        .split("\"slot\":")
        .nth(1)
        .and_then(|rest| rest.split([',', '}']).next())
        .and_then(|n| n.parse().ok())
        .expect("a slot");
    drop(node);

    let node = start(&["--data", data]);
    let (_, state) = get(&node, "/api/state");
    assert_eq!(
        field(&state, "mina", "coins"),
        "300000000",
        "the wallet and its coins are back"
    );
    let slot_after: u64 = state
        .split("\"slot\":")
        .nth(1)
        .and_then(|rest| rest.split([',', '}']).next())
        .and_then(|n| n.parse().ok())
        .expect("a slot");
    assert!(
        slot_after >= slot_before,
        "the chain went on from slot {slot_before}, not from 0 ({slot_after})"
    );
    let (status, html) = get(&node, "/spaces/1/");
    assert_eq!(status, 200);
    assert!(html.contains("still here"), "{html}");
    drop(node);
    std::fs::remove_dir_all(&dir).expect("cleans up");
}

#[test]
fn the_explorer_keeps_every_block_and_id_across_a_restart() {
    let dir = std::env::temp_dir().join(format!("qwill-serve-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.to_str().expect("a path");

    let node = start(&["--data", data]);
    post(&node, "/api/wallet?name=mina");
    post(&node, "/api/faucet?to=mina");
    wait_for(&node, "the faucet payment", |s| {
        field(s, "mina", "coins") == "300000000"
    });
    // The faucet's payment is signed by the node itself: the id that used to
    // change on every restart (QW-34).
    let (_, account) = get(&node, "/api/explorer/address?address=mina");
    let paid = first(&account, "id");
    // The first final block (a slot can be skipped).
    let (_, listed) = get(&node, "/api/explorer/blocks?limit=100");
    let oldest = listed
        .rsplit("\"slot\":")
        .next()
        .and_then(|rest| rest.split([',', '}']).next())
        .expect("a block")
        .to_string();
    let (_, block) = get(&node, &format!("/api/explorer/block?slot={oldest}"));
    let hash = first(&block, "hash");
    assert!(
        block.contains("\"time_ms\":"),
        "blocks carry their time: {block}"
    );
    drop(node);
    assert!(
        dir.join("explorer.db").exists(),
        "the index is a file next to the journal"
    );

    let node = start(&["--data", data]);
    let (status, found) = get(&node, &format!("/api/explorer/tx?id={paid}"));
    assert_eq!(
        status, 200,
        "the faucet payment is still found by its id: {found}"
    );
    let (_, again) = get(&node, &format!("/api/explorer/block?slot={oldest}"));
    assert_eq!(
        first(&again, "hash"),
        hash,
        "block {oldest} has the same id"
    );
    let (_, relisted) = get(&node, "/api/explorer/blocks?limit=100");
    let slots = |list: &str| -> Vec<String> {
        list.split("\"slot\":")
            .skip(1)
            .filter_map(|rest| rest.split([',', '}']).next().map(str::to_string))
            .collect()
    };
    for slot in slots(&listed) {
        assert!(
            slots(&relisted).contains(&slot),
            "slot {slot} is still listed"
        );
    }
    drop(node);
    std::fs::remove_dir_all(&dir).expect("cleans up");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_explorer_follows_tokens_validators_and_epochs() {
    use qwill_contracts::{method as token, tokens_method, Writer};
    let node = start(&[]);
    let factory = qwill_chain::tokens_address().to_string();

    // Alice makes a token through the factory, then sends some to bob.
    let create = Writer::new()
        .byte(tokens_method::CREATE)
        .bytes(b"Moon Coin")
        .bytes(b"MOON")
        .byte(6)
        .amount(1_000_000)
        .finish();
    let (status, _, sent) = raw(
        &node,
        "POST",
        &format!("/api/contract/send?address={factory}&from=alice"),
        &[],
        &form(&[("input", &hex(&create))]),
    );
    assert_eq!(status, 200, "{sent}");
    let listed = wait_for(&node, "the token to be indexed", |_| {
        get(&node, "/api/explorer/tokens")
            .1
            .contains("\"symbol\":\"MOON\"")
    });
    let _ = listed;
    let (_, tokens) = get(&node, "/api/explorer/tokens");
    let moon = first(&tokens, "address");

    // The factory call's frames: the call, the create it made, and the new
    // token's setup call inside that.
    let (_, made) = get(&node, &format!("/api/explorer/token?address={moon}"));
    let create_tx = first(&made, "tx");
    let (_, tx) = get(&node, &format!("/api/explorer/tx?id={create_tx}"));
    assert!(tx.contains("\"depth\":0,\"kind\":\"call\""), "{tx}");
    assert!(tx.contains("\"depth\":1,\"kind\":\"create\""), "{tx}");
    assert!(tx.contains("\"depth\":2,\"kind\":\"call\""), "{tx}");
    for event in ["RoleGranted", "Transfer"] {
        assert!(tx.contains(&format!("\"name\":\"{event}\"")), "{tx}");
    }
    let (_, internal) = get(&node, &format!("/api/explorer/internal?address={moon}"));
    assert!(
        internal.contains(&format!("\"tx\":\"{create_tx}\"")),
        "{internal}"
    );
    let (_, page) = get(&node, &format!("/api/explorer/address?address={moon}"));
    assert!(page.contains("\"internal_count\":2"), "{page}");
    // A token runs code built into the node: no source to publish for it.
    let (status, source) = get(&node, &format!("/api/explorer/source?address={moon}"));
    assert_eq!(status, 200, "{source}");
    assert!(source.contains("\"program\":false"), "{source}");
    assert!(source.contains("\"count\":0"), "{source}");
    assert!(tokens.contains("\"name\":\"Moon Coin\""), "{tokens}");
    assert!(tokens.contains("\"decimals\":6"), "{tokens}");

    let (_, bob_page) = get(&node, "/api/explorer/address?address=bob");
    let bob = first(&bob_page, "address");
    let send = Writer::new()
        .byte(token::TRANSFER)
        .address(qwill_contracts::Address::from_slice(&decode(&bob[2..])).unwrap())
        .amount(250)
        .finish();
    let (status, _, sent) = raw(
        &node,
        "POST",
        &format!("/api/contract/send?address={moon}&from=alice"),
        &[],
        &form(&[("input", &hex(&send))]),
    );
    assert_eq!(status, 200, "{sent}");
    let token = wait_for(&node, "two holders", |_| {
        get(&node, &format!("/api/explorer/token?address={moon}"))
            .1
            .contains("\"holders\":2")
    });
    let _ = token;
    let (_, token) = get(&node, &format!("/api/explorer/token?address={moon}"));
    assert!(token.contains("\"supply\":\"1000000\""), "{token}");
    assert!(token.contains("\"balance\":\"999750\""), "{token}");
    assert!(token.contains("\"balance\":\"250\""), "{token}");

    // Bob's page lists the holding; the symbol finds the token.
    let (_, page) = get(&node, "/api/explorer/address?address=bob");
    assert!(page.contains("\"symbol\":\"MOON\""), "{page}");
    assert!(page.contains("\"token_transfer_count\":1"), "{page}");
    let (status, found) = get(&node, "/api/explorer/search?q=moon");
    assert_eq!(status, 200, "{found}");
    assert!(found.contains("\"kind\":\"token\""), "{found}");
    let (_, moves) = get(&node, "/api/explorer/token_transfers?address=bob");
    assert!(moves.contains("\"amount\":\"250\""), "{moves}");

    // Validators: every founder, with its counters.
    let (_, validators) = get(&node, "/api/explorer/validators");
    for name in ["alice", "bob", "carol", "dave"] {
        assert!(
            validators.contains(&format!("\"name\":\"{name}\"")),
            "{validators}"
        );
    }
    assert!(validators.contains("\"uptime_permille\":"), "{validators}");
    let (status, alice) = get(&node, "/api/explorer/validator?address=alice");
    assert_eq!(status, 200, "{alice}");
    assert!(alice.contains("\"blocks\":["), "{alice}");

    // Epochs: the first one (the chain counts from 1) is under way.
    let (_, epochs) = get(&node, "/api/explorer/epochs");
    assert!(epochs.contains("\"epoch\":1"), "{epochs}");
    assert!(epochs.contains("\"current\":true"), "{epochs}");
    let (status, _) = get(&node, "/api/explorer/skips");
    assert_eq!(status, 200);

    // Over time: this hour holds the blocks, the token and its transfers.
    let (status, series) = get(&node, "/api/explorer/series?bucket=hour&points=3");
    assert_eq!(status, 200, "{series}");
    // (Summed over the points, so a run that crosses an hour still passes.)
    let sum = |key: &str| -> u64 {
        series
            .split(&format!("\"{key}\":"))
            .skip(1)
            .filter_map(|rest| rest.split([',', '}']).next()?.parse::<u64>().ok())
            .sum()
    };
    assert!(sum("blocks") > 0, "{series}");
    assert_eq!(sum("new_tokens"), 1, "{series}");
    assert_eq!(sum("token_transfers"), 2, "{series}");
    assert_eq!(series.matches("\"start_ms\"").count(), 3, "{series}");
    let (status, _) = get(&node, "/api/explorer/series?bucket=week");
    assert_eq!(status, 400);

    // A state proof: alice's balance, tied to the root the next block names.
    let (status, proof) = get(&node, "/api/proof?key=alice");
    assert_eq!(status, 200, "{proof}");
    assert!(proof.contains("\"checks\":true"), "{proof}");
    assert!(proof.contains("\"balance\":\""), "{proof}");
    let (status, absent) = get(&node, &format!("/api/proof?key=0x{}", "42".repeat(20)));
    assert_eq!(status, 200);
    assert!(absent.contains("\"value\":null"), "{absent}");
    let (status, _) = get(&node, "/api/proof?section=nope&key=alice");
    assert_eq!(status, 400);

    // Fees: the fixed schedule and what was paid.
    let (_, fees) = get(&node, "/api/explorer/fees");
    assert!(fees.contains("\"base\":\"1000\""), "{fees}");
    assert!(fees.contains("\"kind\":\"call\""), "{fees}");
    let (status, pending) = get(&node, "/api/explorer/pending");
    assert_eq!(status, 200, "{pending}");
    assert!(pending.contains("\"max\":500"), "{pending}");
}

fn decode(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn a_public_node_signs_for_nobody_and_opens_only_what_it_was_told() {
    let dir = std::env::temp_dir().join(format!("qwill-serve-public-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.to_str().expect("a path");
    let node = start(&[
        "--public",
        "--data",
        data,
        "--host",
        "node.qwill.test",
        "--allow-origin",
        "https://site.qwill.test",
    ]);

    // No endpoint where the node signs, or changes how it runs.
    for target in [
        "/api/send?from=alice&to=bob&amount=1",
        "/api/wallet?name=mina",
        "/api/join?name=alice",
        "/api/leave?name=alice",
        "/api/rotate?validator=alice",
        "/api/control?action=pause",
        "/api/space/create?from=alice",
        "/api/space/update?from=alice&id=1",
        "/api/space/set?from=alice&id=1&key=k&value=v",
        "/api/streams/send?from=alice",
    ] {
        let (status, body) = post(&node, target);
        assert_eq!(status, 400, "{target}: {body}");
        assert!(body.contains("signs for nobody"), "{target}: {body}");
    }
    // No anonymous pages on the public node's own domain (QW-29).
    let (status, _, refused) = raw(
        &node,
        "POST",
        "/api/space/preview",
        &[],
        &form(&[("html", "<h1>login here</h1>")]),
    );
    assert_eq!(status, 400, "{refused}");
    assert!(refused.contains("previews are off"), "{refused}");
    // Reading, quoting and submitting signed transactions still work.
    let (status, state) = get(&node, "/api/state");
    assert_eq!(status, 200);
    assert!(state.contains("\"public\":true"), "the page is told");
    let (status, _, quote) = raw(
        &node,
        "POST",
        "/api/space/quote?from=0x0000000000000000000000000000000000000001",
        &[],
        &form(&[("name", "q"), ("html", "<p>")]),
    );
    assert_eq!(status, 200, "{quote}");
    let (status, refused) = post(&node, "/api/submit");
    assert_eq!(status, 400, "{refused}");
    assert!(
        !refused.contains("signs for nobody"),
        "submit is open: {refused}"
    );

    // Its validators' keys are not the ones anyone could make from the names.
    assert!(
        !field(&state, "alice", "address").contains("8feacc4981e2d57089a987108f69339a0876b294"),
        "alice's key comes from the secret"
    );
    let secret = dir.join("secret.key");
    assert!(secret.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&secret).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "only its owner may read the secret");
    }
    let journal = std::fs::read_to_string(dir.join("journal.log")).unwrap();
    let secret_text = std::fs::read_to_string(&secret).unwrap();
    assert!(journal.contains("keys=secret") && !journal.contains(secret_text.trim()));

    // Names and sites: only the ones given.
    let (status, _) = call(&node, "GET", "/api/state", &[("Host", "node.qwill.test")]);
    assert_eq!(status, 200, "the --host name is answered");
    let (status, _) = call(&node, "GET", "/api/state", &[("Host", "evil.test")]);
    assert_eq!(status, 403);
    let (status, head, _) = raw(
        &node,
        "GET",
        "/api/state",
        &[("Origin", "https://site.qwill.test")],
        "",
    );
    assert_eq!(status, 200);
    assert!(
        head.contains("Access-Control-Allow-Origin: https://site.qwill.test"),
        "{head}"
    );
    let (status, _, _) = raw(
        &node,
        "GET",
        "/api/state",
        &[("Origin", "https://evil.test")],
        "",
    );
    assert_eq!(status, 403);
    let (status, head, _) = raw(
        &node,
        "OPTIONS",
        "/api/submit",
        &[("Origin", "https://site.qwill.test")],
        "",
    );
    assert_eq!(status, 204, "{head}");
    assert!(
        head.contains("Access-Control-Allow-Methods: GET, POST"),
        "{head}"
    );

    // The faucet: once per visitor, whatever address they ask for.
    let a = format!("0x{}", "ab".repeat(20));
    let b = format!("0x{}", "cd".repeat(20));
    let (status, first) = post(&node, &format!("/api/faucet?to={a}"));
    assert_eq!(status, 200, "{first}");
    let (status, second) = post(&node, &format!("/api/faucet?to={b}"));
    assert_eq!(status, 400, "{second}");
    assert!(second.contains("already gave to you"), "{second}");
    drop(node);
    std::fs::remove_dir_all(&dir).expect("cleans up");
}

#[test]
fn streams_take_names_keep_profiles_and_carry_posts() {
    let node = start(&[]);
    let send = |from: &str, fields: &[(&str, &str)]| {
        let (status, _, body) = raw(
            &node,
            "POST",
            &format!("/api/streams/send?from={from}"),
            &[],
            &form(fields),
        );
        (status, body)
    };
    let (status, body) = send("alice", &[("action", "name"), ("name", "pixel")]);
    assert_eq!(status, 200, "{body}");
    send(
        "alice",
        &[
            ("action", "profile"),
            ("display", "Alice ☾"),
            ("bio", "first post here"),
            ("link", ""),
            ("avatar", ""),
        ],
    );
    let (status, body) = send("alice", &[("action", "post"), ("text", "hello there")]);
    assert_eq!(status, 200, "{body}");

    let mut feed = String::new();
    for _ in 0..200 {
        feed = get(&node, "/api/streams/feed").1;
        if feed.contains("hello there") && feed.contains("\"handle\":\"pixel\"") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(feed.contains("\"display\":\"Alice ☾\""), "{feed}");

    // The explorer shows what each call sent, so it can be decoded with the
    // contract's ABI: `post` is method 3, and its text is in the input.
    let (_, txs) = get(&node, "/api/explorer/txs?address=alice&limit=10");
    let text_hex: String = "hello there".bytes().map(|b| format!("{b:02x}")).collect();
    assert!(
        txs.contains("\"input\":\"0x03") && txs.contains(&text_hex),
        "{txs}"
    );

    send(
        "bob",
        &[
            ("action", "post"),
            ("text", "and to you"),
            ("reply_to", "1"),
        ],
    );
    send("carol", &[("action", "like"), ("id", "1")]);
    let mut thread = String::new();
    for _ in 0..200 {
        thread = get(&node, "/api/streams/post?id=1").1;
        if thread.contains("and to you") && thread.contains("\"likes\":1") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(thread.contains("\"reply_count\":1"), "{thread}");

    let (status, profile) = get(&node, "/api/streams/profile?who=@pixel");
    assert_eq!(status, 200, "{profile}");
    assert!(
        profile.contains("first post here") && profile.contains("\"post_count\":1"),
        "{profile}"
    );
    let (_, found) = get(&node, "/api/explorer/search?q=@pixel");
    assert!(found.contains("\"kind\":\"address\""), "{found}");

    // Names are for good, and first come, first served.
    let (_, taken) = get(&node, "/api/streams/name?name=pixel");
    assert!(taken.contains("\"taken\":true"), "{taken}");
    let (_, free) = get(&node, "/api/streams/name?name=abc");
    assert!(
        free.contains("\"taken\":false") && free.contains("\"name_gas\":500000"),
        "{free}"
    );
    let (status, again) = send("bob", &[("action", "name"), ("name", "pixel")]);
    assert_eq!(status, 400);
    assert!(again.contains("someone already has that name"), "{again}");
    let (status, bad) = send("bob", &[("action", "post"), ("text", "")]);
    assert_eq!(status, 400, "{bad}");
}

#[test]
fn spaces_get_previews_a_deploy_quote_and_streams_reads() {
    let node = start(&[]);
    // A preview: served like a space, sandboxed, with an owner, for a while.
    let (status, _, made) = raw(
        &node,
        "POST",
        "/api/space/preview?owner=alice",
        &[],
        &form(&[("html", "<h1>draft</h1>"), ("js", "1"), ("css", "h1{}")]),
    );
    assert_eq!(status, 200, "{made}");
    let path = first(&made, "path");
    let (status, head, html) = raw(&node, "GET", &path, &[], "");
    assert_eq!(status, 200);
    assert!(
        html.contains("<h1>draft</h1>") && html.contains("/spaces-sdk.js"),
        "{html}"
    );
    assert!(head.contains("sandbox allow-scripts"), "{head}");
    assert!(
        head.contains(&format!("{path}api/;")),
        "the preview may only call its own API: {head}"
    );
    let null = [("Origin", "null")];
    let (status, _, info) = raw(&node, "GET", &format!("{path}api/info"), &null, "");
    assert_eq!(status, 200, "{info}");
    assert!(
        info.contains("\"preview\":true") && info.contains("\"name\":\"alice\""),
        "{info}"
    );
    let (status, _, feed) = raw(&node, "GET", &format!("{path}api/streams/feed"), &null, "");
    assert_eq!(status, 200, "{feed}");
    assert_eq!(get(&node, "/spaces/preview/nope/").0, 404);

    // A deploy quote: what it costs, and where the contract would live. The
    // node loads the program first, so a file the chain would refuse is caught.
    let program: String = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../vm/tests/fixtures/nothing.elf"
    ))
    .unwrap()
    .iter()
    .map(|b| format!("{b:02x}"))
    .collect();
    let (status, _, quote) = raw(
        &node,
        "POST",
        "/api/deploy/quote?from=alice&salt=5",
        &[],
        &program,
    );
    assert_eq!(status, 200, "{quote}");
    assert!(
        quote.contains("\"contract\":\"0x") && quote.contains("\"fee_cap\":"),
        "{quote}"
    );
    let (status, _, bad) = raw(
        &node,
        "POST",
        "/api/deploy/quote?from=alice&salt=5",
        &[],
        "0061736d01000000", // a Wasm module: not a program the VM runs
    );
    assert_eq!(status, 400, "{bad}");

    // A space with no contract linked says so.
    let (status, _, _) = raw(
        &node,
        "POST",
        "/api/space/create?from=alice",
        &[],
        &form(&[("name", "s"), ("html", "<p>")]),
    );
    assert_eq!(status, 200);
    for _ in 0..200 {
        if get(&node, "/spaces/1/").0 == 200 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (status, _, contract) = raw(&node, "GET", "/spaces/1/api/contract?input=00", &null, "");
    assert_eq!(status, 400);
    assert!(contract.contains("no contract linked"), "{contract}");
}

#[test]
fn qw16_a_request_trickled_in_is_cut_off() {
    let node = start(&[]);
    let mut slow = TcpStream::connect(("127.0.0.1", node.port)).expect("connects");
    slow.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    slow.write_all(b"GET /api/state HTTP/1.1\r\n").unwrap();
    let started = std::time::Instant::now();
    // One header byte a second: each read is quick, the whole is not.
    let closed = loop {
        if started.elapsed() > Duration::from_secs(15) {
            break false;
        }
        if slow.write_all(b"X").is_err() {
            break true;
        }
        let mut buf = [0u8; 256];
        match slow.read(&mut buf) {
            Ok(_) => break true, // an answer (400) or the close
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break true,
        }
        std::thread::sleep(Duration::from_millis(800));
    };
    assert!(closed, "a trickled request was never cut off");
    assert!(
        started.elapsed() < Duration::from_secs(9),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn qw16_event_streams_cannot_take_every_connection() {
    let node = start(&[]);
    let open_stream = || {
        let mut s = TcpStream::connect(("127.0.0.1", node.port)).expect("connects");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(
            s,
            "GET /api/events HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            node.port
        )
        .unwrap();
        let mut head = [0u8; 12];
        s.read_exact(&mut head).expect("a status line");
        (s, String::from_utf8_lossy(&head).to_string())
    };
    let mut held = Vec::new();
    for _ in 0..32 {
        let (s, head) = open_stream();
        assert!(head.contains("200"), "{head}");
        held.push(s);
    }
    let (_, refused) = open_stream();
    assert!(refused.contains("503"), "{refused}");
    // Ordinary requests still get through.
    assert_eq!(get(&node, "/api/state").0, 200);
}

#[test]
fn qw17_the_faucet_counts_visitors_by_slash_64_and_reads_every_forwarded_line() {
    let dir = std::env::temp_dir().join(format!("qwill-serve-faucet-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.to_str().expect("a path");
    let node = start(&["--public", "--trust-proxy", "--data", data]);
    let tap = |to: &str, forwarded: &[&str]| {
        let headers: Vec<(&str, &str)> =
            forwarded.iter().map(|f| ("X-Forwarded-For", *f)).collect();
        call(&node, "POST", &format!("/api/faucet?to={to}"), &headers)
    };
    let to = |n: u8| format!("0x{}", format!("{n:02x}").repeat(20));
    let (status, body) = tap(&to(1), &["2001:db8:1:2::1"]);
    assert_eq!(status, 200, "{body}");
    // Another address in the same /64 is the same visitor.
    let (status, body) = tap(&to(2), &["2001:db8:1:2:ffff::9"]);
    assert_ne!(status, 200, "{body}");
    assert!(body.contains("already gave"), "{body}");
    // A proxy sends one X-Forwarded-For line. Two lines mean the client
    // wrote one, so the node cannot tell who is asking and pays nobody.
    let (status, body) = tap(&to(3), &["203.0.113.9", "198.51.100.1"]);
    assert_ne!(status, 200, "{body}");
    assert!(body.contains("cannot tell"), "{body}");
    // One line: the right-most entry, the one the proxy appended, decides.
    let (status, body) = tap(&to(4), &["198.51.100.1, 203.0.113.9"]);
    assert_eq!(status, 200, "{body}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn qw41_a_second_host_or_length_header_is_refused() {
    let node = start(&[]);
    let host = format!("127.0.0.1:{}", node.port);
    let (status, body) = call(
        &node,
        "GET",
        "/api/state",
        &[("Host", &host), ("Host", "evil.test")],
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = call(
        &node,
        "POST",
        "/api/submit",
        &[("Content-Length", "0"), ("Content-Length", "5")],
    );
    assert_eq!(status, 400, "{body}");
}

#[test]
fn a_double_vote_is_slashed_and_shown() {
    let node = start(&[]);
    wait_for(&node, "a slot", |s| s.contains("\"result\":\"final\""));
    let (status, body) = post(&node, "/api/double-vote?validator=bob");
    assert_eq!(status, 200, "{body}");
    assert!(first(&body, "evidence").len() > 100, "{body}");
    let (status, _) = post(&node, "/api/double-vote?validator=bob");
    assert_eq!(status, 400, "a seat is slashed once");

    let mut slashes = String::new();
    for _ in 0..200 {
        slashes = get(&node, "/api/explorer/slashes").1;
        if slashes.contains("double_vote") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(slashes.contains("\"reason\":\"double_vote\""), "{slashes}");
    assert!(slashes.contains("\"burned\":\""), "{slashes}");
    let tx = first(&slashes, "tx");
    let (_, details) = get(&node, &format!("/api/explorer/tx?id={tx}"));
    assert!(details.contains("\"kind\":\"evidence\""), "{details}");
    assert!(details.contains("\"taken\":\""), "{details}");
    let (_, bob) = get(&node, "/api/explorer/validator?address=bob");
    assert!(bob.contains("\"slashed_at\":"), "{bob}");
    assert!(bob.contains("\"slashes\":[{"), "{bob}");
    let (_, state) = get(&node, "/api/state");
    assert!(state.contains("SLASHED"), "the log says so");
}

#[test]
fn a_node_saves_snapshots_and_starts_from_them() {
    let dir = std::env::temp_dir().join(format!("qwill-snap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.to_str().unwrap();
    let node = start(&["--data", data, "--snapshot-every", "10"]);
    post(&node, "/api/wallet?name=mina");
    post(&node, "/api/faucet?to=mina");
    wait_for(&node, "the faucet payment", |s| {
        field(s, "mina", "coins") == "300000000"
    });
    let slot = |node: &Node| -> u64 {
        let (_, info) = get(node, "/api/account?address=mina");
        info.split("\"slot\":")
            .nth(1)
            .and_then(|r| r.split([',', '}']).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    while slot(&node) < 25 {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(dir.join("snapshot.bin").exists(), "a save was written");
    assert!(dir.join("explorer.snapshot.db").exists());
    let (status, info) = get(&node, "/api/snapshot/info");
    assert_eq!(status, 200, "{info}");
    assert!(info.contains("\"every\":10"), "{info}");
    // The snapshot itself is bytes: it starts with its magic.
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).unwrap();
    write!(
        stream,
        "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
        node.port
    )
    .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let body = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert!(raw.starts_with(b"HTTP/1.1 200"));
    assert!(raw[body..].starts_with(qwill_chain::snapshot::MAGIC));
    let (_, before) = get(&node, "/api/explorer/txs?limit=100");
    drop(node);

    // Back up: from the save, then the lines after it.
    let node = start(&["--data", data, "--snapshot-every", "10"]);
    let (_, state) = get(&node, "/api/state");
    let (_, after) = get(&node, "/api/explorer/txs?limit=100");
    // Everything the explorer knew is still there.
    for id in before.split("\"id\":\"").skip(1).map(|s| &s[..66]) {
        assert!(after.contains(id), "{id} is missing after the restart");
    }
    assert_eq!(field(&state, "mina", "coins"), "300000000");
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

/// One JSON-RPC call: the answer's body.
fn rpc(node: &Node, body: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).unwrap();
    write!(
        stream,
        "POST /rpc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        node.port,
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    raw.split("\r\n\r\n").nth(1).unwrap_or("").to_string()
}

#[test]
fn ethereum_json_rpc_reads_the_chain() {
    let node = start(&[]);
    wait_for(&node, "a few blocks", |s| {
        s.matches("\"result\":\"final\"").count() >= 3
    });
    let chain_id = rpc(&node, r#"{"jsonrpc":"2.0","id":1,"method":"eth_chainId"}"#);
    assert!(chain_id.contains(r#""result":"0x1185a""#), "{chain_id}");
    let number = rpc(
        &node,
        r#"{"jsonrpc":"2.0","id":2,"method":"eth_blockNumber"}"#,
    );
    assert!(number.contains(r#""result":"0x"#), "{number}");
    let block = rpc(
        &node,
        r#"{"jsonrpc":"2.0","id":3,"method":"eth_getBlockByNumber","params":["latest",true]}"#,
    );
    for field in [
        "\"hash\":\"0x",
        "\"parentHash\"",
        "\"stateRoot\"",
        "\"transactions\":[",
    ] {
        assert!(block.contains(field), "{field} in {block}");
    }
    // A transaction and its receipt, by the id the explorer gives.
    let (_, txs) = get(&node, "/api/explorer/txs?limit=1");
    let id = first(&txs, "id");
    let tx = rpc(
        &node,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"eth_getTransactionByHash","params":["{id}"]}}"#
        ),
    );
    assert!(tx.contains(&format!(r#""hash":"{id}""#)), "{tx}");
    let receipt = rpc(
        &node,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"eth_getTransactionReceipt","params":["{id}"]}}"#
        ),
    );
    assert!(receipt.contains(r#""status":"0x1""#), "{receipt}");
    // Balances look like wei: 10^12 per QWL unit.
    let (_, account) = get(&node, "/api/account?address=alice");
    let alice = first(&account, "address");
    let balance = rpc(
        &node,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"eth_getBalance","params":["{alice}","latest"]}}"#
        ),
    );
    let hex = balance
        .split("\"result\":\"0x")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(
        u128::from_str_radix(hex, 16).unwrap() % 1_000_000_000_000,
        0
    );
    // Old state is not kept; unknown methods and bad JSON say so; batches work.
    let old = rpc(
        &node,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"eth_getBalance","params":["{alice}","0x0"]}}"#
        ),
    );
    assert!(old.contains("only the current state"), "{old}");
    let batch = rpc(
        &node,
        r#"[{"jsonrpc":"2.0","id":8,"method":"eth_syncing"},{"jsonrpc":"2.0","id":9,"method":"eth_nope"}]"#,
    );
    assert!(
        batch.contains(r#""result":false"#) && batch.contains("-32601"),
        "{batch}"
    );
    assert!(rpc(&node, "{nope").contains("-32700"));
}
