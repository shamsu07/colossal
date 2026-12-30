use serde::de::IntoDeserializer;
use serde::de::value::Error as Unreadable;

use super::*;
use crate::testing::Dice;

const TOOL: &str = "https://api.example.com/v1";

fn is_covered(tool: &str, request: &str) -> bool {
    let tool: Address = tool.parse().unwrap();
    request.parse().is_ok_and(|request| tool.covers(&request))
}

#[test]
fn a_tool_covers_its_path_and_all_below_it() {
    let covered = [
        (TOOL, "https://api.example.com/v1"),
        (TOOL, "https://api.example.com/v1/"),
        (TOOL, "https://api.example.com/v1/messages"),
        (TOOL, "https://api.example.com:443/v1/messages"),
        (
            TOOL,
            "https://api.example.com/v1/messages?beta=true&expand[]=a",
        ),
        (
            TOOL,
            "https://api.example.com/v1/x?back=https://evil.com/../..",
        ),
        (TOOL, "https://api.example.com/v1/models/gemini-3.1:stream"),
        (TOOL, "https://api.example.com/v1/files/%C3%BCber%20uns.txt"),
        (TOOL, "https://api.example.com/v1/.well-known/a..b"),
        ("https://api.example.com", "https://api.example.com"),
        ("https://api.example.com", "https://api.example.com/v1"),
        (
            "https://api.example.com/v1/",
            "https://api.example.com/v1/a",
        ),
        ("http://10.0.0.7:8080/", "http://10.0.0.7:8080/a"),
        ("http://[fd00::7]:8080/", "http://[fd00::7]:8080/a"),
    ];
    for (tool, request) in covered {
        assert!(is_covered(tool, request), "{tool} and {request}");
    }
}

#[test]
fn an_address_elsewhere_is_not_covered() {
    let elsewhere = [
        (TOOL, "http://api.example.com/v1/messages"),
        (TOOL, "http://api.example.com:443/v1/messages"),
        (TOOL, "https://api.example.com:8443/v1/messages"),
        (TOOL, "https://example.com/v1/messages"),
        (TOOL, "https://api.example.com.evil.com/v1/messages"),
        (TOOL, "https://evil-api.example.com/v1/messages"),
        (TOOL, "https://evil.com/v1/messages"),
        (TOOL, "https://evil.com/api.example.com/v1/messages"),
        (
            TOOL,
            "https://evil.com/?https://api.example.com/v1/messages",
        ),
        (TOOL, "https://api.example.com"),
        (TOOL, "https://api.example.com/"),
        (TOOL, "https://api.example.com/?/v1/messages"),
        (TOOL, "https://api.example.com/v"),
        (TOOL, "https://api.example.com/v1beta/messages"),
        (TOOL, "https://api.example.com/v1%20/messages"),
        (TOOL, "https://api.example.com/V1/messages"),
        (TOOL, "https://api.example.com/v2/v1/messages"),
        ("https://api.example.com/v1/", "https://api.example.com/v1"),
        ("https://10.0.0.7", "https://10.0.0.70/"),
    ];
    for (tool, request) in elsewhere {
        assert!(request.parse::<RequestAddress>().is_ok(), "{request}");
        assert!(!is_covered(tool, request), "{tool} and {request}");
    }
}

// Each of these is read by some program as an address outside the tool's, or as another inside it.

const SCHEMES: &[&str] = &[
    "",
    "//api.example.com/v1",
    "HTTPS://api.example.com/v1",
    "https:/api.example.com/v1",
    "https:\\\\api.example.com/v1",
    " https://api.example.com/v1",
    "file:///v1",
    "ftp://api.example.com/v1",
];

const HOSTS: &[&str] = &[
    "https:///v1",
    "https:///api.example.com/v1",
    "https://API.example.com/v1",
    "https://api.example.com./v1",
    "https://.api.example.com/v1",
    "https://api..example.com/v1",
    "https://api.example.com@evil.com/v1",
    "https://key@api.example.com/v1",
    "https://api.example.com\\@evil.com/v1",
    "https://evil.com\\.api.example.com/v1",
    "https://evil.com#.api.example.com/v1",
    "https://evil.com%2f.api.example.com/v1",
    "https://api%2eexample.com/v1",
    "https://api.example.com\t/v1",
    "https://api.exa\nmple.com/v1",
    "https://api.example.com\0.evil.com/v1",
    "https://\u{430}pi.example.com/v1",
    "https://api\u{3002}example.com/v1",
    "https://-api.example.com/v1",
];

const NUMBERS: &[&str] = &[
    "http://2130706433/",
    "http://0x7f000001/",
    "http://0x7f.0.0.0x1/",
    "http://0177.0.0.1/",
    "http://127.1/",
    "http://127.0.0.1./",
    "http://127.0.0.256/",
    "http://1.2.3.4.5/",
    "http://[0:0:0:0:0:0:0:1]/",
    "http://[::0001]/",
    "http://[FD00::7]/",
    "http://[::ffff:7f00:1]/",
    "http://[fe80::1%25eth0]/",
    "http://[::1/",
    "http://[::1]evil.com/",
    "http://::1/",
];

const PORTS: &[&str] = &[
    "https://key:word@api.example.com/v1",
    "https://api.example.com:443@evil.com/v1",
    "https://api.example.com:/v1",
    "https://api.example.com:0/v1",
    "https://api.example.com:0443/v1",
    "https://api.example.com:+443/v1",
    "https://api.example.com:65979/v1",
    "https://api.example.com:443:443/v1",
];

const PATHS: &[&str] = &[
    "https://api.example.com/v1/../admin",
    "https://api.example.com/v1/..",
    "https://api.example.com/v1/./messages",
    "https://api.example.com/v1/..;/admin",
    "https://api.example.com/v1/..%20/admin",
    "https://api.example.com/v1/.../admin",
    "https://api.example.com/v1/%2e%2e/admin",
    "https://api.example.com/v1/.%2E/admin",
    "https://api.example.com/v1/%252e%252e/admin",
    "https://api.example.com/v1/%c0%ae%c0%ae/admin",
    "https://api.example.com/v1/a%2f..%2f..%2fadmin",
    "https://api.example.com/v1/%5c..%5cadmin",
    "https://api.example.com/v1/%c0%afadmin",
    "https://api.example.com/v1/\\..\\admin",
    "https://api.example.com/v1\\@evil.com",
    "https://api.example.com/v1//evil.com",
    "https://api.example.com//v1/messages",
    "https://api.example.com/v1/%61dmin",
    "https://api.example.com/v1/admin;a=b",
    "https://api.example.com/v1/a%00b",
    "https://api.example.com/v1/a%0d%0aHost:evil.com",
    "https://api.example.com/v1/a\r\nHost:evil.com",
    "https://api.example.com/v1/a b",
    "https://api.example.com/v1/\u{fc}ber",
    "https://api.example.com/v1/a%",
    "https://api.example.com/v1/a%+fb",
    "https://api.example.com/v1#/../admin",
];

const QUERIES: &[&str] = &[
    "https://api.example.com/v1?a#b",
    "https://api.example.com/v1?a b",
    "https://api.example.com/v1?a\\b",
    "https://api.example.com/v1?a\r\nHost:evil.com",
    "https://api.example.com/v1?\u{fc}",
];

#[test]
fn an_address_that_can_be_read_in_two_ways_is_refused() {
    let tricks = [
        (SCHEMES, BadAddress::Scheme),
        (HOSTS, BadAddress::Host),
        (NUMBERS, BadAddress::Host),
        (PORTS, BadAddress::Port),
        (PATHS, BadAddress::Path),
        (QUERIES, BadAddress::Query),
    ];
    for (tricks, reason) in tricks {
        for trick in tricks {
            assert_eq!(trick.parse::<RequestAddress>(), Err(reason), "{trick:?}");
        }
    }
    let long = format!("{TOOL}?{}", "a".repeat(LENGTH));
    assert_eq!(long.parse::<RequestAddress>(), Err(BadAddress::TooLong));
}

#[test]
fn a_tools_address_ends_with_its_path() {
    for address in [
        "https://api.example.com/v1?a=b",
        "https://api.example.com/v1#a",
    ] {
        assert_eq!(address.parse::<Address>(), Err(BadAddress::Path));
    }
}

const PIECES: &[&str] = &[
    "https://",
    "http://",
    "https:",
    "//",
    "/",
    "\\",
    "api.example.com",
    "evil.com",
    "api",
    ".",
    "..",
    "v1",
    "/v1",
    "/v1/",
    "messages",
    ":",
    ":443",
    ":80",
    "@",
    "?",
    "#",
    ";",
    "%2e",
    "%2f",
    "%5c",
    "%25",
    "%c0%ae",
    "%20",
    "[::1]",
    "127.0.0.1",
    "0",
    " ",
    "\t",
    "\r\n",
    "\0",
    "\u{ff0f}",
];

#[test]
fn whatever_is_covered_begins_with_the_tools_own_text_and_has_no_way_up() {
    let starts = [TOOL, "https://api.example.com", "https://", ""];
    let mut dice = Dice(1);
    let mut covered = 0;
    for _ in 0..200_000 {
        let mut request = dice.pick(&starts).to_owned();
        for _ in 0..dice.roll(6) {
            request += dice.pick(PIECES);
        }
        if !is_covered(TOOL, &request) {
            continue;
        }
        covered += 1;
        let rest = request.strip_prefix("https://api.example.com").unwrap();
        let rest = rest.strip_prefix(":443").unwrap_or(rest);
        let path = rest.split('?').next().unwrap();
        assert!(path == "/v1" || path.starts_with("/v1/"), "{request:?}");
        let traps = ["//", "\\", ";", "%2e", "%2f", "%5c", "%25", "%c0"];
        let has_way_up = traps.iter().any(|trap| path.contains(trap))
            || path
                .split('/')
                .any(|part| part == "." || part.starts_with(".."));
        assert!(!has_way_up, "{request:?}");
    }
    assert!(covered > 10_000, "only {covered} were covered");
}

#[test]
fn an_address_reads_the_same_after_it_was_written() {
    let written = [
        ("https://api.example.com", "https://api.example.com/"),
        (
            "https://api.example.com:443/v1",
            "https://api.example.com/v1",
        ),
        ("http://[fd00::7]:443/v1/", "http://[fd00::7]:443/v1/"),
        ("http://10.0.0.7:80/a%20b", "http://10.0.0.7/a%20b"),
    ];
    for (text, usual) in written {
        let address: Address = text.parse().unwrap();
        assert_eq!(address.to_string(), usual);
        assert_eq!(
            Address::try_from(String::from(address.clone())),
            Ok(address)
        );
    }
    let request: RequestAddress = "https://api.example.com/v1?a=b?c".parse().unwrap();
    assert_eq!(request.to_string(), "https://api.example.com/v1?a=b?c");
}

#[test]
fn an_address_from_a_file_is_checked_too() {
    let read = |text: &str| Address::deserialize(text.into_deserializer());
    assert_eq!(read(TOOL), Ok(TOOL.parse().unwrap()));
    let refused: Result<Address, Unreadable> = read("https://api.example.com/v1/..");
    assert!(refused.is_err());
}
