// Runs kb-graph-post against a fake server on a loopback socket. Synthetic data only.
// Helpers outside #[test] functions are test code too, but clippy.toml only exempts the tests themselves.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kb_graph_post::{Endpoint, Options, Report, Token, post_all};
use serde_json::Value;

const TOKEN: &str = "tok-synthetic-0123456789";
/// The commit of every batch of `batch_dir`: the position of the build.
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const EVIDENCE: &str = "ev-53eed437a4a179cc3a99a4f38974b1f49eb67ced3e42e8e85ea3716a4a797398";

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

/// What the fake server answers to the nth request.
#[derive(Clone)]
struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

fn ok(statuses: &[&str]) -> Answer {
    let items: Vec<String> = statuses
        .iter()
        .map(|s| format!(r#"{{"evidence_id":"{EVIDENCE}","status":"{s}"}}"#))
        .collect();
    Answer {
        status: 200,
        headers: Vec::new(),
        body: format!(
            r#"{{"schema":"ingest-response/v1","items":[{}]}}"#,
            items.join(",")
        ),
    }
}

/// The answer to `POST /v1/checkpoint`.
fn cursor(seq: u64, position: Option<&str>) -> Answer {
    let position = position.map_or_else(String::new, |p| format!(r#","position":"{p}""#));
    Answer {
        status: 200,
        headers: Vec::new(),
        body: format!(r#"{{"schema":"checkpoint-response/v1","seq":{seq}{position}}}"#),
    }
}

/// An ingest answer that carries the binding's cursor after the request: `position` is `None`
/// only for seq 0.
fn ok_at(statuses: &[&str], seq: u64, position: Option<&str>) -> Answer {
    let mut answer = ok(statuses);
    let cut = answer.body.rfind('}').expect("object");
    let position = position.map_or_else(String::new, |p| format!(r#","position":"{p}""#));
    answer
        .body
        .insert_str(cut, &format!(r#","checkpoint":{{"seq":{seq}{position}}}"#));
    answer
}

fn error(status: u16, code: &str, item: Option<u32>) -> Answer {
    let item = item.map_or_else(String::new, |i| format!(r#","item":{i}"#));
    Answer {
        status,
        headers: Vec::new(),
        body: format!(
            r#"{{"schema":"error/v1","error":{{"code":"{code}","message":"fixed text"{item}}}}}"#
        ),
    }
}

struct Server {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

fn read_request(stream: &mut TcpStream) -> Seen {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("request line");
    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    let mut authorization = None;
    let mut length = 0usize;
    loop {
        line.clear();
        reader.read_line(&mut line).expect("header");
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "authorization" => authorization = Some(value.trim().to_owned()),
                "content-length" => length = value.trim().parse().expect("length"),
                _ => {}
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).expect("body");
    Seen {
        path,
        authorization,
        body,
    }
}

/// Serves `answers` in order, one request per connection, then stops.
fn serve(answers: Vec<Answer>) -> Server {
    serve_with(answers, |_| {})
}

/// Like [`serve`], and calls `before_answer(n)` (from 0) after the nth request was read.
fn serve_with(answers: Vec<Answer>, before_answer: impl Fn(usize) + Send + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for (n, answer) in answers.into_iter().enumerate() {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            log.lock().expect("lock").push(read_request(&mut stream));
            before_answer(n);
            let mut head = format!(
                "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                answer.status,
                answer.body.len()
            );
            for (name, value) in &answer.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(answer.body.as_bytes());
        }
    });
    Server { url, seen }
}

impl Server {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("lock").clone()
    }
}

/// The manifest `kb-graph` writes: the commit of the directory and, when it verified one, the
/// commit it follows.
fn manifest_json(commit: &str, previous: Option<&str>) -> Value {
    let mut value = serde_json::json!({"schema": "kb-graph-manifest/v1", "commit": commit});
    if let Some(previous) = previous {
        value["previous"] = Value::String(previous.to_owned());
    }
    value
}

fn write_manifest(dir: &Path, value: &Value) {
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(value).expect("json"),
    )
    .expect("write");
}

/// A directory with no batches and a manifest: what `kb-graph` writes for a commit with no items.
fn empty_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write_manifest(dir.path(), &manifest_json(SHA, None));
    dir
}

/// A batch directory of `count` valid batches (the contract's own example, one item each), built
/// from `SHA` with no verified previous commit.
fn batch_dir(count: usize) -> tempfile::TempDir {
    batch_dir_after(count, None)
}

/// Like [`batch_dir`], and the manifest names `previous`.
fn batch_dir_after(count: usize, previous: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write_manifest(dir.path(), &manifest_json(SHA, previous));
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/v1/examples/ingest-request.json");
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(example).expect("read")).expect("json");
    let item = value["items"][0].clone();
    value["items"] = Value::Array(vec![item]);
    for n in 1..=count {
        // A different native id per batch, so the bytes differ.
        value["items"][0]["object"] = serde_json::json!({
            "type": "file", "native_id": format!("batch-{n}"), "revision": SHA
        });
        std::fs::write(
            dir.path().join(format!("batch-{n:04}.json")),
            serde_json::to_vec(&value).expect("json"),
        )
        .expect("write");
    }
    dir
}

fn options(dir: &Path, url: &str) -> Options {
    Options {
        dir: dir.to_owned(),
        endpoint: Endpoint::parse(url).expect("url"),
        token: token_from(TOKEN),
        timeout: Duration::from_secs(10),
        replace_position: None,
    }
}

fn replacing(dir: &Path, url: &str, stored: &str) -> Options {
    Options {
        replace_position: Some(stored.to_owned()),
        ..options(dir, url)
    }
}

fn token_from(value: &str) -> Token {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("token");
    std::fs::write(&path, format!("{value}\n")).expect("write");
    Token::from_file(&path).expect("token")
}

/// The JSON of `bytes` without its `checkpoint`, and the checkpoint.
fn split_checkpoint(bytes: &[u8]) -> (Value, Option<Value>) {
    let mut value: Value = serde_json::from_slice(bytes).expect("json");
    let checkpoint = value.as_object_mut().expect("object").remove("checkpoint");
    (value, checkpoint)
}

fn file_json(dir: &Path, n: usize) -> Value {
    let file = dir.join(format!("batch-{n:04}.json"));
    serde_json::from_slice(&std::fs::read(file).expect("read")).expect("json")
}

#[test]
fn every_batch_is_posted_in_order_under_the_cursor_and_only_the_last_advances_it() {
    let dir = batch_dir(3);
    let server = serve(vec![
        cursor(0, None),
        ok_at(&["created"], 0, None),
        ok_at(&["unchanged"], 0, None),
        ok_at(&["created"], 1, Some(SHA)),
    ]);
    let report = post_all(&options(dir.path(), &server.url)).expect("posted");
    assert_eq!(
        report,
        Report {
            batches: 3,
            items: 3,
            created: 2,
            unchanged: 1,
            cursor_seq: Some(1),
            already_at_commit: false,
        }
    );
    let seen = server.seen();
    assert_eq!(seen.len(), 4);
    for request in &seen {
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    // The cursor is read first, from its own path, with the contract's request.
    assert_eq!(seen[0].path, "/v1/checkpoint");
    let read: Value = serde_json::from_slice(&seen[0].body).expect("json");
    assert_eq!(read, serde_json::json!({"schema": "checkpoint-request/v1"}));
    for (n, request) in seen.iter().enumerate().skip(1) {
        assert_eq!(request.path, "/v1/ingest");
        // The file's content is sent as it is; only the checkpoint is added.
        let (body, checkpoint) = split_checkpoint(&request.body);
        assert_eq!(body, file_json(dir.path(), n));
        let expected = if n == 3 {
            serde_json::json!({"after": 0, "advance_to": SHA})
        } else {
            serde_json::json!({"after": 0})
        };
        assert_eq!(checkpoint, Some(expected), "batch {n}");
    }
}

#[test]
fn a_cursor_that_was_advanced_before_is_the_fence_of_every_batch() {
    let dir = batch_dir_after(2, Some(OTHER_SHA));
    let server = serve(vec![
        cursor(4, Some(OTHER_SHA)),
        ok_at(&["created"], 4, Some(OTHER_SHA)),
        ok_at(&["created"], 5, Some(SHA)),
    ]);
    let report = post_all(&options(dir.path(), &server.url)).expect("posted");
    assert_eq!(report.cursor_seq, Some(5));
    let seen = server.seen();
    assert_eq!(split_checkpoint(&seen[1].body).1.unwrap()["after"], 4);
    assert_eq!(
        split_checkpoint(&seen[2].body).1,
        Some(serde_json::json!({"after": 4, "advance_to": SHA}))
    );
}

#[test]
fn a_cursor_already_at_this_commit_is_posted_again_fence_only_and_not_advanced() {
    // Posting again refreshes the permission checks and claims; the cursor stays where it is.
    let dir = batch_dir(2);
    let server = serve(vec![
        cursor(3, Some(SHA)),
        ok_at(&["unchanged"], 3, Some(SHA)),
        ok_at(&["unchanged"], 3, Some(SHA)),
    ]);
    let report = post_all(&options(dir.path(), &server.url)).expect("posted again");
    assert_eq!(
        report,
        Report {
            batches: 2,
            items: 2,
            created: 0,
            unchanged: 2,
            cursor_seq: Some(3),
            already_at_commit: true,
        }
    );
    let seen = server.seen();
    assert_eq!(seen.len(), 3);
    for request in &seen[1..] {
        assert_eq!(
            split_checkpoint(&request.body).1,
            Some(serde_json::json!({"after": 3}))
        );
    }
}

#[test]
fn a_cursor_that_moves_although_none_was_asked_for_stops_a_repost() {
    let dir = batch_dir(1);
    let server = serve(vec![
        cursor(3, Some(SHA)),
        ok_at(&["unchanged"], 4, Some(SHA)),
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("stopped")
        .to_string();
    assert!(err.contains("does not match"), "{err}");
}

#[test]
fn a_single_batch_is_fence_and_advance_in_one_request() {
    let dir = batch_dir(1);
    let server = serve(vec![cursor(0, None), ok_at(&["created"], 1, Some(SHA))]);
    post_all(&options(dir.path(), &server.url)).expect("posted");
    assert_eq!(
        split_checkpoint(&server.seen()[1].body).1,
        Some(serde_json::json!({"after": 0, "advance_to": SHA}))
    );
}

#[test]
fn a_response_without_a_checkpoint_stops_the_run_before_the_next_batch() {
    let dir = batch_dir(3);
    // An older server ignores the field and answers as it always did.
    let server = serve(vec![cursor(0, None), ok(&["created"]), ok(&["created"])]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("stopped")
        .to_string();
    assert!(err.contains("batch-0001.json"), "{err}");
    assert!(err.contains("no checkpoint"), "{err}");
    assert!(err.contains("without the fence"), "{err}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        server.seen().len(),
        2,
        "the cursor and the first batch only"
    );
}

#[test]
fn a_checkpoint_that_is_not_the_one_asked_for_stops_the_run() {
    // The last batch must answer seq after + 1 and the position that was sent.
    for wrong in [
        ok_at(&["created"], 0, None),
        ok_at(&["created"], 2, Some(SHA)),
        ok_at(&["created"], 1, Some(OTHER_SHA)),
    ] {
        let dir = batch_dir(1);
        let server = serve(vec![cursor(0, None), wrong]);
        let err = post_all(&options(dir.path(), &server.url))
            .expect_err("stopped")
            .to_string();
        assert!(err.contains("does not match"), "{err}");
    }
    // An intermediate batch must leave the cursor where it was.
    let dir = batch_dir(2);
    let server = serve(vec![cursor(0, None), ok_at(&["created"], 1, Some(SHA))]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("stopped")
        .to_string();
    assert!(err.contains("does not match"), "{err}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(server.seen().len(), 2);
}

#[test]
fn a_409_without_an_item_means_another_writer_moved_the_cursor_and_nothing_was_written() {
    let dir = batch_dir(3);
    let server = serve(vec![
        cursor(0, None),
        ok_at(&["created"], 0, None),
        error(409, "conflict", None),
        ok(&["created"]),
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("conflict")
        .to_string();
    assert!(err.contains("batch-0002.json"), "{err}");
    assert!(err.contains("another writer advanced the cursor"), "{err}");
    assert!(
        err.contains("previous run of yours that is still in progress"),
        "{err}"
    );
    assert!(err.contains("nothing of this batch was written"), "{err}");
    assert!(err.contains("reads the cursor again"), "{err}");
    assert!(err.contains("1 of 3 batches were accepted"), "{err}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(server.seen().len(), 3, "the third batch was never sent");
}

#[test]
fn a_cursor_the_service_refuses_to_give_stops_before_any_batch() {
    let dir = batch_dir(1);
    let server = serve(vec![error(403, "forbidden", None), ok(&["created"])]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("refused")
        .to_string();
    assert!(err.contains("403 forbidden"), "{err}");
    assert!(err.contains("cursor"), "{err}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(server.seen().len(), 1);
}

#[test]
fn an_answer_to_the_cursor_request_that_is_not_a_checkpoint_response_is_an_error() {
    let dir = batch_dir(1);
    let server = serve(vec![Answer {
        status: 200,
        headers: Vec::new(),
        body: r#"{"schema":"checkpoint-response/v1","seq":1}"#.to_owned(),
    }]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("invalid")
        .to_string();
    assert!(err.contains("not checkpoint-response/v1"), "{err}");
}

/// Resume after a crash: the batches accepted before it were written without advancing the
/// cursor, so the next run reads the same cursor, sends them again (`unchanged`) and advances
/// once, with the last batch.
#[test]
fn a_run_that_stopped_midway_is_resumed_by_sending_everything_again_and_advancing_once() {
    let dir = batch_dir(3);
    let first = serve(vec![
        cursor(0, None),
        ok_at(&["created"], 0, None),
        ok_at(&["created"], 0, None),
        Answer {
            status: 503,
            headers: Vec::new(),
            body: "busy".to_owned(),
        },
    ]);
    post_all(&options(dir.path(), &first.url)).expect_err("crashed");
    // The two batches that were accepted were fence-only: the cursor cannot have moved.
    let sent = first.seen();
    assert_eq!(sent.len(), 4);
    for request in &sent[1..3] {
        let (_, checkpoint) = split_checkpoint(&request.body);
        assert_eq!(checkpoint, Some(serde_json::json!({"after": 0})));
    }

    // The cursor did not move, so the second run is the same as a cold one, with every batch
    // that was accepted before coming back unchanged.
    let second = serve(vec![
        cursor(0, None),
        ok_at(&["unchanged"], 0, None),
        ok_at(&["unchanged"], 0, None),
        ok_at(&["created"], 1, Some(SHA)),
    ]);
    let report = post_all(&options(dir.path(), &second.url)).expect("resumed");
    assert_eq!(
        (report.batches, report.unchanged, report.created),
        (3, 2, 1)
    );
    let advances: Vec<Value> = second.seen()[1..]
        .iter()
        .filter_map(|r| split_checkpoint(&r.body).1)
        .filter(|c| c.get("advance_to").is_some())
        .collect();
    assert_eq!(advances.len(), 1, "advanced exactly once");
    assert_eq!(advances[0]["after"], 0);
}

#[test]
fn a_batch_file_that_carries_a_checkpoint_of_its_own_sends_nothing() {
    let dir = batch_dir(2);
    edit_batch(dir.path(), 2, |v| {
        v["checkpoint"] = serde_json::json!({"after": 7});
    });
    assert!(post_nothing_on(dir.path()).contains("checkpoint"));
}

#[test]
fn a_directory_that_is_not_one_commit_sends_nothing() {
    // Two commits in one directory: the position would name only one of them.
    let dir = batch_dir(2);
    edit_batch(dir.path(), 2, |v| {
        v["items"][0]["object"]["revision"] = Value::String(OTHER_SHA.to_owned());
    });
    let err = post_nothing_on(dir.path());
    assert!(
        err.contains("batch-0002.json") && err.contains("revision"),
        "{err}"
    );

    // An item that is not code has no commit to be the position.
    let dir = batch_dir(1);
    edit_batch(dir.path(), 1, |v| {
        v["items"][0]["object"] =
            serde_json::json!({"type": "issue", "native_id": "42", "revision": "3"});
    });
    let err = post_nothing_on(dir.path());
    assert!(
        err.contains("batch-0001.json") && err.contains("commit"),
        "{err}"
    );
}

#[test]
fn a_refused_batch_stops_the_run_and_the_message_says_where() {
    let dir = batch_dir(3);
    let server = serve(vec![
        cursor(0, None),
        ok_at(&["created"], 0, None),
        error(409, "conflict", Some(0)),
        ok(&["created"]),
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("refused")
        .to_string();
    assert!(err.contains("batch-0002.json"), "{err}");
    assert!(err.contains("409 conflict, item 0"), "{err}");
    assert!(err.contains("1 of 3 batches were accepted"), "{err}");
    assert!(err.contains("none of its items were written"), "{err}");
    assert!(!err.contains(TOKEN), "{err}");
    // The third batch was never sent.
    assert_eq!(server.seen().len(), 3);
}

#[test]
fn an_answer_that_is_not_an_error_record_is_still_a_refusal_with_its_status() {
    let dir = batch_dir(1);
    let server = serve(vec![
        cursor(0, None),
        Answer {
            status: 503,
            headers: Vec::new(),
            body: "busy".to_owned(),
        },
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("refused")
        .to_string();
    assert!(err.contains("503"), "{err}");
    // Not an error/v1 answer: it may come from a proxy, so the batch may have been applied.
    assert!(err.contains("may or may not have been applied"), "{err}");
    assert!(!err.contains("none of its items"), "{err}");
    assert!(
        !err.contains("busy"),
        "the body of an unknown answer is not echoed: {err}"
    );
}

#[test]
fn a_redirect_is_not_followed_so_the_token_stays_with_the_configured_host() {
    let dir = batch_dir(1);
    let elsewhere = serve(vec![cursor(0, None)]);
    let server = serve(vec![Answer {
        status: 307,
        headers: vec![("Location", format!("{}/v1/checkpoint", elsewhere.url))],
        body: String::new(),
    }]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("redirect")
        .to_string();
    assert!(err.contains("307"), "{err}");
    std::thread::sleep(Duration::from_millis(200));
    assert!(elsewhere.seen().is_empty());
}

#[test]
fn a_wrong_number_of_results_after_the_cursor_advanced_says_to_check_the_service() {
    let dir = batch_dir(1);
    let server = serve(vec![
        cursor(0, None),
        ok_at(&["created", "created"], 1, Some(SHA)),
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("mismatch")
        .to_string();
    assert!(err.contains("2 results for 1 items"), "{err}");
    // The cursor moved with this batch, so posting again would not verify it again.
    assert!(
        err.contains("do not post again before the service is checked"),
        "{err}"
    );
    assert!(err.contains("already advanced"), "{err}");
}

#[test]
fn a_wrong_number_of_results_before_the_last_batch_can_be_posted_again() {
    let dir = batch_dir(2);
    let server = serve(vec![
        cursor(0, None),
        ok_at(&["created", "created"], 0, None),
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("mismatch")
        .to_string();
    assert!(err.contains("2 results for 1 items"), "{err}");
    assert!(err.contains("post the same directory again"), "{err}");
}

#[test]
fn a_redirect_from_ingest_is_not_followed_either() {
    let dir = batch_dir(1);
    let elsewhere = serve(vec![ok_at(&["created"], 1, Some(SHA))]);
    let server = serve(vec![
        cursor(0, None),
        Answer {
            status: 307,
            headers: vec![("Location", format!("{}/v1/ingest", elsewhere.url))],
            body: String::new(),
        },
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("redirect")
        .to_string();
    assert!(err.contains("307"), "{err}");
    std::thread::sleep(Duration::from_millis(200));
    assert!(elsewhere.seen().is_empty());
}

#[test]
fn a_cursor_endpoint_that_is_not_found_says_the_service_may_be_too_old() {
    for answer in [
        error(404, "not_found", None),
        Answer {
            status: 404,
            headers: Vec::new(),
            body: "not found".to_owned(),
        },
    ] {
        let dir = batch_dir(1);
        let server = serve(vec![answer, ok(&["created"])]);
        let err = post_all(&options(dir.path(), &server.url))
            .expect_err("refused")
            .to_string();
        assert!(err.contains("404"), "{err}");
        assert!(err.contains("too old for sync cursors"), "{err}");
        assert!(err.contains("#135"), "{err}");
        assert!(err.contains("nothing was posted"), "{err}");
    }
}

#[test]
fn a_batch_file_too_large_to_carry_its_checkpoint_sends_nothing() {
    // Valid JSON padded to just under the limit: the checkpoint that is added would not fit.
    let dir = batch_dir(2);
    let path = dir.path().join("batch-0002.json");
    let mut bytes = std::fs::read(&path).expect("read");
    let room = usize::try_from(kb_graph_post::MAX_BATCH_BYTES).expect("fits") - 10;
    bytes.resize(room, b' ');
    std::fs::write(&path, bytes).expect("write");
    let err = post_nothing_on(dir.path());
    assert!(err.contains("batch-0002.json"), "{err}");
    assert!(err.contains("8 MiB") && err.contains("checkpoint"), "{err}");
}

#[test]
fn a_200_that_is_not_an_ingest_response_is_an_error() {
    let dir = batch_dir(1);
    let server = serve(vec![
        cursor(0, None),
        Answer {
            status: 200,
            headers: Vec::new(),
            body: r#"{"hello":"world"}"#.to_owned(),
        },
    ]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("not a response")
        .to_string();
    assert!(err.contains("not ingest-response/v1"), "{err}");
    assert!(err.contains("posting it again is safe"), "{err}");
}

#[test]
fn a_server_that_is_not_there_is_an_error_that_says_posting_again_is_safe() {
    let dir = batch_dir(1);
    // Bind and drop to get a port nobody listens on.
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let err = post_all(&options(dir.path(), &format!("http://127.0.0.1:{port}")))
        .expect_err("down")
        .to_string();
    // The cursor is read before any batch, so that is where it fails.
    assert!(err.contains("the sync cursor"), "{err}");
    assert!(err.contains("Nothing was posted"), "{err}");
    assert!(!err.contains(TOKEN), "{err}");
}

fn post_nothing_on(dir: &Path) -> String {
    // A server that would answer; it must see nothing.
    let server = serve(vec![ok(&["created"])]);
    let err = post_all(&options(dir, &server.url))
        .expect_err("refused")
        .to_string();
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.seen().is_empty(), "something was sent: {err}");
    err
}

#[test]
fn a_directory_with_anything_but_batch_files_sends_nothing() {
    let dir = batch_dir(2);
    std::fs::write(dir.path().join("notes.txt"), "x").expect("write");
    assert!(post_nothing_on(dir.path()).contains("not a batch-<number>.json"));
}

#[test]
fn an_invalid_batch_sends_nothing_even_when_the_first_is_fine() {
    let dir = batch_dir(2);
    std::fs::write(
        dir.path().join("batch-0002.json"),
        r#"{"schema":"ingest-request/v1","items":[]}"#,
    )
    .expect("write");
    assert!(post_nothing_on(dir.path()).contains("batch-0002.json"));
}

/// Posts `dir` while `change` alters the directory as the first batch is in flight, so after
/// validation and before the second batch. Returns the error and what the server saw.
fn post_with_change_after_first(
    dir: &tempfile::TempDir,
    change: impl Fn(&Path) + Send + 'static,
) -> (String, Vec<Seen>) {
    let path = dir.path().to_owned();
    let server = serve_with(
        vec![
            cursor(0, None),
            ok_at(&["created"], 0, None),
            ok_at(&["created"], 0, None),
            ok_at(&["created"], 1, Some(SHA)),
        ],
        move |n| {
            // The cursor is request 0; the first batch is request 1.
            if n == 1 {
                change(&path);
            }
        },
    );
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("refused")
        .to_string();
    std::thread::sleep(Duration::from_millis(100));
    (err, server.seen())
}

#[test]
fn a_batch_changed_after_validation_is_refused_and_nothing_after_it_is_posted() {
    let dir = batch_dir(3);
    let (err, seen) = post_with_change_after_first(&dir, |path| {
        // Still a valid batch, so only the digest can tell.
        let file = path.join("batch-0002.json");
        let text = std::fs::read_to_string(&file).expect("read");
        std::fs::write(&file, text.replace("batch-2", "batch-X")).expect("write");
    });
    assert!(err.contains("batch-0002.json"), "{err}");
    assert!(err.contains("changed"), "{err}");
    assert!(err.contains("1 of 3 batches were accepted"), "{err}");
    assert!(err.contains("build it again with kb-graph"), "{err}");
    assert!(!err.contains("post the same directory again"), "{err}");
    assert_eq!(seen.len(), 2, "the cursor and the first batch only");
}

#[test]
fn a_batch_removed_after_validation_is_refused_and_nothing_after_it_is_posted() {
    let dir = batch_dir(3);
    let (err, seen) = post_with_change_after_first(&dir, |path| {
        std::fs::remove_file(path.join("batch-0002.json")).expect("remove");
    });
    assert!(err.contains("batch-0002.json"), "{err}");
    assert!(err.contains("1 of 3 batches were accepted"), "{err}");
    assert!(err.contains("once the file can be read"), "{err}");
    assert_eq!(seen.len(), 2);
}

#[test]
fn a_batch_grown_over_the_limit_after_validation_is_refused() {
    let dir = batch_dir(2);
    let (err, seen) = post_with_change_after_first(&dir, |path| {
        let big = vec![b' '; usize::try_from(kb_graph_post::MAX_BATCH_BYTES).expect("fits") + 1];
        std::fs::write(path.join("batch-0002.json"), big).expect("write");
    });
    assert!(err.contains("batch-0002.json"), "{err}");
    assert!(err.contains("8 MiB"), "{err}");
    assert!(err.contains("build it again with kb-graph"), "{err}");
    assert_eq!(seen.len(), 2);
}

#[test]
fn an_empty_directory_is_a_success_with_no_request() {
    let empty = empty_dir();
    let server = serve(vec![ok(&["created"])]);
    let report = post_all(&options(empty.path(), &server.url)).expect("nothing to post");
    assert_eq!(report, Report::default());
    std::thread::sleep(Duration::from_millis(100));
    assert!(server.seen().is_empty());
}

#[test]
fn a_symlinked_batch_or_a_symlinked_directory_is_refused() {
    let dir = batch_dir(1);
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let real = elsewhere.path().join("real.json");
    let target = dir.path().join("batch-0001.json");
    std::fs::rename(&target, &real).expect("rename");
    std::os::unix::fs::symlink(&real, &target).expect("symlink");
    assert!(post_nothing_on(dir.path()).contains("batch-0001.json"));

    let real_dir = batch_dir(1);
    let link = elsewhere.path().join("link");
    std::os::unix::fs::symlink(real_dir.path(), &link).expect("symlink");
    assert!(post_nothing_on(&link).contains("symlink"));
}

/// Rewrites batch `n` of `dir` with `change` applied to its JSON.
fn edit_batch(dir: &Path, n: usize, change: impl FnOnce(&mut Value)) {
    let path = dir.join(format!("batch-{n:04}.json"));
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
    change(&mut value);
    std::fs::write(path, serde_json::to_vec(&value).expect("json")).expect("write");
}

#[test]
fn what_the_service_rejects_is_found_before_the_first_request() {
    let dir = batch_dir(2);
    edit_batch(dir.path(), 2, |v| {
        v["items"][0]["content"] = Value::String("a\u{0}b".to_owned());
    });
    let err = post_nothing_on(dir.path());
    assert!(
        err.contains("batch-0002.json") && err.contains("NUL"),
        "{err}"
    );

    let dir = batch_dir(2);
    edit_batch(dir.path(), 2, |v| {
        v["items"][0]["relations"] = serde_json::json!([{
            "from": {"kind": "file", "id": "a.rs"},
            "to": {"kind": "symbol", "id": "a.rs::f"},
            "type": "calls",
            "location": {"path": "a.rs", "line_start": 2147483648u64, "line_end": 2147483648u64,
                         "revision": "a".repeat(40)},
            "resolution": "resolved",
            "confidence": 1
        }]);
    });
    let err = post_nothing_on(dir.path());
    assert!(
        err.contains("batch-0002.json") && err.contains("line number"),
        "{err}"
    );
}

#[test]
fn a_token_file_takes_its_first_line_even_when_the_limit_cuts_a_later_character() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("token");
    let mut bytes = format!("{TOKEN}\n").into_bytes();
    bytes.extend("é".repeat(600).into_bytes());
    std::fs::write(&path, bytes).expect("write");
    assert!(Token::from_file(&path).is_ok());
}

#[test]
fn a_fifo_is_not_a_token_file_and_does_not_hang() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("fifo");
    let made = Command::new("mkfifo").arg(&path).status().expect("mkfifo");
    assert!(made.success());
    assert!(Token::from_file(&path).is_err());
}

#[test]
fn batch_numbers_sort_as_numbers() {
    let dir = batch_dir(1);
    let first = dir.path().join("batch-0001.json");
    let bytes = std::fs::read(&first).expect("read");
    std::fs::rename(&first, dir.path().join("batch-9.json")).expect("rename");
    std::fs::write(dir.path().join("batch-10.json"), &bytes).expect("write");
    let server = serve(vec![
        cursor(0, None),
        ok_at(&["created"], 0, None),
        ok_at(&["created"], 1, Some(SHA)),
    ]);
    post_all(&options(dir.path(), &server.url)).expect("posted");
    let seen = server.seen();
    let expected: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(split_checkpoint(&seen[1].body).0, expected);
    assert_eq!(seen.len(), 3);
}

fn kb_graph_post(dir: &Path, url: &str, extra: &[&str], envs: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kb-graph-post"))
        .arg(dir)
        .args(["--url", url])
        .args(extra)
        .env_clear()
        .envs(envs.iter().copied())
        .output()
        .expect("run")
}

fn token_file() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("token");
    std::fs::write(&path, format!("{TOKEN}\n")).expect("write");
    (dir, path)
}

#[test]
fn the_binary_reads_the_token_from_a_file_and_prints_a_summary() {
    let dir = batch_dir(1);
    let server = serve(vec![cursor(0, None), ok_at(&["created"], 1, Some(SHA))]);
    let (_keep, path) = token_file();
    let out = kb_graph_post(
        dir.path(),
        &server.url,
        &["--token-file", path.to_str().expect("utf8")],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    let summary: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(summary["created"], 1);
    assert_eq!(summary["batches"], 1);
    assert_eq!(summary["checkpoint_seq"], 1);
    assert_eq!(summary["already_at_commit"], false);
    assert_eq!(
        server.seen()[0].authorization.as_deref(),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[test]
fn the_binary_reads_the_token_from_the_named_environment_variable() {
    let dir = batch_dir(1);
    let server = serve(vec![cursor(0, None), ok_at(&["unchanged"], 1, Some(SHA))]);
    let out = kb_graph_post(
        dir.path(),
        &server.url,
        &["--token-env", "MY_KB_TOKEN"],
        &[("MY_KB_TOKEN", TOKEN)],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        server.seen()[0].authorization.as_deref(),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[test]
fn a_token_cannot_be_given_as_an_argument_and_one_source_is_required() {
    let dir = batch_dir(1);
    let unused = "http://127.0.0.1:9";
    for extra in [vec!["--token", TOKEN], vec![]] {
        let out = kb_graph_post(dir.path(), unused, &extra, &[]);
        assert_eq!(out.status.code(), Some(2), "{extra:?}");
    }
    let (_keep, path) = token_file();
    let path = path.to_str().expect("utf8");
    let out = kb_graph_post(
        dir.path(),
        unused,
        &["--token-file", path, "--token-env", "X"],
        &[("X", TOKEN)],
    );
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn plain_http_to_a_non_loopback_host_is_refused_before_any_connection_and_without_the_token() {
    let dir = batch_dir(1);
    let out = kb_graph_post(
        dir.path(),
        "http://kb.example.invalid",
        &["--token-env", "T"],
        &[("T", TOKEN)],
    );
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("loopback"), "{stderr}");
    assert!(!stderr.contains(TOKEN));
    assert!(!String::from_utf8_lossy(&out.stdout).contains(TOKEN));
}

#[test]
fn a_missing_or_empty_token_source_is_a_clear_error_that_never_shows_a_value() {
    let dir = batch_dir(1);
    let url = "http://127.0.0.1:9";
    let out = kb_graph_post(dir.path(), url, &["--token-env", "NOT_SET"], &[]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("$NOT_SET: is not set"));
    let out = kb_graph_post(dir.path(), url, &["--token-env", "E"], &[("E", "  ")]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("holds no token"));
    let out = kb_graph_post(
        dir.path(),
        url,
        &["--token-file", "/nonexistent/token"],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    let out = kb_graph_post(
        dir.path(),
        url,
        &["--token-file", dir.path().to_str().expect("utf8")],
        &[],
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a regular file"));
}

#[test]
fn the_binary_says_it_posted_again_without_advancing_when_the_cursor_is_at_this_build() {
    let dir = batch_dir(1);
    let server = serve(vec![
        cursor(3, Some(SHA)),
        ok_at(&["unchanged"], 3, Some(SHA)),
    ]);
    let (_keep, path) = token_file();
    let out = kb_graph_post(
        dir.path(),
        &server.url,
        &["--token-file", path.to_str().expect("utf8")],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("already at this commit") && stderr.contains("not advanced"),
        "{stderr}"
    );
    let summary: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(summary["already_at_commit"], true);
    assert_eq!(summary["batches"], 1);
    assert_eq!(summary["unchanged"], 1);
    assert_eq!(summary["checkpoint_seq"], 3);
}

#[test]
fn the_binary_says_the_cursor_was_not_advanced_for_an_empty_directory() {
    let empty = empty_dir();
    let (_keep, path) = token_file();
    let out = kb_graph_post(
        empty.path(),
        "http://127.0.0.1:9",
        &["--token-file", path.to_str().expect("utf8")],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cursor was not advanced"), "{stderr}");
    let summary: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(summary["checkpoint_seq"], Value::Null);
}

// ---- The manifest and the rule that keeps a cursor from moving back (#138) ----

/// What the run must say when it refuses to move the cursor: the stored position, and both ways
/// out.
fn assert_rewind_refusal(err: &str, stored: &str) {
    assert!(err.contains(&format!("stored position {stored}")), "{err}");
    assert!(err.contains("--previous"), "{err}");
    assert!(
        err.contains(&format!("--replace-position {stored}")),
        "{err}"
    );
    assert!(err.contains("force push"), "{err}");
}

/// Posts `dir` to a server whose cursor is `(seq, position)`, and returns the error. Only the
/// cursor read may have reached the server.
fn refused_at(dir: &Path, seq: u64, position: &str) -> String {
    let server = serve(vec![cursor(seq, Some(position)), ok(&["created"])]);
    let err = post_all(&options(dir, &server.url))
        .expect_err("refused")
        .to_string();
    std::thread::sleep(Duration::from_millis(100));
    let seen = server.seen();
    assert_eq!(seen.len(), 1, "only the cursor was read: {err}");
    assert_eq!(seen[0].path, "/v1/checkpoint");
    err
}

#[test]
fn a_manifest_is_required_and_nothing_is_sent_without_one() {
    let dir = batch_dir(1);
    std::fs::remove_file(dir.path().join("manifest.json")).expect("remove");
    let err = post_nothing_on(dir.path());
    assert!(err.contains("manifest.json"), "{err}");
    assert!(err.contains("kb-graph"), "{err}");

    // An empty directory is not a build either.
    let empty = tempfile::tempdir().expect("tempdir");
    assert!(post_nothing_on(empty.path()).contains("manifest.json"));
}

#[test]
fn a_manifest_that_breaks_its_schema_sends_nothing() {
    let upper = SHA.to_uppercase();
    let v1 = "kb-graph-manifest/v1";
    let cases: Vec<(&str, Value)> = vec![
        (
            "schema",
            serde_json::json!({"schema": "kb-graph-manifest/v2", "commit": SHA}),
        ),
        ("no schema", serde_json::json!({"commit": SHA})),
        ("no commit", serde_json::json!({"schema": v1})),
        ("commit name", manifest_json("main", None)),
        ("commit short", manifest_json(&SHA[..12], None)),
        ("commit upper", manifest_json(&upper, None)),
        ("previous name", manifest_json(SHA, Some("HEAD~1"))),
        ("previous upper", manifest_json(SHA, Some(&upper))),
        (
            "previous null",
            serde_json::json!({"schema": v1, "commit": SHA, "previous": null}),
        ),
        (
            "extra field",
            serde_json::json!({"schema": v1, "commit": SHA, "extra": 1}),
        ),
    ];
    for (what, manifest) in cases {
        let dir = batch_dir(1);
        write_manifest(dir.path(), &manifest);
        let err = post_nothing_on(dir.path());
        assert!(err.contains("manifest.json"), "{what}: {err}");
    }
    // Not JSON, and not an object.
    for text in ["", "not json", "[]", "\"x\""] {
        let dir = batch_dir(1);
        std::fs::write(dir.path().join("manifest.json"), text).expect("write");
        assert!(
            post_nothing_on(dir.path()).contains("manifest.json"),
            "{text}"
        );
    }
}

#[test]
fn a_manifest_that_is_a_symlink_or_too_large_is_refused() {
    let dir = batch_dir(1);
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let real = elsewhere.path().join("real.json");
    let target = dir.path().join("manifest.json");
    std::fs::rename(&target, &real).expect("rename");
    std::os::unix::fs::symlink(&real, &target).expect("symlink");
    assert!(post_nothing_on(dir.path()).contains("manifest.json"));

    let dir = batch_dir(1);
    std::fs::write(dir.path().join("manifest.json"), vec![b' '; 64 * 1024]).expect("write");
    assert!(post_nothing_on(dir.path()).contains("manifest.json"));
}

#[test]
fn a_manifest_commit_that_is_not_the_commit_of_the_items_sends_nothing() {
    let dir = batch_dir(2);
    write_manifest(dir.path(), &manifest_json(OTHER_SHA, None));
    let err = post_nothing_on(dir.path());
    assert!(err.contains("manifest.json"), "{err}");
    assert!(err.contains(SHA) && err.contains(OTHER_SHA), "{err}");
}

#[test]
fn a_cursor_at_the_previous_commit_of_the_manifest_is_advanced() {
    let dir = batch_dir_after(2, Some(OTHER_SHA));
    let server = serve(vec![
        cursor(4, Some(OTHER_SHA)),
        ok_at(&["created"], 4, Some(OTHER_SHA)),
        ok_at(&["created"], 5, Some(SHA)),
    ]);
    let report = post_all(&options(dir.path(), &server.url)).expect("posted");
    assert_eq!(report.cursor_seq, Some(5));
    assert!(!report.already_at_commit);
    assert_eq!(
        split_checkpoint(&server.seen()[2].body).1,
        Some(serde_json::json!({"after": 4, "advance_to": SHA}))
    );
}

#[test]
fn a_cursor_with_no_position_accepts_a_build_with_or_without_previous() {
    for previous in [None, Some(OTHER_SHA)] {
        let dir = batch_dir_after(1, previous);
        let server = serve(vec![cursor(0, None), ok_at(&["created"], 1, Some(SHA))]);
        post_all(&options(dir.path(), &server.url)).expect("posted");
    }
}

#[test]
fn a_cursor_at_the_commit_of_the_build_is_a_fence_only_repost_whatever_previous_says() {
    for previous in [None, Some(OTHER_SHA)] {
        let dir = batch_dir_after(1, previous);
        let server = serve(vec![
            cursor(3, Some(SHA)),
            ok_at(&["unchanged"], 3, Some(SHA)),
        ]);
        let report = post_all(&options(dir.path(), &server.url)).expect("posted again");
        assert!(report.already_at_commit);
    }
}

#[test]
fn an_older_build_is_refused_before_any_ingest_request() {
    // The cursor is at B. The directory is A's, whose previous is not B.
    let other = "cccccccccccccccccccccccccccccccccccccccc";
    let dir = batch_dir_after(2, Some(other));
    let err = refused_at(dir.path(), 2, OTHER_SHA);
    assert_rewind_refusal(&err, OTHER_SHA);
    assert!(
        err.contains(&format!(
            "manifest says it follows {other}, not {OTHER_SHA}"
        )),
        "{err}"
    );
    assert!(
        err.contains(&format!(
            "from a descendant of {OTHER_SHA} with `--previous {OTHER_SHA}`"
        )),
        "{err}"
    );
}

#[test]
fn a_build_with_no_verified_previous_is_refused_when_the_cursor_is_elsewhere() {
    let dir = batch_dir(1);
    let err = refused_at(dir.path(), 7, OTHER_SHA);
    assert_rewind_refusal(&err, OTHER_SHA);
    assert!(err.contains("manifest has no previous"), "{err}");
    assert!(err.contains("could not verify ancestry"), "{err}");
    assert!(err.contains("kb-graph summary"), "{err}");
}

#[test]
fn replace_position_moves_the_cursor_when_it_equals_the_stored_position() {
    let dir = batch_dir(2);
    let server = serve(vec![
        cursor(7, Some(OTHER_SHA)),
        ok_at(&["created"], 7, Some(OTHER_SHA)),
        ok_at(&["created"], 8, Some(SHA)),
    ]);
    let report = post_all(&replacing(dir.path(), &server.url, OTHER_SHA)).expect("replaced");
    assert_eq!(report.cursor_seq, Some(8));
    // Still fenced with the seq that was read, so a writer that moved it since is not clobbered.
    assert_eq!(
        split_checkpoint(&server.seen()[2].body).1,
        Some(serde_json::json!({"after": 7, "advance_to": SHA}))
    );
}

#[test]
fn replace_position_that_is_not_the_stored_position_is_refused_before_any_ingest_request() {
    let dir = batch_dir(1);
    let stale = "dddddddddddddddddddddddddddddddddddddddd";
    let server = serve(vec![cursor(7, Some(OTHER_SHA)), ok(&["created"])]);
    let err = post_all(&replacing(dir.path(), &server.url, stale))
        .expect_err("refused")
        .to_string();
    assert!(
        err.contains(&format!("stored position {OTHER_SHA}")),
        "{err}"
    );
    assert!(err.contains(stale), "{err}");
    assert!(err.contains("--replace-position"), "{err}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(server.seen().len(), 1);
}

#[test]
fn replace_position_is_refused_when_the_cursor_has_no_position() {
    let dir = batch_dir(1);
    let server = serve(vec![cursor(0, None), ok(&["created"])]);
    let err = post_all(&replacing(dir.path(), &server.url, OTHER_SHA))
        .expect_err("refused")
        .to_string();
    assert!(err.contains("no position"), "{err}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(server.seen().len(), 1);
}

#[test]
fn replace_position_does_not_change_a_repost_at_the_same_commit() {
    let dir = batch_dir(1);
    let server = serve(vec![
        cursor(3, Some(SHA)),
        ok_at(&["unchanged"], 3, Some(SHA)),
    ]);
    let report = post_all(&replacing(dir.path(), &server.url, SHA)).expect("posted again");
    assert!(report.already_at_commit);
    assert_eq!(report.cursor_seq, Some(3));
}

#[test]
fn an_empty_build_still_needs_a_valid_manifest_and_sends_nothing() {
    let dir = empty_dir();
    write_manifest(dir.path(), &manifest_json("nope", None));
    assert!(post_nothing_on(dir.path()).contains("manifest.json"));
}

#[test]
fn the_binary_refuses_an_older_build_and_takes_replace_position() {
    let dir = batch_dir(1);
    let (_keep, path) = token_file();
    let token = ["--token-file", path.to_str().expect("utf8")];

    let server = serve(vec![cursor(7, Some(OTHER_SHA)), ok(&["created"])]);
    let out = kb_graph_post(dir.path(), &server.url, &token, &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("--replace-position {OTHER_SHA}")),
        "{stderr}"
    );
    assert!(out.stdout.is_empty());

    let server = serve(vec![
        cursor(7, Some(OTHER_SHA)),
        ok_at(&["created"], 8, Some(SHA)),
    ]);
    let mut args = token.to_vec();
    args.extend(["--replace-position", OTHER_SHA]);
    let out = kb_graph_post(dir.path(), &server.url, &args, &[]);
    assert!(out.status.success(), "{out:?}");
    let summary: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(summary["checkpoint_seq"], 8);
}

// ---- Qodo round on #143 ----

#[test]
fn a_stored_position_with_control_characters_never_reaches_the_message_raw() {
    // The position is opaque and any connector of the binding wrote it: a newline and an escape
    // sequence must not reach the operator's terminal.
    let evil_json = r"line1\nline2\u001b[31m\u202eend";
    let dir = batch_dir(1);
    let server = serve(vec![cursor(7, Some(evil_json)), ok(&["created"])]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("refused")
        .to_string();
    for raw in ['\n', '\x1b', '\u{202e}'] {
        assert!(!err.contains(raw), "{err:?}");
    }
    assert!(
        err.contains(r"line1\u{a}line2\u{1b}[31m\u{202e}end"),
        "{err}"
    );

    // The same for a --replace-position that is not the stored position, and for a position that
    // is long.
    let server = serve(vec![cursor(7, Some(evil_json)), ok(&["created"])]);
    let asked = "x\ny\u{1b}[0m";
    let err = post_all(&replacing(dir.path(), &server.url, asked))
        .expect_err("refused")
        .to_string();
    assert!(!err.contains('\n') && !err.contains('\x1b'), "{err:?}");
    assert!(err.contains(r"x\u{a}y\u{1b}[0m"), "{err}");

    let long = "z".repeat(900);
    let server = serve(vec![cursor(7, Some(&long)), ok(&["created"])]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("refused")
        .to_string();
    assert!(err.len() < 1500, "{} bytes", err.len());
    assert!(err.contains("truncated"), "{err}");
}

#[test]
fn a_cursor_already_at_the_commit_ignores_replace_position_so_a_retry_after_a_lost_response_works()
{
    // The last batch of a --replace-position run committed and its answer was lost: the cursor is
    // at this build's commit, so the same command again must not be refused as stale.
    let dir = batch_dir(1);
    let server = serve(vec![
        cursor(8, Some(SHA)),
        ok_at(&["unchanged"], 8, Some(SHA)),
    ]);
    let report = post_all(&replacing(dir.path(), &server.url, OTHER_SHA)).expect("reposted");
    assert!(report.already_at_commit);
    assert_eq!(report.cursor_seq, Some(8));
    assert_eq!(
        split_checkpoint(&server.seen()[1].body).1,
        Some(serde_json::json!({"after": 8}))
    );
}

#[test]
fn the_binary_says_replace_position_was_ignored_when_the_cursor_is_at_the_commit() {
    let dir = batch_dir(1);
    let (_keep, path) = token_file();
    let server = serve(vec![
        cursor(8, Some(SHA)),
        ok_at(&["unchanged"], 8, Some(SHA)),
    ]);
    let out = kb_graph_post(
        dir.path(),
        &server.url,
        &[
            "--token-file",
            path.to_str().expect("utf8"),
            "--replace-position",
            OTHER_SHA,
        ],
        &[],
    );
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--replace-position was ignored"),
        "{stderr}"
    );
}

#[test]
fn a_manifest_with_a_duplicate_key_or_an_array_is_refused() {
    let head = format!(r#""schema":"kb-graph-manifest/v1","commit":"{SHA}""#);
    let cases = [
        format!(r#"{{{head},"previous":"{OTHER_SHA}","previous":"{SHA}"}}"#),
        format!(r#"{{{head},"commit":"{OTHER_SHA}"}}"#),
        format!(r#"["kb-graph-manifest/v1","{SHA}"]"#),
        format!(r#"["kb-graph-manifest/v1","{SHA}",null]"#),
    ];
    for text in cases {
        let dir = batch_dir(1);
        std::fs::write(dir.path().join("manifest.json"), &text).expect("write");
        assert!(
            post_nothing_on(dir.path()).contains("manifest.json"),
            "{text}"
        );
    }
    // The plain object is fine.
    let dir = batch_dir(1);
    std::fs::write(dir.path().join("manifest.json"), format!(r#"{{{head}}}"#)).expect("write");
    let server = serve(vec![cursor(0, None), ok_at(&["created"], 1, Some(SHA))]);
    post_all(&options(dir.path(), &server.url)).expect("posted");
}
