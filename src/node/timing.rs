//! Opt-in server-side timing. Keep receipt timestamps across reporting windows,
//! bounded by the same tokens as the node's pending replies.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Write};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Timing {
    receipts: BTreeMap<u64, Instant>,
    submitted: VecDeque<Instant>,
    sample: Sample,
}

#[derive(Default)]
struct Sample {
    pending_polls: u64,
    max_writer: Duration,
    committed: u64,
    unknown: u64,
    // Cumulative counts at the four G3.2 latency thresholds.
    within: [u64; 4],
}

impl Timing {
    pub(super) fn admit(&mut self, token: u64) {
        self.receipts.insert(token, Instant::now());
    }

    pub(super) fn release(&mut self, token: u64, committed: bool) {
        let Some(start) = self.receipts.remove(&token) else {
            // The embedded caller may have admitted work before serving TCP.
            return;
        };
        if committed {
            self.sample.record(start.elapsed());
        } else {
            self.sample.unknown += 1;
        }
    }

    pub(super) fn submit(&mut self) {
        self.submitted.push_back(Instant::now());
    }

    pub(super) fn poll(&mut self, ready: bool) {
        if ready {
            if let Some(start) = self.submitted.pop_front() {
                self.sample.max_writer = self.sample.max_writer.max(start.elapsed());
            }
        } else {
            self.sample.pending_polls += 1;
        }
    }

    pub(super) fn write(&mut self, out: &mut impl Write, unix_ms: u128, id: u64) -> io::Result<()> {
        let sample = std::mem::take(&mut self.sample);
        let [a, b, c, d] = sample.within;
        writeln!(
            out,
            "progress unix_ms={unix_ms} node={id} pending_polls={} max_writer_us={} committed={} unknown={} le_100us={a} le_250us={b} le_1500us={c} le_4000us={d}",
            sample.pending_polls,
            sample.max_writer.as_micros(),
            sample.committed,
            sample.unknown,
        )
    }
}

impl Sample {
    fn record(&mut self, elapsed: Duration) {
        self.committed += 1;
        for (count, limit) in self.within.iter_mut().zip([100, 250, 1500, 4000]) {
            *count += u64::from(elapsed <= Duration::from_micros(limit));
        }
    }
}

#[test]
fn thresholds_are_inclusive_and_never_round_down() {
    let mut sample = Sample::default();
    for micros in [100, 250, 1500, 4000] {
        let limit = Duration::from_micros(micros);
        sample.record(limit);
        sample.record(limit + Duration::from_nanos(1));
    }
    assert_eq!(sample.committed, 8);
    assert_eq!(sample.within, [1, 3, 5, 7]);
}

#[test]
fn a_window_keeps_pending_work_and_excludes_unknown_outcomes() {
    let mut timing = Timing::default();
    timing.admit(1);
    timing.admit(2);
    timing.submit();
    timing.poll(false);
    let mut out = Vec::new();
    timing.write(&mut out, 1, 2).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("pending_polls=1"));
    assert!(!timing.submitted.is_empty());
    timing.poll(true);
    timing.release(1, false);
    timing.release(2, true);
    assert!(timing.receipts.is_empty());
    assert!(timing.submitted.is_empty());
    assert_eq!(timing.sample.pending_polls, 0);
    assert_eq!(timing.sample.committed, 1);
    assert_eq!(timing.sample.unknown, 1);
}
