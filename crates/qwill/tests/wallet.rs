//! `qwill wallet` against a real node: the key is made and kept on this
//! machine, the transaction is signed here, and the node only checks it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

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
        let line = lines.next().expect("an address").expect("a line");
        if let Some(rest) = line.strip_prefix("qwill devnet: open http://127.0.0.1:") {
            break rest.trim().parse().expect("a port number");
        }
    };
    std::thread::spawn(move || for _ in lines {});
    Node { child, port }
}

/// A private home folder for one test, so wallets never leak between tests.
fn home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("qwill-wallet-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn wallet(home: &PathBuf, node: Option<&Node>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qwill"));
    command.env("QWILL_HOME", home).arg("wallet").args(args);
    if let Some(node) = node {
        command.args(["--node", &format!("http://127.0.0.1:{}", node.port)]);
    }
    command.output().expect("qwill runs")
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A raw request with a body, as a wallet or a Snap would send it.
fn post_body(node: &Node, target: &str, body: &[u8], length: Option<usize>) -> (u16, String) {
    request(node, "POST", target, body, length)
}

fn request(
    node: &Node,
    method: &str,
    target: &str,
    body: &[u8],
    length: Option<usize>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let length = length.unwrap_or(body.len());
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n",
        node.port
    )
    .unwrap();
    let _ = stream.write_all(body);
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw);
    let status = raw
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = raw
        .split_once("\r\n\r\n")
        .map(|x| x.1)
        .unwrap_or("")
        .to_string();
    (status, body)
}

/// Runs `qwill wallet balance` until `check` is true of its output.
fn wait_for_balance(
    home: &PathBuf,
    node: &Node,
    what: &str,
    check: impl Fn(&str) -> bool,
) -> String {
    for _ in 0..200 {
        let text = out(&wallet(home, Some(node), &["balance"]));
        if check(&text) {
            return text;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("gave up waiting for {what}");
}

#[test]
fn a_wallet_is_made_kept_private_and_never_overwritten() {
    let home = home("new");
    let made = wallet(&home, None, &["new", "--name", "mina"]);
    assert!(made.status.success(), "{}", err(&made));
    let text = out(&made);
    let address = text
        .lines()
        .find_map(|l| l.strip_prefix("address: "))
        .expect("an address line")
        .to_string();
    assert!(address.starts_with("0x") && address.len() == 42, "{text}");

    // The same wallet gives the same address, and it is listed.
    let again = out(&wallet(&home, None, &["address", "--name", "mina"]));
    assert_eq!(again.trim(), address);
    assert!(out(&wallet(&home, None, &["list"])).contains(&address));

    // The seed is a private file of exactly 32 bytes.
    let seed = home.join("wallets/mina/seed.bin");
    assert_eq!(std::fs::metadata(&seed).unwrap().len(), 32);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&seed).unwrap().permissions().mode() & 0o077,
            0
        );
    }

    // Making it again fails and leaves the seed alone.
    let before = std::fs::read(&seed).unwrap();
    let second = wallet(&home, None, &["new", "--name", "mina"]);
    assert!(!second.status.success());
    assert!(err(&second).contains("already exists"), "{}", err(&second));
    assert_eq!(std::fs::read(&seed).unwrap(), before);

    // Two wallets are two different addresses.
    wallet(&home, None, &["new", "--name", "ada"]);
    assert_ne!(
        out(&wallet(&home, None, &["address", "--name", "ada"])).trim(),
        address
    );
    // A name cannot climb out of the folder.
    assert!(!wallet(&home, None, &["new", "--name", "../x"])
        .status
        .success());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_wallet_can_get_funds_and_send_signed_on_this_machine() {
    let node = start(&[]);
    let home = home("send");
    assert!(wallet(&home, None, &["new"]).status.success());

    let tap = wallet(&home, Some(&node), &["faucet"]);
    assert!(tap.status.success(), "{}", err(&tap));
    let funded = wait_for_balance(&home, &node, "the faucet", |t| t.contains("300 QWL"));
    assert!(funded.contains("on the testnet"), "{funded}");

    // Sending to a name the node knows, with and without decimals.
    let sent = wallet(&home, Some(&node), &["send", "bob", "0.25"]);
    assert!(sent.status.success(), "{}", err(&sent));
    let sent = wallet(&home, Some(&node), &["send", "bob", "40"]);
    assert!(sent.status.success(), "{}", err(&sent));
    // 300 - 0.25 - 40 sent, and two base fees of 0.001.
    wait_for_balance(&home, &node, "both transfers", |t| {
        t.contains("259.748 QWL") && t.contains("2 transactions sent")
    });

    // The faucet's cooldown is explained.
    let again = wallet(&home, Some(&node), &["faucet"]);
    assert!(!again.status.success());
    assert!(err(&again).contains("can again at slot"), "{}", err(&again));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn mistakes_are_explained_and_nothing_is_signed_for_the_wrong_network() {
    let node = start(&[]);
    let home = home("mistakes");
    wallet(&home, None, &["new"]);

    // No coins yet: the wallet says so before it signs anything.
    let broke = wallet(&home, Some(&node), &["send", "bob", "1"]);
    assert!(!broke.status.success());
    assert!(err(&broke).contains("faucet"), "{}", err(&broke));

    // The node is on the testnet; asking for mainnet signs nothing.
    let wrong = wallet(&home, Some(&node), &["balance", "--network", "mainnet"]);
    assert!(!wrong.status.success());
    assert!(err(&wrong).contains("on the testnet"), "{}", err(&wrong));

    // Bad input is explained.
    for (args, fragment) in [
        (vec!["send", "bob"], "needs TO and AMOUNT"),
        (vec!["send", "bob", "0"], "more than zero"),
        (vec!["send", "bob", "1.0000001"], "decimal places"),
        (
            vec!["send", "bob", "1", "--colour", "red"],
            "unknown option",
        ),
        (vec!["send", "0x12", "1"], "40 hex digits"),
        (vec!["balance", "--name", "nobody"], "no wallet called"),
        (vec!["explode"], "unknown wallet command"),
    ] {
        let output = wallet(&home, Some(&node), &args);
        assert!(!output.status.success(), "{args:?}");
        assert!(
            err(&output).contains(fragment),
            "{args:?}: {}",
            err(&output)
        );
    }
    // No node there at all.
    let nobody = wallet(&home, None, &["balance", "--node", "http://127.0.0.1:1"]);
    assert!(
        err(&nobody).contains("no node answering"),
        "{}",
        err(&nobody)
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_node_refuses_bad_bodies_without_harm() {
    let node = start(&[]);
    // Not hex, empty, not a transaction, and a claimed length that is too large.
    for (body, fragment) in [
        (&b"zz"[..], "valid hex"),
        (&b""[..], "empty"),
        (&b"00ff"[..], "malformed"),
        (&b"deadbeef"[..], "malformed"),
    ] {
        let (status, text) = post_body(&node, "/api/submit", body, None);
        assert_eq!(status, 400, "{text}");
        assert!(text.contains(fragment), "{body:?}: {text}");
    }
    let (status, _) = post_body(&node, "/api/submit", b"00", Some(2 * 1024 * 1024));
    assert_eq!(status, 400);
    // Only a POST may carry a body.
    let (status, text) = request(&node, "GET", "/api/state", b"x", None);
    assert_eq!(status, 400, "{text}");
    assert!(text.contains("only a POST"), "{text}");
    // The node is still fine afterwards.
    let (status, _) = post_body(&node, "/api/control?action=step", &[], None);
    assert_eq!(status, 200);
}

#[test]
fn account_answers_for_names_and_addresses() {
    let node = start(&["--network", "mainnet"]);
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).unwrap();
    write!(
        stream,
        "GET /api/account?address=alice HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        node.port
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    assert!(raw.contains("\"network\":\"mainnet\""), "{raw}");
    assert!(raw.contains("\"network_id\":2"), "{raw}");
    // A founder's share (15,000,000 / 4) less its 47,304 bond, plus rewards.
    assert!(raw.contains("\"balance\":\"37026"), "{raw}");
}
