//! What the leader shows clients of the replies that agents wait for.

use std::collections::HashMap;

use super::replies::MAX_READ_BYTES;
use super::{Node, Reply};
use crate::agent::{AgentId, CallId};
use crate::gateway::Preview;
use crate::{Error, Result};

/// Of each reply, its latest bytes. A node's 1,024 calls keep at most 64 MiB together.
const MAX_PREVIEW: usize = 64 << 10;

/// The replies that are arriving, each until its call has a result or has failed.
#[derive(Default)]
pub(super) struct Previews(HashMap<CallId, Preview>);

impl Previews {
    /// Adds what came next. A part that doesn't follow what is here replaces it.
    pub(super) fn add(&mut self, call: CallId, part: &Preview) {
        let preview = self.0.entry(call).or_default();
        if (part.stream, part.offset) != (preview.stream, preview.end()) {
            *preview = Preview {
                bytes: Vec::new(),
                ..*part
            };
        }
        preview.bytes.extend(&part.bytes);
        let excess = preview.bytes.len().saturating_sub(MAX_PREVIEW);
        preview.bytes.drain(..excess);
        preview.offset += excess as u64;
    }

    pub(super) fn remove(&mut self, call: CallId) {
        self.0.remove(&call);
    }

    /// What `call` has received from byte `from` of `stream` on. If that is no longer here, or the
    /// reply is another stream by now, all that is here.
    fn after(&self, call: CallId, stream: u64, from: u64) -> Option<Preview> {
        let preview = self.0.get(&call)?;
        let known = if stream == preview.stream {
            from.clamp(preview.offset, preview.end()) - preview.offset
        } else {
            0
        };
        let bytes = &preview.bytes[usize::try_from(known).expect("at most its length")..];
        Some(Preview {
            stream: preview.stream,
            offset: preview.offset + known,
            bytes: bytes.to_vec(),
        })
    }
}

impl Node {
    /// Without asking a quorum, since a preview promises nothing.
    pub(super) fn show_preview(&mut self, agent: AgentId, stream: u64, from: u64) -> Result<Reply> {
        let call = self.runtime(agent).open_call(agent)?;
        if self.read_bytes > MAX_READ_BYTES - MAX_PREVIEW {
            return Err(Error::Busy);
        }
        let preview = call.and_then(|call| self.previews.after(call, stream, from));
        self.read_bytes += preview.as_ref().map_or(0, |preview| preview.bytes.len());
        Ok(Reply::Preview(preview))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::mem;

    use super::*;
    use crate::agent::{Output, Status, Template, TenantId};
    use crate::node::{Cluster, Request};

    const CALL: CallId = CallId(1);

    fn part(stream: u64, offset: u64, bytes: &[u8]) -> Preview {
        Preview {
            stream,
            offset,
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn a_client_gets_what_it_has_not_seen_and_all_of_a_reply_that_starts_over() {
        let mut previews = Previews::default();
        previews.add(CALL, &part(7, 0, b"one "));
        previews.add(CALL, &part(7, 4, b"two"));
        assert_eq!(previews.after(CALL, 0, 0), Some(part(7, 0, b"one two")));
        assert_eq!(previews.after(CALL, 7, 4), Some(part(7, 4, b"two")));
        assert_eq!(previews.after(CALL, 7, 7), Some(part(7, 7, b"")));
        assert_eq!(previews.after(CALL, 7, 99), Some(part(7, 7, b"")));

        previews.add(CALL, &part(8, 0, b"1"));
        assert_eq!(previews.after(CALL, 7, 7), Some(part(8, 0, b"1")));
    }

    #[test]
    fn a_long_reply_keeps_its_latest_bytes_and_says_where_they_start() {
        let mut previews = Previews::default();
        previews.add(CALL, &part(7, 0, b"old"));
        let long = part(7, 3, &vec![1; MAX_PREVIEW]);
        previews.add(CALL, &long);
        assert_eq!(previews.after(CALL, 7, 0), Some(long));
    }

    #[test]
    fn a_preview_lasts_until_its_call_has_a_result_and_shares_the_read_budget() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Cluster {
            nodes: BTreeMap::from([(1, "127.0.0.1:0".parse().unwrap())]),
            depth: 0,
        };
        let mut node = Node::open(dir.path(), 1, cluster).unwrap();
        let agent = AgentId(1);
        node.add(agent, TenantId(1), &Template::new(b"")).unwrap();
        let ask = |node: &mut Node| {
            let (stream, from) = (7, 1);
            let request = Request::Preview {
                agent,
                stream,
                from,
            };
            node.receive(9, request).unwrap();
            let [(9, reply)] = &mem::take(&mut node.replies)[..] else {
                panic!("one reply");
            };
            reply.clone()
        };
        assert_eq!(ask(&mut node), Reply::NotLeader(None));
        node.runtime(agent).campaign().unwrap();
        node.propose().unwrap();
        node.runtime(agent).send(agent, b"event").unwrap();
        for job in node.take_jobs().unwrap() {
            node.finish(job.answer(Status::Waiting, vec![Output::Call(vec![1])]));
        }
        let call = node.propose().unwrap().remove(0);
        assert_eq!(ask(&mut node), Reply::Preview(None));

        node.previews.add(call.id, &part(7, 0, b"text"));
        assert_eq!(ask(&mut node), Reply::Preview(Some(part(7, 1, b"ext"))));
        assert_eq!(node.read_bytes, 3);
        node.read_bytes = MAX_READ_BYTES;
        assert_eq!(ask(&mut node), Reply::Busy);

        for fails in [false, true] {
            node.previews.add(call.id, &part(7, 0, b"text"));
            if fails {
                node.fail(&call, "late").unwrap();
            } else {
                node.resume(&call, b"text").unwrap();
            }
            assert_eq!(node.previews.after(call.id, 0, 0), None);
        }
    }
}
