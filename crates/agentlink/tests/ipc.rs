use std::io::Cursor;
use std::path::Path;
use std::time::{Duration, Instant};

use agentlink::broker::{BrokerOpts, spawn_in_thread};
use agentlink::client::Client;
use agentlink::ipc;
use agentlink::paths::Home;
use agentlink::wire::{Request, read_frame, write_frame};

fn home() -> (tempfile::TempDir, Home) {
    let t = tempfile::tempdir().unwrap();
    let h = Home::at(t.path().to_path_buf());
    (t, h)
}

#[test]
fn frame_roundtrip() {
    let mut buf = Vec::new();
    write_frame(&mut buf, &Request::Ping).unwrap();
    let back: Option<Request> = read_frame(&mut Cursor::new(buf)).unwrap();
    assert!(matches!(back, Some(Request::Ping)));
}

#[test]
fn clean_eof_is_none() {
    let back: Option<Request> = read_frame(&mut Cursor::new(Vec::new())).unwrap();
    assert!(back.is_none());
}

#[test]
fn oversized_frame_refused_before_alloc() {
    let mut buf = (2u32 * 1024 * 1024).to_be_bytes().to_vec();
    buf.extend_from_slice(&[b'x'; 10]);
    let mut cur = Cursor::new(buf);
    let r: std::io::Result<Option<Request>> = read_frame(&mut cur);
    assert!(r.is_err());
    assert_eq!(cur.position(), 4, "body must not be read");
}

#[test]
fn ping_over_socket() {
    let (_t, h) = home();
    let b = spawn_in_thread(h.clone(), BrokerOpts::default()).unwrap();
    let mut c = Client::connect(&h).unwrap();
    let v = c.call(&Request::Ping).unwrap();
    assert_eq!(v["pong"], true);
    b.shutdown();
}

#[test]
fn second_broker_gets_addr_in_use() {
    let (_t, h) = home();
    let b = spawn_in_thread(h.clone(), BrokerOpts::default()).unwrap();
    let err = ipc::listen(&h).err().expect("second listen must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    b.shutdown();
}

#[test]
fn connect_or_spawn_starts_daemon() {
    let (_t, h) = home();
    let exe = Path::new(env!("CARGO_BIN_EXE_agentlink"));
    // Warm up: Windows scans a freshly built exe on its first launch, which can
    // take longer than the broker start timeout.
    let _ = std::process::Command::new(exe).arg("--version").output();
    assert!(Client::connect(&h).is_err(), "no broker yet");
    let mut c = Client::connect_or_spawn_with(&h, exe).unwrap();
    assert_eq!(c.call(&Request::Ping).unwrap()["pong"], true);
    c.call(&Request::Shutdown).unwrap();
    drop(c);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Client::connect(&h).is_ok() {
        assert!(Instant::now() < deadline, "daemon did not shut down");
        std::thread::sleep(Duration::from_millis(50));
    }
}
