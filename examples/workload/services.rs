//! The fake model and tools. They derive every answer from its idempotency key, so the services on
//! all nodes give the same one, and a repeated call gets it again.
//!
//! A fault meets a call only the first time its key is seen here, as if the trouble had passed:
//!
//! - `error`: status 500, `limit`: status 429
//! - `drop`: hangs up without an answer, `half`: hangs up in the middle of it
//! - `slow`: takes 15 times as long, which for the model is 12 seconds to 5 minutes
//! - `huge`: an answer over 8 MiB, which no gateway takes, `junk`: one that the agent can't read

use std::collections::{BTreeMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use super::Result;

pub(super) const NAMES: [&str; 4] = ["llm", "tool", "document", "stream"];
const FAULTS: [&str; 7] = ["error", "limit", "drop", "half", "slow", "huge", "junk"];
const REPORT: Duration = Duration::from_secs(10);
/// In which `stream` sends its answer, evenly over the time it takes.
const PIECES: u32 = 100;

struct Services {
    speed: f64,
    /// In a thousand calls, how many meet each fault.
    faults: Vec<(&'static str, u64)>,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    keys: HashSet<String>,
    /// How many calls each service got, how many repeated a key, and how many met each fault.
    totals: BTreeMap<String, u64>,
}

pub(super) fn serve(address: &str, speed: f64, faults: &str) -> Result<()> {
    let faults = faults
        .split(',')
        .filter(|fault| !fault.is_empty())
        .map(|fault| {
            let (name, share) = fault.split_once('=').ok_or(super::USAGE)?;
            let at = FAULTS.iter().position(|fault| *fault == name);
            Ok((FAULTS[at.ok_or(super::USAGE)?], share.parse()?))
        })
        .collect::<Result<_>>()?;
    let services = Arc::new(Services {
        speed,
        faults,
        seen: Mutex::default(),
    });
    let listener = TcpListener::bind(address)?;
    let reported = Arc::clone(&services);
    thread::spawn(move || {
        loop {
            thread::sleep(REPORT);
            let seen = reported.seen.lock().expect("no panics");
            println!("{:?}", seen.totals);
        }
    });
    for stream in listener.incoming() {
        let services = Arc::clone(&services);
        thread::spawn(move || {
            if let Err(err) = stream.and_then(|stream| services.answer(stream)) {
                eprintln!("{err}");
            }
        });
    }
    Ok(())
}

impl Services {
    fn answer(&self, stream: TcpStream) -> io::Result<()> {
        let mut request = BufReader::new(stream);
        let (service, key) = read_request(&mut request)?;
        let mut random = Random::from_key(&key);
        let (delay, size) = match &*service {
            "llm" => (random.delay(800.0, 2_500.0, 20_000.0), (500, 4_000)),
            "tool" => (random.delay(50.0, 150.0, 5_000.0), (1_000, 64_000)),
            "document" => (random.delay(300.0, 700.0, 10_000.0), (1 << 20, 4 << 20)),
            "stream" => (random.delay(4_000.0, 6_000.0, 30_000.0), (2_400, 14_400)),
            _ => return Err(io::Error::other(format!("no service {service}"))),
        };
        let streams = service == "stream";
        let fault = self.note(service, key, &mut random);
        let mut delay = Duration::from_secs_f64(delay / self.speed / 1_000.0);
        let mut size = random.between(size.0, size.1);
        let mut status = "200 OK";
        match fault {
            Some("error") => status = "500 Internal Server Error",
            Some("limit") => status = "429 Too Many Requests",
            Some("drop") => return Ok(()),
            Some("slow") => delay *= 15,
            Some("huge") => size = 9 << 20,
            _ => {}
        }
        let mark = if fault == Some("junk") { "x" } else { "" };
        let mut body = format!("{}{mark}\n", delay.as_millis()).into_bytes();
        while body.len() < usize::try_from(size).expect("a small size") {
            body.extend_from_slice(format!("{:016x} ", random.next()).as_bytes());
        }
        let length = body.len();
        if fault == Some("half") {
            body.truncate(length / 2);
        }
        let client = request.get_mut();
        write!(client, "HTTP/1.1 {status}\r\nConnection: close\r\n")?;
        if streams {
            write!(client, "Transfer-Encoding: chunked\r\n\r\n")?;
            for piece in body.chunks(length.div_ceil(PIECES as usize)) {
                thread::sleep(delay / PIECES);
                let size = format!("{:x}\r\n", piece.len());
                client.write_all(&[size.as_bytes(), piece, b"\r\n"].concat())?;
            }
            // Without the end, the gateway can tell that this is only half.
            let end: &[u8] = if body.len() == length {
                b"0\r\n\r\n"
            } else {
                b""
            };
            client.write_all(end)
        } else {
            thread::sleep(delay);
            write!(client, "Content-Length: {length}\r\n\r\n")?;
            client.write_all(&body)
        }
    }

    /// Counts a call, and draws the fault it meets.
    fn note(&self, service: String, key: String, random: &mut Random) -> Option<&'static str> {
        let mut seen = self.seen.lock().expect("no panics");
        *seen.totals.entry(service).or_default() += 1;
        // Drawn for a repeated call too, or its answer would differ.
        let mut draw = random.between(0, 999);
        if !seen.keys.insert(key) {
            *seen.totals.entry("repeated".to_owned()).or_default() += 1;
            return None;
        }
        let (fault, _) = self.faults.iter().find(|(_, share)| {
            let met = draw < *share;
            draw = draw.saturating_sub(*share);
            met
        })?;
        *seen.totals.entry((*fault).to_owned()).or_default() += 1;
        Some(fault)
    }
}

/// Returns the service and the idempotency key that a request names.
fn read_request(request: &mut BufReader<TcpStream>) -> io::Result<(String, String)> {
    let mut line = String::new();
    request.read_line(&mut line)?;
    let service = line.split(['/', ' ']).nth(2).unwrap_or_default().to_owned();
    let (mut length, mut key) = (0, String::new());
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
        if let Some(value) = line.strip_prefix("idempotency-key:") {
            value.trim().clone_into(&mut key);
        }
    }
    io::copy(&mut request.by_ref().take(length), &mut io::sink())?;
    Ok((service, key))
}

/// Steele, Lea and Flood's `SplitMix64`.
struct Random(u64);

impl Random {
    fn from_key(key: &str) -> Self {
        Self(key.bytes().fold(0, |seed, byte| {
            (seed ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        }))
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn between(&mut self, least: u64, most: u64) -> u64 {
        least + self.next() % (most - least + 1)
    }

    /// Milliseconds, `least` plus an exponential tail with the given mean, up to `most`.
    fn delay(&mut self, least: f64, mean: f64, most: f64) -> f64 {
        let part = u32::try_from(self.between(1, 1 << 30)).expect("30 bits");
        let uniform = f64::from(part) / f64::from(1 << 30);
        (least - mean * uniform.ln()).min(most)
    }
}
