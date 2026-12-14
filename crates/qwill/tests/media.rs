//! The media store, end to end: pay for a file on the chain, upload it, get
//! it back; and with `--ipfs`, offload small files to a stand-in IPFS node
//! (it speaks Kubo's RPC for `block/put` and `block/get`; not a real Kubo).

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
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
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    let port = loop {
        let line = lines.next().expect("an address").expect("a line");
        if let Some(rest) = line.strip_prefix("qwill devnet: open http://127.0.0.1:") {
            break rest.trim().parse().expect("a port");
        }
    };
    std::thread::spawn(move || for _ in lines {});
    Node { child, port }
}

/// One request with a binary body: `(status, head, body)`.
fn send(
    node: &Node,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", node.port)).expect("connects");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n",
        node.port,
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    let split = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a head");
    let head = String::from_utf8_lossy(&reply[..split]).into_owned();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head, reply[split + 4..].to_vec())
}

fn text(node: &Node, method: &str, target: &str, body: &str) -> (u16, String) {
    let (status, _, body) = send(node, method, target, &[], body.as_bytes());
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// Some bytes that are not all the same, so a CID really depends on them.
fn file(len: usize, seed: u8) -> Vec<u8> {
    let mut x = u32::from(seed) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn cid_text(bytes: &[u8]) -> String {
    let mut cid = vec![0x01, 0x55, 0x12, 0x20];
    cid.extend_from_slice(&Sha256::digest(bytes));
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::from("b");
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in cid {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Pays for a file from a devnet account and waits for its block.
fn pay(node: &Node, cid: &str, size: usize, kind: &str) {
    let fields = format!("cid={cid}&size={size}&type={}", kind.replace('/', "%2F"));
    let (status, body) = text(node, "POST", "/api/media/send?from=alice", &fields);
    assert_eq!(status, 200, "{body}");
    for _ in 0..400 {
        let (_, info) = text(node, "GET", &format!("/api/media/info?cid={cid}"), "");
        if info.contains("\"known\":true") {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the Media call never landed");
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("qwill-media-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn a_file_is_paid_for_then_kept_and_served() {
    let dir = temp_dir("kept");
    let node = start(&["--data", dir.to_str().unwrap()]);
    let bytes = file(3_000, 7);
    let cid = cid_text(&bytes);
    let upload = format!("/api/media/upload?cid={cid}");

    // Nobody paid yet: the node refuses to keep it.
    let (status, _, body) = send(&node, "POST", &upload, &[], &bytes);
    assert_eq!(status, 409, "{}", String::from_utf8_lossy(&body));

    // A quote names the size charge; then pay for it.
    let (status, quote) = text(
        &node,
        "POST",
        "/api/media/quote?from=alice",
        &format!("cid={cid}&size=3000&type=image%2Fpng"),
    );
    assert_eq!(status, 200, "{quote}");
    assert!(
        quote.contains("\"exists\":false") && quote.contains("\"size_fee\":\"750\""),
        "{quote}"
    );
    pay(&node, &cid, bytes.len(), "image/png");

    // Wrong size, then the right size with one byte changed: both refused.
    let (status, _, _) = send(&node, "POST", &upload, &[], &bytes[1..]);
    assert_eq!(status, 400);
    let mut tampered = bytes.clone();
    tampered[100] ^= 1;
    let (status, _, body) = send(&node, "POST", &upload, &[], &tampered);
    assert_eq!(status, 400);
    assert!(String::from_utf8_lossy(&body).contains("do not match"));

    let (status, _, body) = send(&node, "POST", &upload, &[], &bytes);
    let body = String::from_utf8_lossy(&body).into_owned();
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"on_node\":true") && body.contains("\"on_ipfs\":false"),
        "{body}"
    );

    // Served with the chain's type, cached for good, readable by any site.
    let (status, head, served) = send(&node, "GET", &format!("/media/{cid}"), &[], &[]);
    assert_eq!(status, 200);
    assert_eq!(served, bytes);
    for header in [
        "Content-Type: image/png",
        "Cache-Control: public, max-age=31536000, immutable",
        "Access-Control-Allow-Origin: *",
        "X-Content-Type-Options: nosniff",
        "sandbox",
    ] {
        assert!(head.contains(header), "missing {header}:\n{head}");
    }
    assert!(!head.contains("no-store"), "{head}");

    // Video seeks with ranges.
    let (status, head, part) = send(
        &node,
        "GET",
        &format!("/media/{cid}"),
        &[("Range", "bytes=10-19")],
        &[],
    );
    assert_eq!(status, 206);
    assert_eq!(part, bytes[10..20]);
    assert!(head.contains("Content-Range: bytes 10-19/3000"), "{head}");

    // Kept on disk, by hash.
    let hex: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(std::fs::read(dir.join("media").join(hex)).unwrap(), bytes);

    // Paying twice is not needed: the quote says it is already there.
    let (_, again) = text(
        &node,
        "POST",
        "/api/media/quote?from=alice",
        &format!("cid={cid}&size=3000&type=image%2Fpng"),
    );
    assert!(again.contains("\"exists\":true"), "{again}");

    // Files nobody paid for are not served, and junk is not a CID.
    let (status, _, _) = send(
        &node,
        "GET",
        &format!("/media/{}", cid_text(b"other")),
        &[],
        &[],
    );
    assert_eq!(status, 404);
    let (status, _, _) = send(&node, "GET", "/media/not-a-cid", &[], &[]);
    assert_eq!(status, 404);
    // Bad types never reach the chain.
    let (status, why) = text(
        &node,
        "POST",
        "/api/media/quote?from=alice",
        &format!("cid={}&size=5&type=text%2Fhtml", cid_text(b"<html>")),
    );
    assert_eq!(status, 400);
    assert!(why.contains("cannot be stored"), "{why}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stand-in for an IPFS node's RPC: `block/put` and `block/get` only.
#[derive(Default)]
struct FakeIpfs {
    blocks: HashMap<String, Vec<u8>>,
    puts: usize,
    gets: usize,
}

fn fake_ipfs() -> (u16, Arc<Mutex<FakeIpfs>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let shared = Arc::new(Mutex::new(FakeIpfs::default()));
    let ipfs = Arc::clone(&shared);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let ipfs = Arc::clone(&ipfs);
            std::thread::spawn(move || answer(stream, &ipfs));
        }
    });
    (port, shared)
}

fn answer(mut stream: TcpStream, ipfs: &Mutex<FakeIpfs>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let reply = |stream: &mut TcpStream, status: &str, extra: &str, body: &[u8]| {
        let _ = stream.write_all(format!("HTTP/1.1 {status}\r\n{extra}\r\n").as_bytes());
        let _ = stream.write_all(body);
    };
    if target.starts_with("/api/v0/block/put?") {
        assert!(
            target.contains("cid-codec=raw") && target.contains("pin=true"),
            "{target}"
        );
        // The one file part: after its headers, before the closing boundary.
        let start = body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let end = body.windows(4).rposition(|w| w == b"\r\n--").unwrap();
        let data = body[start..end].to_vec();
        let cid = cid_text(&data);
        let mut state = ipfs.lock().unwrap();
        state.puts += 1;
        state.blocks.insert(cid.clone(), data.clone());
        let json = format!("{{\"Key\":\"{cid}\",\"Size\":{}}}\n", data.len());
        reply(
            &mut stream,
            "200 OK",
            &format!("Content-Length: {}\r\n", json.len()),
            json.as_bytes(),
        );
    } else if let Some(cid) = target.strip_prefix("/api/v0/block/get?arg=") {
        let found = {
            let mut state = ipfs.lock().unwrap();
            state.gets += 1;
            state.blocks.get(cid).cloned()
        };
        match found {
            // Kubo streams blocks back chunked; so do we.
            Some(data) => {
                let half = data.len() / 2;
                let mut chunked = Vec::new();
                for part in [&data[..half], &data[half..]] {
                    chunked.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
                    chunked.extend_from_slice(part);
                    chunked.extend_from_slice(b"\r\n");
                }
                chunked.extend_from_slice(b"0\r\n\r\n");
                reply(
                    &mut stream,
                    "200 OK",
                    "Transfer-Encoding: chunked\r\n",
                    &chunked,
                );
            }
            None => reply(
                &mut stream,
                "500 Internal Server Error",
                "Content-Length: 15\r\n",
                b"block not found",
            ),
        }
    } else {
        reply(&mut stream, "404 Not Found", "Content-Length: 0\r\n", b"");
    }
}

#[test]
fn small_files_go_to_ipfs_and_come_back_big_ones_stay() {
    let (port, ipfs) = fake_ipfs();
    let node = start(&["--ipfs", &format!("http://127.0.0.1:{port}")]);

    // Small: put on IPFS, and (offloaded) not kept by the node.
    let small = file(2_000, 3);
    let cid = cid_text(&small);
    pay(&node, &cid, small.len(), "image/webp");
    let (status, _, body) = send(
        &node,
        "POST",
        &format!("/api/media/upload?cid={cid}"),
        &[],
        &small,
    );
    let body = String::from_utf8_lossy(&body).into_owned();
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"on_ipfs\":true") && body.contains("\"on_node\":false"),
        "{body}"
    );
    assert_eq!(ipfs.lock().unwrap().puts, 1);
    assert_eq!(ipfs.lock().unwrap().blocks.get(&cid), Some(&small));

    // A file the node never saw, already on IPFS: fetched back, checked, served.
    let elsewhere = file(5_000, 9);
    let elsewhere_cid = cid_text(&elsewhere);
    ipfs.lock()
        .unwrap()
        .blocks
        .insert(elsewhere_cid.clone(), elsewhere.clone());
    pay(&node, &elsewhere_cid, elsewhere.len(), "image/avif");
    let (status, head, served) = send(&node, "GET", &format!("/media/{elsewhere_cid}"), &[], &[]);
    assert_eq!(status, 200, "{head}");
    assert_eq!(served, elsewhere);
    assert!(head.contains("Content-Type: image/avif"));
    let gets = ipfs.lock().unwrap().gets;
    assert_eq!(gets, 1);
    // The second visitor is served from the node's cache.
    send(&node, "GET", &format!("/media/{elsewhere_cid}"), &[], &[]);
    assert_eq!(ipfs.lock().unwrap().gets, gets);

    // IPFS returning the wrong bytes is caught by the hash.
    let liar = file(4_000, 11);
    let liar_cid = cid_text(&liar);
    ipfs.lock()
        .unwrap()
        .blocks
        .insert(liar_cid.clone(), file(4_000, 12));
    pay(&node, &liar_cid, liar.len(), "image/png");
    let (status, _, why) = send(&node, "GET", &format!("/media/{liar_cid}"), &[], &[]);
    assert_eq!(status, 502, "{}", String::from_utf8_lossy(&why));

    // Big (over 1 MiB): stays on the node, IPFS is not asked.
    let big = file(1_500_000, 5);
    let big_cid = cid_text(&big);
    pay(&node, &big_cid, big.len(), "video/webm");
    let (status, _, body) = send(
        &node,
        "POST",
        &format!("/api/media/upload?cid={big_cid}"),
        &[],
        &big,
    );
    let body = String::from_utf8_lossy(&body).into_owned();
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"on_node\":true") && body.contains("\"on_ipfs\":false"),
        "{body}"
    );
    assert_eq!(ipfs.lock().unwrap().puts, 1);
    let (status, _, served) = send(&node, "GET", &format!("/media/{big_cid}"), &[], &[]);
    assert_eq!(status, 200);
    assert_eq!(served.len(), big.len());
}

#[test]
fn ipfs_being_down_never_loses_a_file() {
    // Nothing listens on this port.
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let node = start(&["--ipfs", &format!("http://127.0.0.1:{free}")]);
    let bytes = file(1_000, 21);
    let cid = cid_text(&bytes);
    pay(&node, &cid, bytes.len(), "audio/ogg");
    let (status, _, body) = send(
        &node,
        "POST",
        &format!("/api/media/upload?cid={cid}"),
        &[],
        &bytes,
    );
    let body = String::from_utf8_lossy(&body).into_owned();
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"on_node\":true") && body.contains("ipfs_error"),
        "{body}"
    );
    let (status, _, served) = send(&node, "GET", &format!("/media/{cid}"), &[], &[]);
    assert_eq!(status, 200);
    assert_eq!(served, bytes);
}
