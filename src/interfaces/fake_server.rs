/* SPDX-License-Identifier: GPL-3.0-or-later */

//! A scripted Varlink server for tests, which talks raw JSON the way systemd does.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::thread::JoinHandle;

use async_io::Async;

/// Answers the n-th method call with the n-th list of replies, then hangs up.
///
/// The handle returns the calls the server received.
pub fn fake_server(
    replies: &'static [&'static [&'static str]],
) -> (zlink::unix::Connection, JoinHandle<Vec<String>>) {
    let (client, server) = UnixStream::pair().unwrap();
    let handle = std::thread::spawn(move || answer(server, replies));

    let client = Async::new(client).unwrap();
    (zlink::unix::Connection::new(client.into()), handle)
}

/// Listens on `socket`, and treats the n-th connection like [`fake_server`] with the n-th list.
///
/// The handle returns the calls of all connections.
pub fn fake_service(
    socket: &Path,
    connections: &'static [&'static [&'static [&'static str]]],
) -> JoinHandle<Vec<String>> {
    let listener = UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        connections
            .iter()
            .flat_map(|replies| answer(listener.accept().unwrap().0, replies))
            .collect()
    })
}

fn answer(mut server: UnixStream, replies: &[&[&str]]) -> Vec<String> {
    let mut reader = BufReader::new(server.try_clone().unwrap());
    let mut calls = Vec::new();
    for replies in replies {
        let mut call = Vec::new();
        if reader.read_until(0, &mut call).unwrap() == 0 {
            break;
        }
        call.pop();
        calls.push(String::from_utf8(call).unwrap());
        for reply in *replies {
            server.write_all(reply.as_bytes()).unwrap();
            server.write_all(&[0]).unwrap();
        }
    }
    calls
}
