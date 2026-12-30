//! A small client over HTTP/1.1, which shows what is on the line.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

/// For whatever a test waits for.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

/// One connection, with someone's key.
pub(crate) struct Client {
    stream: BufReader<TcpStream>,
    key: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    /// Names in small letters.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
}

/// Waits until something holds, for as long as tests wait for anything.
pub(crate) fn wait_until(mut holds: impl FnMut() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !holds() {
        assert!(Instant::now() < end, "it takes too long");
        thread::sleep(Duration::from_millis(5));
    }
}

/// All that comes back for these bytes until the connection ends, or is silent for so long.
pub(crate) fn answer(address: SocketAddr, bytes: &[u8], patience: Duration) -> String {
    let mut answer = Vec::new();
    // Nobody may be there, and it may end before all is written, or at once: macOS sets no timeout then.
    if let Ok(mut stream) = TcpStream::connect_timeout(&address, patience)
        && stream.set_read_timeout(Some(patience)).is_ok()
    {
        let _ = stream.write_all(bytes);
        let _ = stream.read_to_end(&mut answer);
    }
    String::from_utf8_lossy(&answer).into_owned()
}

impl Client {
    pub(crate) fn new(address: SocketAddr, key: &str) -> Self {
        let stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        stream.set_write_timeout(Some(PATIENCE)).unwrap();
        stream.set_nodelay(true).unwrap();
        Self {
            stream: BufReader::new(stream),
            key: key.to_owned(),
        }
    }

    pub(crate) fn get(&mut self, path: &str) -> Reply {
        self.ask("GET", path, &[], "")
    }

    pub(crate) fn post(&mut self, path: &str, body: &str) -> Reply {
        self.ask("POST", path, &[], body)
    }

    pub(crate) fn ask(&mut self, method: &str, path: &str, headers: &[&str], body: &str) -> Reply {
        self.send(method, path, headers, body);
        self.reply()
    }

    pub(crate) fn send(&mut self, method: &str, path: &str, headers: &[&str], body: &str) {
        let key = match &*self.key {
            "" => String::new(),
            key => format!("Authorization: Bearer {key}\r\n"),
        };
        let headers: String = headers
            .iter()
            .map(|header| [*header, "\r\n"].concat())
            .collect();
        let length = body.len();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{key}{headers}\
             Content-Length: {length}\r\n\r\n{body}"
        );
        self.write(request.as_bytes());
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        self.stream.get_mut().write_all(bytes).unwrap();
    }

    pub(crate) fn reply(&mut self) -> Reply {
        let mut reply = self.head();
        let length = reply.header("content-length").map(str::parse);
        let length = length.unwrap_or_else(|| panic!("{reply:?} has no length"));
        let length = length.unwrap();
        let mut body = vec![0; length];
        self.stream.read_exact(&mut body).unwrap();
        reply.body = String::from_utf8(body).unwrap();
        reply
    }

    /// The start of an answer, without its body.
    pub(crate) fn head(&mut self) -> Reply {
        let status = self.line();
        let status = status
            .split(' ')
            .nth(1)
            .unwrap_or_else(|| panic!("{status:?}"));
        let mut reply = Reply {
            status: status.parse().unwrap(),
            headers: Vec::new(),
            body: String::new(),
        };
        loop {
            let line = self.line();
            if line.is_empty() {
                return reply;
            }
            let (name, value) = line.split_once(':').unwrap();
            let header = (name.to_lowercase(), value.trim().to_owned());
            reply.headers.push(header);
        }
    }

    pub(crate) fn line(&mut self) -> String {
        let mut line = String::new();
        self.stream.read_line(&mut line).unwrap();
        line.truncate(line.trim_end().len());
        line
    }

    /// All that comes until the connection ends.
    pub(crate) fn rest(&mut self) -> io::Result<String> {
        let mut rest = Vec::new();
        self.stream.read_to_end(&mut rest)?;
        Ok(String::from_utf8_lossy(&rest).into_owned())
    }
}

impl Reply {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let mut headers = self.headers.iter();
        Some(&headers.find(|(other, _)| other == name)?.1)
    }

    /// The body, if this is the status.
    pub(crate) fn expect(&self, status: u16) -> Value {
        assert_eq!(self.status, status, "{}", self.body);
        serde_json::from_str(&self.body).unwrap()
    }

    /// The code of the error that this is.
    pub(crate) fn code(&self) -> String {
        let body: Value = serde_json::from_str(&self.body).unwrap();
        let code = body["error"]["code"].as_str();
        code.unwrap_or_else(|| panic!("no error: {body}"))
            .to_owned()
    }
}
