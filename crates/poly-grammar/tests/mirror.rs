//! `POLY_GRAMMAR_MIRROR` redirects the pack's manifest fetch to the mirror.
//!
//! Alone in its binary: the environment and the pack's cache directory are process-global.
// Environment setup needs `unsafe` in edition 2024; each file holds one test, so nothing races it.
#![allow(unsafe_code)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;

#[test]
fn the_manifest_is_fetched_from_the_mirror() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (requests, seen) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut line = String::new();
            let _ = BufReader::new(&stream).read_line(&mut line);
            let _ = requests.send(line.trim().to_owned());
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let cache = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary, run before anything reads the environment.
    unsafe {
        std::env::set_var("POLY_GRAMMAR_CACHE", cache.path());
        std::env::set_var("POLY_GRAMMAR_MIRROR", format!("http://{address}/grammars/"));
        std::env::remove_var("POLY_OFFLINE");
    }

    let error = poly_grammar::try_language("zig").unwrap_err().to_string();
    assert!(error.contains("unavailable"), "{error}");

    let request = seen
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("a request");
    assert!(
        request.starts_with("GET /grammars/xberg-io/tree-sitter-language-pack/releases/download/v")
            && request.contains("/parsers.json "),
        "{request}"
    );
}
