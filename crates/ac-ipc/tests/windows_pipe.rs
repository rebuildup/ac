//! Smoke test for the Windows named-pipe transport: bind, connect,
//! clone, and bidirectional IO through the `EndpointStream` trait.

#![cfg(windows)]

use std::io::{Read, Write};
use std::thread;

use ac_ipc::transport::{EndpointListener, bind, connect};

#[test]
fn pipe_roundtrip_through_clone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("endpoint.sock");

    let listener = bind(&path).expect("bind");
    let accept_thread = thread::spawn(move || listener.accept().expect("accept"));

    let mut client = connect(&path).expect("connect");
    let mut server = accept_thread.join().unwrap();

    // Client -> server on the original handle.
    client.write_all(b"ping").unwrap();
    client.flush().unwrap();
    let mut buf = [0u8; 4];
    server.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ping");

    // Server -> client through a try_clone_box clone (the daemon's
    // writer-thread path).
    let mut writer = server.try_clone_box().expect("clone");
    writer.write_all(b"pong").unwrap();
    writer.flush().unwrap();

    let mut buf = [0u8; 4];
    client.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"pong");

    // And back again through the clone to prove it stays usable.
    writer.write_all(b"again").unwrap();
    writer.flush().unwrap();
    client.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"agai");
    let mut last = [0u8; 1];
    client.read_exact(&mut last).unwrap();
    assert_eq!(&last, b"n");
}

/// Mirrors the daemon shape: one thread parked in `read` on the
/// original stream while a clone on another thread writes responses.
#[test]
fn pipe_write_while_peer_thread_blocked_in_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("endpoint2.sock");

    let listener = bind(&path).expect("bind");
    let accept_thread = thread::spawn(move || listener.accept().expect("accept"));

    let mut client = connect(&path).expect("connect");
    let server = accept_thread.join().unwrap();

    // Server thread parks inside `read` (no data yet).
    let reader = {
        // `server` is not `Sync`; move a clone for the reader and keep
        // the original for the writer side.
        let mut reader_stream = server.try_clone_box().expect("reader clone");
        thread::spawn(move || {
            let mut buf = [0u8; 4];
            reader_stream.read_exact(&mut buf).unwrap();
            buf
        })
    };

    // Give the reader a moment to block inside ReadFile, then write
    // from the other clone — the daemon's writer-thread pattern.
    thread::sleep(std::time::Duration::from_millis(100));
    let mut writer = server.try_clone_box().expect("writer clone");
    writer.write_all(b"pong").unwrap();
    writer.flush().unwrap();

    let mut buf = [0u8; 4];
    client.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"pong");

    // Now drive the parked reader: client -> server direction.
    client.write_all(b"ping").unwrap();
    client.flush().unwrap();
    assert_eq!(&reader.join().unwrap(), b"ping");
}
