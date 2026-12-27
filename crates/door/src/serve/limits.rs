//! What a door allows, in one place. `docs/http.md` says what people hear when they meet a limit.

use std::time::Duration;

/// For one more, the one that has been without a request for the longest ends.
pub(super) const CONNECTIONS: usize = 20_000;
/// The files that the door needs for itself, and to let someone in before another ends.
pub(super) const OTHER_FILES: u64 = 64;
/// Requests on one HTTP/2 connection at once.
pub(super) const STREAMS: u32 = 100;

/// Requests that the node has, most of which wait. One key may have half of them.
pub(super) const ASKS: usize = 20_000;
pub(super) const ASKS_OF_ONE_KEY: usize = ASKS / 2;

/// From the first byte to the end of a TLS handshake.
pub(super) const HANDSHAKE: Duration = Duration::from_secs(10);
/// Until the head of the next request is all there. A connection may be idle for as long.
pub(super) const HEAD: Duration = Duration::from_secs(60);
/// Until a body is all there.
pub(super) const BODY: Duration = Duration::from_secs(60);
/// Until someone takes some of what is written to them.
pub(super) const WRITE: Duration = Duration::from_secs(30);

pub(super) const HEAD_BYTES: u32 = 16 << 10;
pub(super) const HEADERS: usize = 64;
/// A message of 1 MB, with some of its characters written in several.
pub(super) const JSON_BYTES: usize = 2 << 20;
/// A longer body is read only from someone whose key the node has checked.
pub(super) const UNCHECKED_BYTES: usize = 16 << 10;

/// What all bodies and answers take together, while they are read and written.
pub(super) const ROOM: usize = 256 << 20;
/// The pieces that wait for one slow reader. Beyond that they are lost to that one.
pub(super) const PIECES: usize = 64;

/// The longest `?wait=`, in seconds. Many proxies end a silent connection soon after.
pub(super) const WAIT: u64 = 60;
/// How often someone who watches hears that the connection is alive.
pub(super) const BEAT: Duration = Duration::from_secs(15);

/// The items of a page, unless someone asks for fewer.
pub(super) const PAGE: u32 = 100;

/// What one HTTP/2 connection or request may have on its way, in bytes. Whoever sends more waits
/// until it is read.
pub(super) const WINDOW: u32 = 256 << 10;
/// How often an HTTP/2 connection is asked whether it is alive.
pub(super) const PING: Duration = Duration::from_secs(20);
