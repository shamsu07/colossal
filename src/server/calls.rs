//! Calls, on their way from the node to a gateway and back.
//!
//! What a gateway can't make soon waits here, in a line for each key, as a name only. What to send
//! is read from the rows when its turn comes. A provider that wants to be left alone holds up its
//! own line and no other.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{io, mem};

use colossal_core::{
    Attempt, BoundaryId, CallName, CallState, EffectId, Evidence, Found, GatewayId, Key, Millis,
    Money, Name, Part, Price, Row, Rows, Sending, Terms, Time, ToolRequest, find_tool,
};
use colossal_gateway::{
    Answer, Call, Meter, Network, News, Patience, Pool, PriceList, Prices, Refusal, Request, Setup,
    Tool,
};
use colossal_node::{Errand, Node, NodeId};
use colossal_steps::PRICE_LIST;
use rustix::event::PollFd;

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
/// How many claims may be on their way through the log. Whoever is named in one gets its call and
/// loses it if it dies, so calls that can't leave soon aren't claimed.
const MOST_CLAIMS: usize = 256;
/// A claim that takes longer was refused, or went with the lead.
const CLAIM: Duration = Duration::from_secs(1);
const NEVER_LEFT: Evidence = Evidence::Failed {
    cost: Money::ZERO,
    pause: Millis(0),
};

/// Whose calls wait for each other.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Keeper {
    owner: BoundaryId,
    what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum What {
    Key(Name),
    /// It has no key.
    Tool(Name),
}

/// An attempt that needs a gateway.
#[derive(Clone, Copy, Debug)]
enum Need {
    /// To be named in the claim of a `once` call.
    Claim(Attempt),
    /// To send it.
    Send(Attempt),
}

/// An attempt that the node wants sent, until it hears what became of it.
#[derive(Debug)]
enum Sent {
    Waiting {
        /// The only one that may send it, if there is one.
        gateway: Option<GatewayId>,
        terms: Terms,
        deadline: Time,
    },
    Out(Keeper, Sending),
}

#[derive(Debug, PartialEq, Eq)]
enum Turn {
    Taken,
    /// Nothing of this line can go on now.
    Blocked,
}

pub(super) struct Calls {
    machine: NodeId,
    pool: Pool,
    network: Network,
    prices: Prices,
    /// Stands for no gateway, for calls that are to end without one.
    nobody: GatewayId,
    lines: BTreeMap<Keeper, VecDeque<Need>>,
    /// The lines that aren't empty, by when their next turn is.
    turns: VecDeque<Keeper>,
    /// The lines in which nothing goes on before then.
    pauses: BTreeMap<Keeper, Instant>,
    sent: BTreeMap<Attempt, Sent>,
    claims: BTreeMap<Attempt, Instant>,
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
    pub(super) fn new(gateways: Gateways, lock: File, node: &mut Node, machine: NodeId) -> Self {
        Self {
            machine,
            pool: Pool::new(Setup {
                program: gateways.program,
                answers: gateways.answers,
                lock,
                idle: IDLE,
            }),
            network: gateways.network,
            prices: Prices::Models(PriceList::shipped()),
            nobody: node.name_gateway(),
            lines: BTreeMap::new(),
            turns: VecDeque::new(),
            pauses: BTreeMap::new(),
            sent: BTreeMap::new(),
            claims: BTreeMap::new(),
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

    /// When to go on even if nothing happens.
    pub(super) fn due(&self) -> Option<Instant> {
        self.pool
            .due()
            .into_iter()
            .chain(self.pauses.values().copied())
            .min()
    }

    /// Tells the node what became of its calls.
    pub(super) fn hear(&mut self, node: &mut Node) {
        let is_due = self.pool.due().is_some_and(|due| due <= Instant::now());
        if !mem::take(&mut self.is_called) && !is_due {
            return;
        }
        for news in self.pool.pump() {
            match news {
                // Nobody watches yet.
                News::Piece(_) => {}
                News::Settled(attempt, evidence) => {
                    if let Some(Sent::Out(keeper, sending)) = self.sent.remove(&attempt) {
                        self.pause(keeper, pause(&evidence, sending));
                    }
                    node.settled(attempt, evidence);
                }
                News::Overcharged { attempt, by } => {
                    eprintln!("{attempt:?} cost {by:?} more than it could");
                }
                News::Ended(gateway) => self.gateway_ended(node, gateway),
            }
        }
    }

    fn pause(&mut self, keeper: Keeper, Millis(pause): Millis) {
        if pause > 0 {
            let until = Instant::now() + Duration::from_millis(pause);
            let last = self.pauses.entry(keeper).or_insert(until);
            *last = until.max(*last);
        }
    }

    /// What was only waiting for this gateway never left, which nobody could say later.
    fn gateway_ended(&mut self, node: &mut Node, ended: GatewayId) {
        let waited = self.sent.extract_if(.., |_, sent| {
            matches!(sent, Sent::Waiting { gateway: Some(gateway), .. } if *gateway == ended)
        });
        for (attempt, _) in waited {
            node.settled(attempt, NEVER_LEFT);
        }
        node.gateway_ended(ended);
    }

    /// Finds a gateway for a `once` call, when it is its turn.
    pub(super) fn claim(&mut self, node: &mut Node, attempt: Attempt) -> io::Result<()> {
        self.claims.remove(&attempt);
        match find(node.rows(), attempt)? {
            Some((_, found)) => self.line(keeper(&found)).push_back(Need::Claim(attempt)),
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
        self.claims.remove(&attempt);
        let Some(found) = tool(node.rows(), attempt, request)? else {
            node.settled(attempt, NEVER_LEFT);
            return Ok(());
        };
        let line = self.line(keeper(&found));
        match gateway {
            // It has had its turn.
            Some(_) => line.push_front(Need::Send(attempt)),
            None => line.push_back(Need::Send(attempt)),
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
            Some(Sent::Out(..)) => self.pool.stop(attempt),
            Some(Sent::Waiting { .. }) => {
                self.sent.remove(&attempt);
                node.settled(attempt, NEVER_LEFT);
            }
            None => {}
        }
    }

    /// The line of this keeper, for something to be put into it.
    fn line(&mut self, keeper: Keeper) -> &mut VecDeque<Need> {
        self.lines.entry(keeper).or_insert_with_key(|keeper| {
            self.turns.push_back(keeper.clone());
            VecDeque::new()
        })
    }

    /// Hands the gateways what they have room for, from each line in turn.
    pub(super) fn go_on(&mut self, node: &mut Node) -> io::Result<()> {
        let now = Instant::now();
        self.pauses.retain(|_, until| *until > now);
        let mut blocked = VecDeque::new();
        while let Some(keeper) = self.turns.pop_front() {
            let Some(&need) = self.lines.get(&keeper).and_then(VecDeque::front) else {
                self.lines.remove(&keeper);
                continue;
            };
            match self.take_turn(node, &keeper, need)? {
                Turn::Taken => {
                    self.line(keeper.clone()).pop_front();
                    self.turns.push_back(keeper);
                }
                Turn::Blocked => blocked.push_back(keeper),
            }
        }
        self.turns = blocked;
        Ok(())
    }

    fn take_turn(&mut self, node: &mut Node, keeper: &Keeper, need: Need) -> io::Result<Turn> {
        if self.pauses.contains_key(keeper) || !self.pool.has_room(keeper.owner) {
            return Ok(Turn::Blocked);
        }
        match need {
            Need::Claim(attempt) => self.name(node, keeper, attempt),
            Need::Send(attempt) => self.hand_out(node, keeper, attempt),
        }
    }

    /// Whether the attempt still waits for what it needs. Another machine that leads now sees to it
    /// again, unless a gateway of this one was named already.
    fn is_wanted(&self, node: &Node, attempt: Attempt) -> io::Result<bool> {
        let chosen = match self.sent.get(&attempt) {
            Some(Sent::Waiting { gateway, .. }) => *gateway,
            Some(Sent::Out(..)) | None => None,
        };
        Ok(match state(node.rows(), attempt)? {
            Some(CallState::Ready { .. } | CallState::Sent { .. }) => {
                node.leader() == Some(self.machine)
            }
            Some(CallState::Claimed { gateway, .. }) => Some(gateway) == chosen,
            Some(CallState::Asking | CallState::Paused { .. } | CallState::Unknown { .. })
            | None => false,
        })
    }

    /// Has a `once` call claimed for the gateway that will send it.
    fn name(&mut self, node: &mut Node, keeper: &Keeper, attempt: Attempt) -> io::Result<Turn> {
        if !self.is_wanted(node, attempt)? {
            return Ok(Turn::Taken);
        }
        if self.claims.len() >= MOST_CLAIMS {
            self.claims.retain(|_, since| since.elapsed() < CLAIM);
            if self.claims.len() >= MOST_CLAIMS {
                return Ok(Turn::Blocked);
            }
        }
        let Some(gateway) = self.gateway(node, keeper) else {
            return Ok(Turn::Blocked);
        };
        self.claims.insert(attempt, Instant::now());
        node.claim(attempt, gateway);
        Ok(Turn::Taken)
    }

    /// The gateway for this keeper's calls. If there is none and none starts, its line has to wait.
    fn gateway(&mut self, node: &mut Node, keeper: &Keeper) -> Option<GatewayId> {
        let gateway = self.pool.gateway(keeper.owner, || node.name_gateway());
        let trouble = gateway.as_ref().err().map(ToString::to_string);
        if let Some(trouble) = &trouble {
            if self.trouble.as_ref() != Some(trouble) {
                eprintln!("no gateway starts: {trouble}");
            }
            let again = Instant::now() + AGAIN;
            self.pauses.insert(keeper.clone(), again);
        }
        self.trouble = trouble;
        gateway.ok()
    }

    /// Gives an attempt to a gateway, as the rows say now.
    fn hand_out(&mut self, node: &mut Node, keeper: &Keeper, attempt: Attempt) -> io::Result<Turn> {
        let Some(&Sent::Waiting {
            gateway: chosen,
            terms,
            deadline,
        }) = self.sent.get(&attempt)
        else {
            // It was stopped.
            return Ok(Turn::Taken);
        };
        let found = if self.is_wanted(node, attempt)? {
            find(node.rows(), attempt)?.filter(|(_, found)| self::keeper(found) == *keeper)
        } else {
            None
        };
        let Some((request, found)) = found else {
            return Ok(self.settle(node, attempt, NEVER_LEFT));
        };
        if found.tool.key.is_some() {
            // The core has no place for keys yet.
            let answer = Answer::Refused(Refusal::NoKey).encode();
            let cost = Money::ZERO;
            return Ok(self.settle(node, attempt, Evidence::Answered { answer, cost }));
        }
        let Some(gateway) = self.gateway(node, keeper) else {
            return Ok(Turn::Blocked);
        };
        if chosen.is_some_and(|chosen| chosen != gateway) {
            return Ok(self.settle(node, attempt, NEVER_LEFT));
        }
        let out = Sent::Out(keeper.clone(), terms.sending);
        self.sent.insert(attempt, out);
        let Millis(patience) = found.tool.patience;
        let call = Call {
            attempt,
            meter: self.meter(&found.tool.price, &request.content),
            tool: Tool {
                name: found.name.0,
                address: found.tool.address,
                network: self.network,
                secret: None,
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

fn keeper(found: &Found) -> Keeper {
    let what = match &found.tool.key {
        Some(key) => What::Key(key.name.clone()),
        None => What::Tool(found.name.clone()),
    };
    Keeper {
        owner: found.owner,
        what,
    }
}

/// What a call sends and the tool that it goes through, if its agent still has that.
fn find(rows: &dyn Rows, attempt: Attempt) -> io::Result<Option<(ToolRequest, Found)>> {
    let Some(request) = read(rows, attempt, Part::Request)? else {
        return Ok(None);
    };
    let found = tool(rows, attempt, &request)?;
    Ok(found.map(|found| (request, found)))
}

fn tool(rows: &dyn Rows, attempt: Attempt, request: &ToolRequest) -> io::Result<Option<Found>> {
    let agent = attempt.call.agent;
    let found = find_tool(rows, agent, &request.address, Some(&request.tool))?;
    Ok(found.ok())
}

/// What the log says of an attempt, if it is the last of its call.
fn state(rows: &dyn Rows, attempt: Attempt) -> io::Result<Option<CallState>> {
    let call: Option<colossal_core::Call> = read(rows, attempt, Part::Call)?;
    let call = call.filter(|call| call.attempt == attempt.number);
    Ok(call.map(|call| call.state))
}

fn read<T>(rows: &dyn Rows, attempt: Attempt, part: fn(EffectId) -> Part) -> io::Result<Option<T>>
where
    T: TryFrom<Row, Error = io::Error>,
{
    let CallName { agent, effect } = attempt.call;
    let row = rows.get(&Key::Agent(agent, part(effect)))?;
    row.map(T::try_from).transpose()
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
