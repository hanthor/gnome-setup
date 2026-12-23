/* SPDX-License-Identifier: GPL-3.0-or-later */

//! A scripted Varlink server for tests, which talks raw JSON the way systemd does.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::thread::JoinHandle;

use async_io::Async;

/// Answers the n-th method call with the n-th list of replies, then hangs up.
///
/// The handle returns the calls the server received.
pub fn fake_server(
    replies: &'static [&'static [&'static str]],
) -> (zlink::unix::Connection, JoinHandle<Vec<String>>) {
    let (client, mut server) = UnixStream::pair().unwrap();
    let handle = std::thread::spawn(move || {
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
    });

    let client = Async::new(client).unwrap();
    (zlink::unix::Connection::new(client.into()), handle)
}
