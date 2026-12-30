//! Each point at which a call can fail, and what is said of it.

use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};

use colossal_core::testing::Dice;

use super::*;

/// The patience of a call that is to run out of it.
const LITTLE: Duration = Duration::from_millis(300);

/// A provider that says this once it has the request, and then nothing more.
fn stalling(answer: &'static str) -> Provider {
    Provider::new(move |_, stream| {
        say(stream, answer);
        // Until the gateway closes the connection.
        let _ = stream.read(&mut [0]);
        Then::Close
    })
}

#[test]
fn a_request_that_never_left_has_surely_failed() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = listener.local_addr().unwrap();
    drop(listener);
    assert_eq!(make(&call(nobody)), never_left());
    let unknown = caller_knowing(&[&[]]);
    let evidence = unknown.make(&call_to("http://a.test:1", 3), &Stop::default(), |_| ());
    assert_eq!(evidence.0, never_left());

    // There is no TLS with these.
    let silent = Provider::raw(|_, stream| {
        thread::sleep(Duration::from_secs(2));
        drop(stream);
    });
    let closing = Provider::raw(|_, stream| drop(stream));
    let talking = Provider::raw(|_, stream| say(&stream, "HTTP/1.1 200 x\r\n\r\n"));
    for address in [silent, closing, talking] {
        let mut call = call_to(&format!("https://{address}"), 3);
        call.patience.connect = LITTLE;
        assert_eq!(make(&call), never_left());
    }

    let provider = Provider::saying(response(200, "", ""));
    let mut late = call(provider.address);
    late.deadline = Time(1);
    assert_eq!(make(&late), never_left());
    let stop = Stop::default();
    stop.stop();
    let evidence = caller().make(&call(provider.address), &stop, |_| ()).0;
    assert_eq!(evidence, never_left());
    assert!(provider.heard().is_empty());
}

#[test]
fn a_request_without_a_whole_answer_is_lost() {
    let long = "a".repeat(40 << 10);
    let long = format!("HTTP/1.1 200 x\r\na: {long}\r\ncontent-length: 0\r\n\r\n");
    for answer in [
        "",
        "HTTP/1.1 20",
        "HTTP/1.1 200 x\r\ncontent-length: 5\r\n",
        "HTTP/1.1 200 x\r\ncontent-length: 5\r\n\r\nhell",
        "HTTP/1.1 200 x\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n",
        "HTTP/1.1 200 x\r\ntransfer-encoding: chunked\r\n\r\nhello",
        "no HTTP at all\r\n\r\n",
        &long,
    ] {
        let provider = Provider::saying(answer);
        assert_eq!(make(&call(provider.address)), Evidence::Lost, "{answer}");
    }
    for answer in [
        "",
        "HTTP/1.1 200 x\r\n",
        "HTTP/1.1 200 x\r\ncontent-length: 5\r\n\r\nhell",
        "HTTP/1.1 200 x\r\n\r\nno end",
    ] {
        let mut call = call(stalling(answer).address);
        call.patience.silence = LITTLE;
        let began = Instant::now();
        assert_eq!(make(&call), Evidence::Lost, "{answer}");
        assert!(began.elapsed() < call.patience.whole / 2, "{answer}");
    }
    let deaf = Provider::raw(|_, stream| {
        thread::sleep(Duration::from_secs(2));
        drop(stream);
    });
    let mut call = call(deaf);
    call.patience.silence = LITTLE;
    assert_eq!(make(&call), Evidence::Lost);
}

#[test]
fn a_provider_that_drips_has_as_long_as_the_whole_call() {
    let provider = Provider::new(|_, stream| {
        say(stream, "HTTP/1.1 200 x\r\ncontent-length: 1000\r\n\r\n");
        while stream.write_all(b"x").is_ok() {
            thread::sleep(Duration::from_millis(20));
        }
        Then::Close
    });
    let mut call = call(provider.address);
    call.patience.silence = WHILE;
    call.patience.whole = WHILE + LITTLE;
    let began = Instant::now();
    assert_eq!(make(&call), Evidence::Lost);
    assert!(began.elapsed() >= call.patience.whole);
    // The provider goes on for longer than this.
    assert!(began.elapsed() < Duration::from_secs(15));
}

#[test]
fn a_stopped_call_ends_its_connection_and_is_lost() {
    // The end of the second body can only be told from that of the connection by who ended it.
    for head in ["content-length: 9\r\n", ""] {
        let (closed, wait) = mpsc::channel();
        let provider = Provider::new(move |_, stream| {
            say(stream, &format!("HTTP/1.1 200 x\r\n{head}\r\nhello"));
            closed.send(stream.read(&mut [0]).unwrap_or(0)).unwrap();
            Then::Close
        });
        let mut call = call(provider.address);
        call.patience.silence = Duration::from_mins(1);
        let stop = Stop::default();
        let began = Instant::now();
        let evidence = caller().make(&call, &stop, |_| stop.stop()).0;
        assert_eq!(evidence, Evidence::Lost, "{head:?}");
        assert!(began.elapsed() < call.patience.whole / 2, "{head:?}");
        assert_eq!(wait.recv_timeout(LONG), Ok(0));
    }
}

#[test]
fn a_once_call_never_goes_out_on_a_connection_that_may_be_dead() {
    let count = AtomicUsize::new(0);
    let provider = Provider::new(move |_, stream| {
        let is_second = count.fetch_add(1, Ordering::Relaxed) == 1;
        if is_second {
            return Then::Close;
        }
        say(stream, &response(200, "", ""));
        Then::Keep
    });
    let caller = caller();
    let mut call = call(provider.address);
    let make = |call: &Call| caller.make(call, &Stop::default(), |_| ()).0;
    read_response(make(&call));
    // It isn't sent a second time either.
    assert_eq!(make(&call), Evidence::Lost);
    read_response(make(&call));
    call.terms.sending = Sending::Once;
    read_response(make(&call));
    let connections = provider.heard().into_iter().map(|(number, _)| number);
    assert_eq!(connections.collect::<Vec<_>>(), [0, 0, 1, 2]);
}

/// The system would otherwise go on sending what it took from the gateway.
#[test]
fn nothing_of_a_lost_call_arrives_later() {
    let (lost, wait) = mpsc::channel::<()>();
    let (arrived, all) = mpsc::channel();
    let wait = Mutex::new(wait);
    let provider = Provider::raw(move |_, mut stream| {
        wait.lock().unwrap().recv().unwrap();
        thread::sleep(Duration::from_millis(100));
        let ended = stream.read_to_end(&mut Vec::new()).is_ok();
        arrived.send(ended).unwrap();
    });
    let mut call = call(provider);
    call.patience.silence = LITTLE;
    let body = "x".repeat(200 << 10);
    call.request = request_to(&format!("http://{provider}"), Method::Post, &body);
    assert_eq!(make(&call), Evidence::Lost);
    lost.send(()).unwrap();
    assert_eq!(all.recv_timeout(LONG), Ok(false));
}

#[test]
fn any_answer_at_all_is_an_answer_or_a_loss() {
    let answers = [
        response(
            200,
            "a: b\r\ncontent-type: text/event-stream\r\n",
            "data: {}",
        ),
        "HTTP/1.1 200 x\r\ntransfer-encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n".to_owned(),
    ];
    let dice = Mutex::new(Dice(11));
    let provider = Provider::new(move |_, stream| {
        let mut dice = dice.lock().unwrap();
        let mut answer = answers[usize::from(dice.roll(2) == 1)].clone().into_bytes();
        for _ in 0..=dice.roll(3) {
            let at = usize::try_from(dice.roll(answer.len() as u64)).unwrap();
            let words: [&[u8]; 6] = [b"\r\n", b"9999999999", b"\0", b"-1", b":", b"\xff"];
            answer.splice(at..=at, dice.pick(&words).iter().copied());
        }
        drop(dice);
        let _ = stream.write_all(&answer);
        Then::Close
    });
    let caller = caller();
    let call = call(provider.address);
    for _ in 0..500 {
        match caller.make(&call, &Stop::default(), |_| ()).0 {
            Evidence::Answered { answer, cost } => {
                assert!(cost == PRICE || cost == WORST);
                Answer::decode(&answer).unwrap();
            }
            Evidence::Lost => {}
            other => panic!("{other:?}"),
        }
    }
}
