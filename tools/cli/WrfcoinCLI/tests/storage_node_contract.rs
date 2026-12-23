//! `wrfcoin storage` against the routes of storage-providers' `storage-node`
//! (`crates/storage-node/src/main.rs`): POST /api/store with base64 JSON, GET /api/retrieve/{provider:hash}
//! with raw bytes, GET /health and GET /stats. The stand-in below keeps what it is given.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Node {
    stored: HashMap<String, Vec<u8>>,
    requests: Vec<(String, Value, bool)>,
}

/// (status, content type, body), as storage-node's handlers answer.
fn answer(node: &mut Node, line: &str, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
    let json_type = "application/json";
    let fail = |status: u16, error: &str| (status, json_type, json!({"error": error, "status": status}).to_string().into_bytes());
    if line == "POST /api/store" {
        let req: Value = serde_json::from_slice(body).unwrap();
        let data = match STANDARD.decode(req["data"].as_str().unwrap()) {
            Ok(data) => data,
            Err(_) => return fail(400, "Invalid base64 encoding"),
        };
        assert!(req["content_type"].is_string(), "content_type is required by the node");
        let provider = req["provider"].as_str().unwrap_or("ipfs");
        if provider != "ipfs" {
            let refusal = json!({"unavailable": true, "provider": provider, "reason": "not in this testnet"});
            return (501, json_type, refusal.to_string().into_bytes());
        }
        let hash = format!("bafy{}", node.stored.len());
        let made = json!({"content_id": {"provider": provider, "hash": hash}, "provider": provider, "timestamp": 1, "size": data.len()});
        node.stored.insert(format!("ipfs:{hash}"), data);
        return (201, json_type, made.to_string().into_bytes());
    }
    if let Some(id) = line.strip_prefix("GET /api/retrieve/") {
        return match node.stored.get(id) {
            Some(data) => (200, "application/octet-stream", data.clone()),
            None => fail(404, "content not found"),
        };
    }
    match line {
        // The node answers 503 with the full list when a provider is down.
        "GET /health" => (503, json_type, json!({"status": "degraded", "timestamp": 1, "providers": [
            {"name": "ipfs", "healthy": false, "posture": "active", "latency_ms": null, "message": "probe failed"},
            {"name": "filecoin", "healthy": null, "posture": "not_in_testnet", "latency_ms": null, "message": "not_in_testnet"}
        ]}).to_string().into_bytes()),
        "GET /stats" => (200, json_type, json!({"remote_pinning_enabled": false, "timestamp": 1, "providers": [
            {"name": "ipfs", "posture": "active", "healthy": null, "stats": {"total_bytes": 9007199254740993_u64}}
        ]}).to_string().into_bytes()),
        _ => (404, "text/plain", Vec::new()),
    }
}

fn serve(stream: TcpStream, node: &Mutex<Node>) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let (mut length, mut token) = (0, false);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let header = header.trim().to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        token |= header.starts_with("authorization:");
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let line = line.trim().trim_end_matches(" HTTP/1.1").to_string();
    let (status, kind, out) = {
        let mut node = node.lock().unwrap();
        node.requests.push((line.clone(), serde_json::from_slice(&body).unwrap_or(Value::Null), token));
        answer(&mut node, &line, &body)
    };
    let mut stream = reader.into_inner();
    write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", out.len()).unwrap();
    stream.write_all(&out).unwrap();
}

fn start() -> (String, Arc<Mutex<Node>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let node = Arc::new(Mutex::new(Node::default()));
    let shared = node.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            serve(stream, &shared);
        }
    });
    (url, node)
}

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("storage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(folder: &Folder, url: Option<&str>, args: &[&str]) -> (i32, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrfcoin"));
    cmd.arg("--config").arg(folder.file("config.json")).args(["--json", "storage"]).args(args)
        .env("HOME", &folder.0)
        .env("RUST_LOG", "error")
        .env("WRFCOIN_OPERATOR_TOKEN", "sample-token") // secret-leak-ok: invented value; the test shows it is not sent
        .env_remove("WRFCOIN_STORAGE_API_URL");
    if let Some(url) = url {
        cmd.env("WRFCOIN_STORAGE_API_URL", url);
    }
    let out = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{args:?}: {text} {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code().unwrap(), value)
}

#[test]
fn a_binary_file_comes_back_byte_for_byte() {
    let (url, node) = start();
    let folder = Folder::new();
    let bytes: Vec<u8> = (0..=255u8).chain([0, 0xff, 0xfe, b'\n']).collect();
    std::fs::write(folder.file("in.bin"), &bytes).unwrap();

    let (code, out) = run(&folder, Some(&url), &["store", "--file", &folder.file("in.bin"), "ipfs"]);
    assert_eq!(code, 0, "{out}");
    let id = out["data"]["content_id"].as_str().expect("content id").to_string();
    assert_eq!(id, "ipfs:bafy0");
    assert_eq!(out["data"]["size"], bytes.len());

    let (code, out) = run(&folder, Some(&url), &["retrieve", &id, "--output", &folder.file("out.bin")]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(std::fs::read(folder.file("out.bin")).unwrap(), bytes);

    // The older spelling, hash then network, reaches the same content; without a file the bytes are base64.
    let (code, out) = run(&folder, Some(&url), &["retrieve", "bafy0", "ipfs"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["data"]["encoding"], "base64");
    assert_eq!(STANDARD.decode(out["data"]["data"].as_str().unwrap()).unwrap(), bytes);

    let node = node.lock().unwrap();
    assert_eq!(node.requests.len(), 3);
    assert_eq!(node.requests[0].1["content_type"], "application/octet-stream");
    assert!(node.requests.iter().all(|r| !r.2), "the node's token must not reach the storage node");
}

#[test]
fn text_is_shown_as_text_and_the_old_api_suffix_still_works() {
    let (url, node) = start();
    let folder = Folder::new();
    let (code, out) = run(&folder, Some(&format!("{url}/api/")), &["store", "héllo"]);
    assert_eq!(code, 0, "{out}");
    let (code, out) = run(&folder, Some(&url), &["retrieve", "ipfs:bafy0"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!((&out["data"]["encoding"], &out["data"]["data"]), (&json!("utf8"), &json!("héllo")));
    assert!(node.lock().unwrap().requests[0].1.get("provider").is_none(), "no network named: the node picks its default");
}

#[test]
fn an_existing_file_is_never_overwritten() {
    let (url, _node) = start();
    let folder = Folder::new();
    run(&folder, Some(&url), &["store", "new"]);
    std::fs::write(folder.file("keep"), "old").unwrap();
    let (code, out) = run(&folder, Some(&url), &["retrieve", "ipfs:bafy0", "--output", &folder.file("keep")]);
    assert_ne!(code, 0, "{out}");
    assert_eq!(std::fs::read_to_string(folder.file("keep")).unwrap(), "old");
}

#[test]
fn every_command_is_unavailable_when_no_node_is_configured() {
    let folder = Folder::new();
    for url in [None, Some("  ")] {
        for args in [&["list"][..], &["status"], &["capacity", "ipfs"], &["store", "x", "ipfs"], &["retrieve", "bafy0", "ipfs"]] {
            let (code, out) = run(&folder, url, args);
            assert_eq!(code, 7, "{args:?}: {out}");
            let text = out.to_string();
            assert!(text.contains("unavailable") && text.contains("WRFCOIN_STORAGE_API_URL"), "{args:?}: {text}");
        }
    }
}

#[test]
fn a_refused_store_is_sent_once_and_keeps_the_reason() {
    let (url, node) = start();
    let folder = Folder::new();
    let (code, out) = run(&folder, Some(&url), &["store", "x", "arweave"]);
    assert_eq!(code, 7, "{out}");
    assert!(out.to_string().contains("not in this testnet"), "{out}");
    assert_eq!(node.lock().unwrap().requests.len(), 1);

    let (code, out) = run(&folder, Some(&url), &["retrieve", "ipfs:missing"]);
    assert_eq!(code, 7, "{out}");
    assert!(out.to_string().contains("content not found"), "{out}");
}

#[test]
fn a_hash_without_a_network_and_a_contradiction_are_refused_before_any_request() {
    let (url, node) = start();
    let folder = Folder::new();
    for args in [&["retrieve", "bafy0"][..], &["retrieve", "ipfs:bafy0", "arweave"]] {
        assert_eq!(run(&folder, Some(&url), args).0, 6, "{args:?}");
    }
    assert!(node.lock().unwrap().requests.is_empty());
}

#[test]
fn list_status_and_capacity_say_what_the_node_says() {
    let (url, _node) = start();
    let folder = Folder::new();
    for args in [&["list"][..], &["status"]] {
        let (code, out) = run(&folder, Some(&url), args);
        assert_eq!(code, 0, "{out}");
        assert_eq!(out["data"]["status"], "degraded");
        assert_eq!(out["data"]["providers"].as_array().unwrap().len(), 2);
        assert_eq!(out["data"]["target"]["base_url"], url);
    }
    let (_, out) = run(&folder, Some(&url), &["status", "filecoin"]);
    assert_eq!(out["data"]["providers"], json!([{"name": "filecoin", "healthy": null, "posture": "not_in_testnet", "latency_ms": null, "message": "not_in_testnet"}]));
    let (code, _) = run(&folder, Some(&url), &["status", "sia"]);
    assert_eq!(code, 7);

    let (code, out) = run(&folder, Some(&url), &["capacity", "ipfs"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["data"]["capacity"], Value::Null, "the node publishes use, not a capacity");
    assert_eq!(out["data"]["usage"]["stats"]["total_bytes"], 9007199254740993_u64);
}

#[test]
fn an_address_that_carries_a_secret_is_refused_and_never_shown() {
    let (url, node) = start();
    let folder = Folder::new();
    let host = url.trim_start_matches("http://");
    // Put together here, so that no text in this file looks like a real login.
    let (user, word) = (["sample", "user"].join("-"), ["sample", "word"].join("-"));
    for address in [
        format!("http://{user}:{word}@{host}"),
        format!("http://{user}@{host}/api"),
        format!("http://:{word}@{host}"),
        format!("{url}/?key={word}"),
        format!("{url}/#{word}"),
        format!("ftp://{user}:{word}@{host}"),
        format!("{user}:{word}@host"),
    ] {
        for args in [&["list"][..], &["store", "x"], &["retrieve", "ipfs:bafy0"]] {
            let (code, out) = run(&folder, Some(&address), args);
            assert_eq!(code, 8, "{out}");
            let text = out.to_string();
            assert!(text.contains("WRFCOIN_STORAGE_API_URL"), "{text}");
            assert!(!text.contains(&user) && !text.contains(&word), "{text}");
        }
    }
    assert!(node.lock().unwrap().requests.is_empty());
}

#[test]
fn a_node_that_does_not_answer_is_a_connection_error_without_the_address() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (code, out) = run(&Folder::new(), Some(&format!("http://127.0.0.1:{port}/inner")), &["list"]);
    assert_eq!(code, 2, "{out}");
    assert!(!out.to_string().contains("/inner"), "{out}");
}
