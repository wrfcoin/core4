//! A node that answers with what the real handlers answered
//! (`contract-fixtures/launch-api-responses.json`) and checks transfers against bytes built
//! here from the spec, not with the kit's own code.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

pub const READER: &str = "mock-reader";
pub const CONTRIBUTOR: &str = "mock-contributor";

pub fn repo_file(path: &str) -> String {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

pub fn fixture(name: &str) -> Value {
    serde_json::from_str(&repo_file(&format!("contract-fixtures/{name}"))).unwrap()
}

fn responses() -> Vec<Value> {
    let all = fixture("launch-api-responses.json");
    all["responses"].as_array().unwrap().clone()
}

pub fn captured(name: &str) -> Value {
    responses()
        .into_iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub token: Option<String>,
    pub body: Value,
}

pub enum Reply {
    Json(u64, Value),
    Text(u64, String),
    Redirect(u64, String),
    Drop,
}

type Override = dyn Fn(&Request) -> Option<Reply> + Send + Sync;

pub struct MockNode {
    pub base_url: String,
    seen: Arc<Mutex<Vec<Request>>>,
}

impl MockNode {
    pub fn start() -> Self {
        Self::with(|_| None)
    }

    pub fn with(change: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (log, change): (_, Arc<Override>) = (seen.clone(), Arc::new(change));
        // Ends with the test process.
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, change) = (log.clone(), change.clone());
                std::thread::spawn(move || serve(stream, &log, &*change));
            }
        });
        MockNode { base_url, seen }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, log: &Mutex<Vec<Request>>, change: &Override) {
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split(' ').map(str::to_owned);
    let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
    let (mut token, mut length, mut chunked) = (None, 0usize, false);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let Some((name, value)) = header.trim().split_once(':') else {
            break;
        };
        match name.to_lowercase().as_str() {
            "authorization" => token = value.trim().strip_prefix("Bearer ").map(str::to_owned),
            "content-length" => length = value.trim().parse().unwrap(),
            "transfer-encoding" => chunked = true,
            _ => {},
        }
    }
    assert!(!chunked, "the node wants a length");
    let mut raw = vec![0; length];
    reader.read_exact(&mut raw).unwrap();
    let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let request = Request {
        method,
        path,
        token,
        body,
    };
    log.lock().unwrap().push(request.clone());
    let (status, extra, text) = match change(&request).unwrap_or_else(|| answer(&request)) {
        Reply::Json(status, body) => (status, String::new(), body.to_string()),
        Reply::Text(status, text) => (status, String::new(), text),
        Reply::Redirect(status, to) => (status, format!("location: {to}\r\n"), String::new()),
        Reply::Drop => return,
    };
    let _ = write!(
        &stream,
        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{text}",
        text.len()
    );
}

fn rank(role: Option<&str>) -> u8 {
    match role {
        Some(READER | "reader") => 1,
        Some(CONTRIBUTOR | "contributor") => 2,
        _ => 0,
    }
}

fn answer(request: &Request) -> Reply {
    let bare = |path: &str| path.split('?').next().unwrap().to_owned();
    let found = responses().into_iter().find(|r| {
        // Answers captured with another role (an operator sees more) are not what a kit user gets.
        matches!(
            r["role"].as_str(),
            Some("public" | "reader" | "contributor")
        ) && r["method"] == request.method.as_str()
            && bare(r["uri"].as_str().unwrap()) == bare(&request.path)
    });
    let Some(mut found) = found else {
        return Reply::Json(404, captured("block not found")["body"].clone());
    };
    if rank(request.token.as_deref()) < rank(found["role"].as_str()) {
        let (status, code) = if request.token.is_some() {
            (403, "FORBIDDEN")
        } else {
            (401, "UNAUTHORIZED")
        };
        return Reply::Json(
            status,
            json!({"ok": false, "data": null, "error": {"code": code, "message": code}}),
        );
    }
    if request.method == "POST" {
        found = captured(if verifies(&request.body) {
            "transfer"
        } else {
            "transfer refused"
        });
    }
    Reply::Json(found["status"].as_u64().unwrap(), found["body"].clone())
}

fn verifies(body: &Value) -> bool {
    let text = |key: &str| body[key].as_str().unwrap().to_owned();
    let mut message = b"wrfcoin_transparent_transfer_auth_v2".to_vec();
    for part in [
        "777".to_owned(),
        "testnet".to_owned(),
        text("from"),
        text("to"),
    ] {
        message.extend((part.len() as u32).to_le_bytes());
        message.extend(part.as_bytes());
    }
    message.extend(body["amount"].as_u64().unwrap().to_le_bytes());
    message.extend(text("nonce").parse::<u64>().unwrap().to_le_bytes());
    let key: [u8; 32] = hex::decode(text("auth_pubkey"))
        .unwrap()
        .try_into()
        .unwrap();
    let signature: [u8; 64] = hex::decode(text("auth_signature"))
        .unwrap()
        .try_into()
        .unwrap();
    body["transparent_opt_out"] == true
        && ed25519_dalek::VerifyingKey::from_bytes(&key)
            .unwrap()
            .verify_strict(&message, &ed25519_dalek::Signature::from_bytes(&signature))
            .is_ok()
}
