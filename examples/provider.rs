//! Stands in for the service that the counter agent calls: answers every request with `1`.
//!
//! ```text
//! cargo run --example provider -- 127.0.0.1:8080
//! ```

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

fn main() -> io::Result<()> {
    let address = std::env::args().nth(1).ok_or(io::ErrorKind::InvalidInput)?;
    for stream in TcpListener::bind(address)?.incoming() {
        if let Err(err) = stream.and_then(answer) {
            eprintln!("{err}");
        }
    }
    Ok(())
}

fn answer(stream: TcpStream) -> io::Result<()> {
    let mut request = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        request.read_line(&mut line)?;
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().map_err(io::Error::other)?;
        }
    }
    io::copy(&mut request.by_ref().take(length), &mut io::sink())?;
    let response = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n1";
    request.get_mut().write_all(response)
}
