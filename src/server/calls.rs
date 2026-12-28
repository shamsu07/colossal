//! Calls, on their way from the node to a gateway and back.
//!
//! What a gateway can't make soon waits here, in a line for each key, as a name only. What to send
//! is read from the rows when its turn comes. A provider that wants to be left alone holds up its
//! own line and no other.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{io, mem};

use colossal_core::{
    Attempt, BoundaryId, CallState, Evidence, Found, GatewayId, Millis, Money, Price, Rows,
    Sending, Terms, Time, ToolKey, sealed_key,
};
use colossal_gateway::{
    Answer, Call, Meter, Network, News, Patience, Piece, Pool, PriceList, Prices, Refusal, Request,
    Secret, Setup, Tool,
};
use colossal_node::{Errand, Node};
use colossal_steps::PRICE_LIST;
use rustix::event::PollFd;

mod claims;
mod lines;
mod rows;
#[cfg(test)]
mod tests;

use claims::Claims;
use lines::{Keeper, Lines, Need, Turn};
use rows::{find, state, tool};

use super::seal::Seal;
use super::watch::Watcher;

/// What it takes to make agents' calls.
#[derive(Clone, Debug)]
pub struct Gateways {
    /// The `gateway` program.
    pub program: PathBuf,
    /// Where tools may be. A cluster for others has to say [`Network::Public`], or their agents reach
    /// what is behind its own walls.
    pub network: Network,
    /// The bytes that long answers may take up in each gateway. When they are used up, calls wait
    /// for each other. A 32nd of the machine's memory does, but no less than 64 MiB.
    pub answers: u64,
}

/// A gateway without calls ends after this. Its connections to providers end with it.
const IDLE: Duration = Duration::from_secs(60);
/// How long to wait before another gateway is started if one couldn't.
const AGAIN: Duration = Duration::from_secs(1);
const NEVER_LEFT: Evidence = Evidence::Failed {
    cost: Money::ZERO,
    pause: Millis(0),
};

/// An attempt that the node wants sent, until it hears what became of it.
#[derive(Debug)]
enum Sent {
    Waiting {
        /// The only one that may send it, if there is one.
        gateway: Option<GatewayId>,
        terms: Terms,
        deadline: Time,
    },
    Out {
        keeper: Keeper,
        sending: Sending,
        since: Instant,
    },
}

/// The tool's owner hasn't put the key there that it goes with.
struct NoKey;

pub(super) struct Calls {
    pool: Pool,
    seal: Arc<Seal>,
    network: Network,
    prices: Prices,
    /// Stands for no gateway, for calls that are to end without one.
    nobody: GatewayId,
    lines: Lines,
    sent: BTreeMap<Attempt, Sent>,
    claims: Claims,
    /// Gateways that are gone. The node doesn't know yet, since claims may still name them.
    ended: Vec<GatewayId>,
    /// Why no gateway starts, as far as it was reported.
    trouble: Option<String>,
    /// Whether a gateway may have said something.
    is_called: bool,
}

/// Waits until the gateways of an earlier start can surely send nothing any more. Whoever has the file
/// knows it of those that are given it.
pub(super) fn wait_for_the_last_ones(directory: &Path) -> io::Result<File> {
    let path = directory.join("gateways");
    let file = File::options().create(true).append(true).open(&path)?;
    if file.try_lock().is_err() {
        let path = path.display();
        eprintln!("waiting for the gateways of an earlier start, which have {path} open");
        file.lock()?;
    }
    Ok(file)
}

impl Calls {
    /// `lock` comes from [`wait_for_the_last_ones`].
    pub(super) fn new(gateways: Gateways, lock: File, seal: Arc<Seal>, node: &mut Node) -> Self {
        Self {
            seal,
            pool: Pool::new(Setup {
                program: gateways.program,
                answers: gateways.answers,
                lock,
                idle: IDLE,
            }),
            network: gateways.network,
            prices: Prices::Models(PriceList::shipped()),
            nobody: node.name_gateway(),
            lines: Lines::default(),
            sent: BTreeMap::new(),
            claims: Claims::default(),
            ended: Vec::new(),
            trouble: None,
            is_called: false,
        }
    }

    pub(super) fn poll_fds(&self) -> impl Iterator<Item = PollFd<'_>> {
        self.pool.poll_fds()
    }

    /// Some of [`Self::poll_fds`] is ready.
    pub(super) fn woken(&mut self) {
        self.is_called = true;
    }

    /// Tells the node what became of its calls, and others of the answers that are on their way.
    pub(super) fn hear(
        &mut self,
        node: &mut Node,
        watcher: &mut Watcher,
        mut watch: impl FnMut(Piece),
    ) -> io::Result<()> {
        let is_due = self.pool.due().is_some_and(|due| due <= Instant::now());
        if !mem::take(&mut self.is_called) && !is_due {
            return Ok(());
        }
        for news in self.pool.pump() {
            match news {
                News::Piece(piece) => watch(piece),
                News::Settled(attempt, evidence) => {
                    if let Some(Sent::Out {
                        keeper,
                        sending,
                        since,
                    }) = self.sent.remove(&attempt)
                    {
                        self.pause(keeper, pause(&evidence, sending));
                        watcher.call(node.rows(), attempt, &evidence, since.elapsed())?;
                    }
                    node.settled(attempt, evidence);
                }
                News::Overcharged { attempt, by } => {
                    eprintln!("{attempt:?} cost {by:?} more than it could");
                }
                News::Ended(gateway) => self.ended.push(gateway),
            }
        }
        Ok(())
    }

    fn pause(&mut self, keeper: Keeper, Millis(pause): Millis) {
        if pause > 0 {
            let until = Instant::now() + Duration::from_millis(pause);
            self.lines.pause(keeper, until);
        }
    }

    /// Tells the node which gateways are gone. It takes the calls that are claimed for one of them for
    /// lost, but those that waited here never left. So the claims on their way have to land first.
    fn bury(&mut self, node: &mut Node) {
        let claims = &self.claims;
        let gone = |gateway: &mut GatewayId| !claims.has_one_for(*gateway);
        for ended in self.ended.extract_if(.., gone) {
            let waited = self.sent.extract_if(.., |_, sent| {
                matches!(sent, Sent::Waiting { gateway: Some(gateway), .. } if *gateway == ended)
            });
            for (attempt, _) in waited {
                node.settled(attempt, NEVER_LEFT);
            }
            node.gateway_ended(ended);
        }
    }

    /// Whether no gateway has a call.
    pub(super) fn is_idle(&self) -> bool {
        let is_out = |sent: &Sent| matches!(sent, Sent::Out { .. });
        !self.sent.values().any(is_out)
    }

    /// Finds a gateway for a `once` call, when it is its turn.
    pub(super) fn claim(&mut self, node: &mut Node, attempt: Attempt) -> io::Result<()> {
        self.claims.remove(attempt);
        match find(node.rows(), attempt)? {
            Some((_, found)) => self.lines.add(Keeper::of(&found), Need::Claim(attempt)),
            // The agent has lost the tool. The core says so once the call is claimed.
            None => node.claim(attempt, self.nobody),
        }
        Ok(())
    }

    /// Sends an attempt, when it is its turn.
    pub(super) fn send(&mut self, node: &mut Node, errand: &Errand) -> io::Result<()> {
        let Errand {
            attempt,
            gateway,
            terms,
            deadline,
            ref request,
        } = *errand;
        self.claims.remove(attempt);
        let Some(found) = tool(node.rows(), attempt, request)? else {
            node.settled(attempt, NEVER_LEFT);
            return Ok(());
        };
        let keeper = Keeper::of(&found);
        match gateway {
            // It has had its turn.
            Some(_) => self.lines.add_first(keeper, Need::Send(attempt)),
            None => self.lines.add(keeper, Need::Send(attempt)),
        }
        let sent = Sent::Waiting {
            gateway,
            terms,
            deadline,
        };
        self.sent.insert(attempt, sent);
        Ok(())
    }

    /// Ends an attempt that nobody waits for any more.
    pub(super) fn stop(&mut self, node: &mut Node, attempt: Attempt) {
        match self.sent.get(&attempt) {
            Some(Sent::Out { .. }) => self.pool.stop(attempt),
            Some(Sent::Waiting { .. }) => {
                self.sent.remove(&attempt);
                node.settled(attempt, NEVER_LEFT);
            }
            None => {}
        }
    }

    /// Hands the gateways what they have room for, from each line in turn.
    pub(super) fn go_on(&mut self, node: &mut Node) -> io::Result<()> {
        self.claims.tidy(node.rows())?;
        let mut lines = mem::take(&mut self.lines);
        lines.go_round(|keeper, need| self.take_turn(node, keeper, need))?;
        self.lines = lines;
        self.bury(node);
        Ok(())
    }

    /// Whether the log has nothing of it yet, so that it can wait until there is room.
    fn is_new(&self, need: Need) -> bool {
        match need {
            Need::Claim(_) => true,
            Need::Send(attempt) => matches!(
                self.sent.get(&attempt),
                Some(Sent::Waiting { gateway: None, .. })
            ),
        }
    }

    fn take_turn(&mut self, node: &mut Node, keeper: &Keeper, need: Need) -> io::Result<Turn> {
        if !self.pool.has_room(keeper.owner) || self.is_new(need) && !node.may_begin() {
            return Ok(Turn::Blocked);
        }
        match need {
            Need::Claim(attempt) => self.name(node, keeper, attempt),
            Need::Send(attempt) => self.hand_out(node, attempt),
        }
    }

    /// Has a `once` call claimed for the gateway that will send it.
    fn name(&mut self, node: &mut Node, keeper: &Keeper, attempt: Attempt) -> io::Result<Turn> {
        if !matches!(state(node.rows(), attempt)?, Some(CallState::Ready { .. })) {
            // Nobody waits for it any more.
            return Ok(Turn::Taken);
        }
        if !self.claims.has_room_for(attempt) {
            return Ok(Turn::Blocked);
        }
        let Some(gateway) = self.gateway(node, keeper.owner) else {
            return Ok(Turn::BlockedUntil(Instant::now() + AGAIN));
        };
        self.claims.add(attempt, gateway);
        node.claim(attempt, gateway);
        Ok(Turn::Taken)
    }

    /// The gateway for this owner's calls. None if none starts.
    fn gateway(&mut self, node: &mut Node, owner: BoundaryId) -> Option<GatewayId> {
        let gateway = self.pool.gateway(owner, || node.name_gateway());
        let trouble = gateway.as_ref().err().map(ToString::to_string);
        if let Some(trouble) = &trouble
            && self.trouble.as_ref() != Some(trouble)
        {
            eprintln!("no gateway starts: {trouble}");
        }
        self.trouble = trouble;
        gateway.ok()
    }

    /// Gives an attempt to the gateway of whoever has its tool now, which gets the tool's key too.
    fn hand_out(&mut self, node: &mut Node, attempt: Attempt) -> io::Result<Turn> {
        let Some(&Sent::Waiting {
            gateway: chosen,
            terms,
            deadline,
        }) = self.sent.get(&attempt)
        else {
            // It was stopped.
            return Ok(Turn::Taken);
        };
        let found = find(node.rows(), attempt)?;
        let Some((request, found)) = found else {
            return Ok(self.settle(node, attempt, NEVER_LEFT));
        };
        let Ok(secret) = self.secret(node.rows(), &found)? else {
            let answer = Answer::Refused(Refusal::NoKey).encode();
            let cost = Money::ZERO;
            return Ok(self.settle(node, attempt, Evidence::Answered { answer, cost }));
        };
        let Some(gateway) = self.gateway(node, found.owner) else {
            return Ok(Turn::BlockedUntil(Instant::now() + AGAIN));
        };
        if chosen.is_some_and(|chosen| chosen != gateway) {
            return Ok(self.settle(node, attempt, NEVER_LEFT));
        }
        let out = Sent::Out {
            keeper: Keeper::of(&found),
            sending: terms.sending,
            since: Instant::now(),
        };
        self.sent.insert(attempt, out);
        let Millis(patience) = found.tool.patience;
        let call = Call {
            attempt,
            meter: self.meter(&found.tool.price, &request.content),
            tool: Tool {
                name: found.name.0,
                address: found.tool.address,
                network: self.network,
                secret,
            },
            request: request.content,
            terms,
            deadline,
            patience: Patience {
                whole: Duration::from_millis(patience),
                ..Patience::default()
            },
        };
        self.pool.send(gateway, call);
        Ok(Turn::Taken)
    }

    /// The key that goes with this tool's calls, for a gateway of its owner and nobody else.
    fn secret(&self, rows: &dyn Rows, found: &Found) -> io::Result<Result<Option<Secret>, NoKey>> {
        let Some(ToolKey { name, header }) = &found.tool.key else {
            return Ok(Ok(None));
        };
        let owner = found.owner;
        let Some(sealed) = sealed_key(rows, owner, name)? else {
            return Ok(Err(NoKey));
        };
        let Some(key) = self.seal.open(owner, name, sealed) else {
            eprintln!("key {name:?} of {owner:?} wasn't sealed with this machine's key");
            return Ok(Err(NoKey));
        };
        let header = header.0.clone();
        Ok(Ok(Some(Secret { header, key })))
    }

    fn settle(&mut self, node: &mut Node, attempt: Attempt, evidence: Evidence) -> Turn {
        self.sent.remove(&attempt);
        node.settled(attempt, evidence);
        Turn::Taken
    }

    fn meter(&self, price: &Price, request: &[u8]) -> Option<Meter> {
        match price {
            Price::Fixed(price) => Some(Meter::Each(*price)),
            Price::List { name, .. } if name.0 == PRICE_LIST => {
                let request = Request::decode(request).ok()?;
                self.prices.quote(&request).meter
            }
            Price::List { .. } => None,
        }
    }
}

/// How long the provider wants no more calls.
fn pause(evidence: &Evidence, sending: Sending) -> Millis {
    match (evidence, sending) {
        (Evidence::Failed { pause, .. }, _) => *pause,
        // To the others, an answer that turns them away is a failure.
        (Evidence::Answered { answer, .. }, Sending::Once) => {
            Answer::decode(answer).map_or(Millis(0), |answer| answer.pause())
        }
        (Evidence::Answered { .. } | Evidence::Lost | Evidence::NotDone { .. }, _) => Millis(0),
    }
}
