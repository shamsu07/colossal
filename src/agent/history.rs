//! The steps that an open invocation has journaled, as much of them as replay and the log need.
//!
//! An agent that works in a loop sends its model the whole conversation again each time. Only the
//! last request may have to be made again, so it stays whole. So does the longest, since the log
//! writes a later one as what it adds to that. The others stay as digests, which are enough to
//! tell whether a step replays.

use sha2::{Digest, Sha256};

use super::{Handle, Output, Status};

const MAX_HISTORY: usize = 16 << 20;
const MAX_STEPS: usize = 64;

/// What came of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Answer(Vec<u8>),
    /// Why there is no answer. The call may still have taken effect, unless it went to an endpoint
    /// that is sent each call once (see
    /// [`Gateways::add_once_endpoints`](crate::Gateways::add_once_endpoints)).
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    /// `None` for the step that opens an invocation: its event is journaled when queued.
    pub(crate) response: Option<Response>,
    /// Nanoseconds since the Unix epoch.
    pub(crate) time: i64,
    pub(crate) seed: [u8; 32],
    pub(crate) status: Status,
    pub(crate) outputs: Vec<Output>,
}

/// A step as the log holds it, without what the log held before it: the response it resumed with,
/// and the start of its request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    pub(crate) time: i64,
    pub(crate) seed: [u8; 32],
    /// How much of the invocation's longest request this step's begins with. `outputs` holds the
    /// rest.
    pub(crate) shared: usize,
    pub(crate) status: Status,
    pub(crate) outputs: Vec<Output>,
}

impl Response {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Answer(result) => result.len(),
            Self::Failed(reason) => reason.len(),
        }
    }
}

impl Step {
    pub(crate) fn footprint(&self) -> usize {
        self.response.as_ref().map_or(0, Response::len) + outputs_footprint(&self.outputs)
    }

    pub(crate) fn refuse(mut self) -> Self {
        self.status = Status::Refused;
        self.outputs = Vec::new();
        self
    }

    pub(crate) fn messages(&self) -> impl Iterator<Item = (Handle, &[u8])> {
        self.outputs.iter().filter_map(|output| match output {
            Output::Send { to, message } => Some((*to, message.as_slice())),
            Output::Put { .. } | Output::Call(_) | Output::Called(_) => None,
        })
    }

    /// Whether running the step again, to `status` and `outputs`, reproduced it.
    pub(crate) fn matches(&self, status: Status, outputs: &[Output]) -> bool {
        let mut pairs = self.outputs.iter().zip(outputs);
        self.status == status
            && self.outputs.len() == outputs.len()
            && pairs.all(|pair| match pair {
                (Output::Called(digest), Output::Call(request)) => *digest == digest_of(request),
                (journaled, output) => journaled == output,
            })
    }

    fn request(&self) -> Option<&Vec<u8>> {
        self.outputs.iter().find_map(|output| match output {
            Output::Call(request) => Some(request),
            Output::Put { .. } | Output::Called(_) | Output::Send { .. } => None,
        })
    }
}

impl Ran {
    pub(crate) fn footprint(&self) -> usize {
        outputs_footprint(&self.outputs)
    }
}

/// The charge for a step beside its response.
fn outputs_footprint(outputs: &[Output]) -> usize {
    let payload = |output: &Output| match output {
        Output::Put { key, value } => key.len() + value.len(),
        Output::Send { message, .. } | Output::Call(message) => message.len(),
        Output::Called(digest) => digest.len(),
    };
    128 + outputs
        .iter()
        .map(|output| 64 + payload(output))
        .sum::<usize>()
}

#[derive(Default)]
pub(super) struct History(Vec<Step>);

impl History {
    pub(super) fn steps(&self) -> &[Step] {
        &self.0
    }

    pub(super) fn into_steps(self) -> Vec<Step> {
        self.0
    }

    pub(super) fn bytes(&self) -> usize {
        self.0.iter().map(Step::footprint).sum()
    }

    /// Whether the invocation may wait after `step`, which must leave one more for the response.
    pub(super) fn fits(&self, step: &Step) -> bool {
        self.0.len() + 1 < MAX_STEPS && self.bytes() + step.footprint() <= MAX_HISTORY
    }

    pub(super) fn push(&mut self, step: Step) {
        self.0.push(step);
        let last = self.0.len() - 1;
        let longest = (0..self.0.len()).max_by_key(|&at| self.0[at].request().map_or(0, Vec::len));
        for (at, step) in self.0.iter_mut().enumerate() {
            if at != last && Some(at) != longest {
                for output in &mut step.outputs {
                    if let Output::Call(request) = output {
                        *output = Output::Called(digest_of(request));
                    }
                }
            }
        }
    }

    /// The call that the invocation waits on: the seed of the step that made it, and its request.
    pub(super) fn pending(&self) -> Option<([u8; 32], &[u8])> {
        let step = self.0.last()?;
        Some((step.seed, step.request()?))
    }

    /// `step`, which comes next, as the log holds it.
    pub(super) fn shorten(&self, step: &Step) -> Ran {
        let mut ran = Ran {
            time: step.time,
            seed: step.seed,
            shared: 0,
            status: step.status,
            outputs: step.outputs.clone(),
        };
        if let (Some(longest), Some(request)) = (self.longest(), request_of(&mut ran.outputs)) {
            ran.shared = common_prefix(longest, request);
            request.drain(..ran.shared);
        }
        ran
    }

    /// The step that [`History::shorten`] made `ran` of, which resumed with `response`. `None` if
    /// it came after other steps than these.
    pub(super) fn restore(&self, mut ran: Ran, response: Option<Response>) -> Option<Step> {
        if ran.shared > 0 {
            let start = self.longest()?.get(..ran.shared)?;
            request_of(&mut ran.outputs)?.splice(..0, start.iter().copied());
        }
        Some(Step {
            response,
            time: ran.time,
            seed: ran.seed,
            status: ran.status,
            outputs: ran.outputs,
        })
    }

    fn longest(&self) -> Option<&[u8]> {
        let requests = self.0.iter().filter_map(Step::request);
        requests
            .max_by_key(|request| request.len())
            .map(Vec::as_slice)
    }
}

fn request_of(outputs: &mut [Output]) -> Option<&mut Vec<u8>> {
    outputs.iter_mut().find_map(|output| match output {
        Output::Call(request) => Some(request),
        Output::Put { .. } | Output::Called(_) | Output::Send { .. } => None,
    })
}

fn digest_of(request: &[u8]) -> [u8; 32] {
    Sha256::digest(request).into()
}

/// How many bytes `a` and `b` have in common at the start.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 4 << 10;
    let blocks = a.as_chunks::<BLOCK>().0.iter().zip(b.as_chunks().0);
    let same = BLOCK * blocks.take_while(|(a, b)| a == b).count();
    let rest = a[same..].iter().zip(&b[same..]);
    same + rest.take_while(|(a, b)| a == b).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waits(request: Vec<u8>) -> Step {
        Step {
            response: None,
            time: 0,
            seed: [0; 32],
            status: Status::Waiting,
            outputs: vec![Output::Call(request)],
        }
    }

    #[test]
    fn a_conversation_sent_again_each_time_is_kept_and_logged_once() {
        let mut history = History::default();
        let mut conversation = Vec::new();
        let mut logged = 0;
        for turn in 0..20_u8 {
            conversation.extend([turn; 10_000]);
            for request in [conversation.clone(), vec![turn; 100]] {
                let step = waits(request);
                let ran = history.shorten(&step);
                logged += ran.footprint();
                assert_eq!(history.restore(ran, None).as_ref(), Some(&step));
                history.push(step);
            }
        }
        assert!(logged < conversation.len() + 40 * 512, "{logged}");
        assert!(history.bytes() < conversation.len() + 40 * 512);
        assert_eq!(history.pending().unwrap().1, [19; 100]);
    }

    #[test]
    fn a_request_kept_as_a_digest_still_tells_whether_a_step_replays() {
        let mut history = History::default();
        for request in [&b"first"[..], b"the longest", b"last"] {
            history.push(waits(request.to_vec()));
        }
        let first = &history.steps()[0];
        assert!(matches!(first.outputs[..], [Output::Called(_)]));
        let replayed = |request: &[u8]| vec![Output::Call(request.to_vec())];
        assert!(first.matches(Status::Waiting, &replayed(b"first")));
        assert!(!first.matches(Status::Waiting, &replayed(b"other")));
        assert!(!first.matches(Status::Waiting, &[]));
    }

    #[test]
    fn a_common_prefix_ends_at_the_first_difference() {
        let a = vec![7; 10_000];
        for at in [0, 1, 4_095, 4_096, 9_999] {
            let mut b = a.clone();
            b[at] = 8;
            assert_eq!(common_prefix(&a, &b), at);
        }
        assert_eq!(common_prefix(&a, &a[..5_000]), 5_000);
        assert_eq!(common_prefix(&a, &a), 10_000);
    }
}
