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

/// A batch directory of `count` valid batches (the contract's own example, one item each).
fn batch_dir(count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contracts/v1/examples/ingest-request.json");
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(example).expect("read")).expect("json");
    let item = value["items"][0].clone();
    value["items"] = Value::Array(vec![item]);
    for n in 1..=count {
        // A different native id per batch, so the bytes differ.
        value["items"][0]["object"]["native_id"] = Value::String(format!("batch-{n}"));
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
    }
}

fn token_from(value: &str) -> Token {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("token");
    std::fs::write(&path, format!("{value}\n")).expect("write");
    Token::from_file(&path).expect("token")
}

#[test]
fn every_batch_is_posted_in_order_with_the_token_and_the_bytes_of_its_file() {
    let dir = batch_dir(3);
    let server = serve(vec![ok(&["created"]), ok(&["unchanged"]), ok(&["created"])]);
    let report = post_all(&options(dir.path(), &server.url)).expect("posted");
    assert_eq!(
        report,
        Report {
            batches: 3,
            items: 3,
            created: 2,
            unchanged: 1
        }
    );
    let seen = server.seen();
    assert_eq!(seen.len(), 3);
    for (n, request) in seen.iter().enumerate() {
        assert_eq!(request.path, "/v1/ingest");
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        let file = dir.path().join(format!("batch-{:04}.json", n + 1));
        assert_eq!(request.body, std::fs::read(file).expect("read"));
    }
}

#[test]
fn a_refused_batch_stops_the_run_and_the_message_says_where() {
    let dir = batch_dir(3);
    let server = serve(vec![
        ok(&["created"]),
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
    assert_eq!(server.seen().len(), 2);
}

#[test]
fn an_answer_that_is_not_an_error_record_is_still_a_refusal_with_its_status() {
    let dir = batch_dir(1);
    let server = serve(vec![Answer {
        status: 503,
        headers: Vec::new(),
        body: "busy".to_owned(),
    }]);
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
    let elsewhere = serve(vec![ok(&["created"])]);
    let server = serve(vec![Answer {
        status: 307,
        headers: vec![("Location", format!("{}/v1/ingest", elsewhere.url))],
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
fn a_wrong_number_of_results_is_an_error() {
    let dir = batch_dir(1);
    let server = serve(vec![ok(&["created", "created"])]);
    let err = post_all(&options(dir.path(), &server.url))
        .expect_err("mismatch")
        .to_string();
    assert!(err.contains("2 results for 1 items"), "{err}");
}

#[test]
fn a_200_that_is_not_an_ingest_response_is_an_error() {
    let dir = batch_dir(1);
    let server = serve(vec![Answer {
        status: 200,
        headers: Vec::new(),
        body: r#"{"hello":"world"}"#.to_owned(),
    }]);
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
    assert!(err.contains("batch-0001.json"), "{err}");
    assert!(err.contains("0 of 1 batches were accepted"), "{err}");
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
        vec![ok(&["created"]), ok(&["created"]), ok(&["created"])],
        move |n| {
            if n == 0 {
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
    assert_eq!(seen.len(), 1, "only the first batch was sent");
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
    assert_eq!(seen.len(), 1);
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
    assert_eq!(seen.len(), 1);
}

#[test]
fn an_empty_directory_is_a_success_with_no_request() {
    let empty = tempfile::tempdir().expect("tempdir");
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
    let server = serve(vec![ok(&["created"]), ok(&["created"])]);
    post_all(&options(dir.path(), &server.url)).expect("posted");
    let seen = server.seen();
    assert_eq!(seen[0].body, bytes);
    assert_eq!(seen.len(), 2);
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
    let server = serve(vec![ok(&["created"])]);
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
    assert_eq!(
        server.seen()[0].authorization.as_deref(),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[test]
fn the_binary_reads_the_token_from_the_named_environment_variable() {
    let dir = batch_dir(1);
    let server = serve(vec![ok(&["unchanged"])]);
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
