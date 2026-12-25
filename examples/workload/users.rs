//! The users of the agents. Each sends its agent an event, waits for the answer, checks it, and
//! thinks for a while before it asks again.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use colossal::{AgentId, Client, Cluster, Error, Handle, RequestId, State};

use super::{Kind, Result};

/// Threads that play the users of one kind of agent.
const PLAYERS: usize = 8;
const REPORT: Duration = Duration::from_secs(60);
/// Most of the fuel that a step may burn.
const ROUNDS: u64 = 100_000_000;

/// How an event ended for its user.
#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Answered,
    /// Answered by an agent that was told that a call of its failed.
    CallFailed,
    /// The agent trapped or broke a rule.
    Failed,
    /// The agent's partition had no room for what it did.
    Refused,
    /// Neither an answer nor a failure, so the kernel lost it.
    Stuck,
}

/// What became of one event, and what it took.
struct Sample {
    kind: &'static str,
    outcome: Outcome,
    /// Until the event was committed.
    sent: Duration,
    /// Until its user saw the first of the answer, which only a `stream` shows before the end.
    first: Duration,
    /// Until its user saw how it ended.
    seen: Duration,
    /// Between the agent's first and last step, less what the services took.
    added: Duration,
    /// How often the cluster was too busy to take it, or had no leader to.
    busy: u32,
}

/// An agent and its only user.
struct Seat {
    agent: AgentId,
    /// What the kind's events carry after their name.
    argument: Option<u64>,
    /// Of the event to send next, or that the user waits on. One that failed is sent again.
    sequence: u64,
    /// What `rt.failed` said when the last event ended. The times in it are the leaders', so the
    /// user looks for a change and compares them with no other clock.
    failed: Option<String>,
    reading: Reading,
    turn: Turn,
}

/// What a user has read of an answer while it arrives.
#[derive(Default)]
struct Reading {
    stream: u64,
    text: Vec<u8>,
    began: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Turn {
    /// The user thinks until then.
    Pause(Instant),
    Wait {
        since: Instant,
        sent: Duration,
        busy: u32,
        look: Instant,
        every: Duration,
    },
}

/// How the users of a run behave.
#[derive(Clone, Copy)]
struct Pace {
    speed: f64,
    until: Instant,
    /// After this the kernel must have lost an event. A loop of 24 calls that waits for call slots
    /// and has a few slow ones takes less.
    patience: Duration,
}

pub(super) fn drive(
    mix: &[Kind],
    seconds: Duration,
    speed: f64,
    cluster: &Cluster,
    tls: Option<&[&str]>,
) -> Result<()> {
    let client = |tenant: usize| -> Result<Client> {
        let Some(dirs) = tls else {
            return Ok(Client::new(cluster.clone()));
        };
        let dir = dirs.get(tenant - 1).ok_or("give one TLS_DIR per kind")?;
        Ok(Client::with_tls(cluster.clone(), Path::new(dir))?)
    };

    let mut tables: Vec<(Kind, Client, Vec<Seat>)> = Vec::new();
    for kind in mix {
        let mut client_of_kind = client(kind.tenant)?;
        for seats in seat(kind, speed, &mut client_of_kind)? {
            tables.push((kind.clone(), client(kind.tenant)?, seats));
        }
    }
    let pace = Pace {
        speed,
        until: Instant::now() + seconds,
        patience: Duration::from_mins(30)
            .div_f64(speed)
            .max(Duration::from_secs(60)),
    };
    let (samples, taken) = mpsc::channel();
    let players: Vec<_> = tables
        .into_iter()
        .map(|(kind, client, seats)| {
            let samples = samples.clone();
            thread::spawn(move || play(&kind, client, seats, pace, &samples))
        })
        .collect();
    drop(samples);
    let samples = report(mix, &taken);
    for player in players {
        player.join().map_err(|_| "a player failed")?;
    }

    let mut finished = 0;
    let mut stuck = BTreeMap::new();
    for sample in samples {
        match sample.outcome {
            Outcome::Answered | Outcome::CallFailed => finished += 1,
            Outcome::Failed | Outcome::Refused => {}
            Outcome::Stuck => *stuck.entry(sample.kind).or_insert(0) += 1,
        }
    }
    if let Some(team) = mix.iter().find(|kind| kind.name == "team") {
        check_mail(&mut client(team.tenant)?, &team.agents)?;
    }
    println!("checked {finished} finished events, stuck agents: {stuck:?}");
    Ok(())
}

/// Shares out the agents of a kind among its players. Users don't all arrive at once.
fn seat(kind: &Kind, speed: f64, client: &mut Client) -> Result<Vec<Vec<Seat>>> {
    let count = u32::try_from(kind.agents.end - kind.agents.start)?;
    let now = Instant::now();
    let mut tables: Vec<Vec<Seat>> = (0..PLAYERS).map(|_| Vec::new()).collect();
    for (at, id) in kind.agents.clone().enumerate() {
        let agent = AgentId(id);
        let argument = match kind.name {
            "crunch" => Some(ROUNDS),
            "team" => {
                let Handle(handle) = client.grant(agent, after(id, &kind.agents))?;
                Some(handle)
            }
            _ => None,
        };
        let arrival = kind.pause.div_f64(speed) * (u32::try_from(at)? + 1) / count;
        tables[at % PLAYERS].push(Seat {
            agent,
            argument,
            sequence: 1,
            failed: None,
            reading: Reading::default(),
            turn: Turn::Pause(now + arrival),
        });
    }
    Ok(tables)
}

/// Plays the users of `seats` until it is time to stop, and then waits for the last answers.
#[expect(clippy::too_many_lines, reason = "step 3 replaces this")]
fn play(
    kind: &Kind,
    mut client: Client,
    mut seats: Vec<Seat>,
    pace: Pace,
    samples: &mpsc::Sender<Sample>,
) {
    while !seats.is_empty() {
        let mut next = Instant::now() + Duration::from_millis(100);
        seats.retain_mut(|seat| {
            let now = Instant::now();
            match seat.turn {
                Turn::Pause(_) if now >= pace.until => return false,
                Turn::Pause(at) if now >= at => {
                    let busy = ask(&mut client, kind, seat, pace.patience);
                    seat.reading = Reading::default();
                    let every = Duration::from_millis(5);
                    seat.turn = Turn::Wait {
                        since: now,
                        sent: now.elapsed(),
                        busy,
                        look: Instant::now() + every,
                        every,
                    };
                }
                Turn::Wait {
                    since,
                    sent,
                    busy,
                    look,
                    every,
                } if now >= look => {
                    let late = since.elapsed() > pace.patience;
                    let arrives =
                        kind.name == "stream" && seat.reading.read_on(&mut client, seat.agent);
                    let end = if arrives && !late {
                        None
                    } else {
                        ended(&mut client, seat, late)
                    };
                    if let Some((outcome, state)) = end {
                        if outcome == Outcome::Answered {
                            seat.reading.check(&state);
                        }
                        let added = number(&state, "took").saturating_sub(number(&state, "waited"));
                        let _ = samples.send(Sample {
                            kind: kind.name,
                            outcome,
                            sent,
                            first: seat.reading.began.map_or(since.elapsed(), |at| at - since),
                            seen: since.elapsed(),
                            added: Duration::from_millis(added),
                            busy,
                        });
                        match outcome {
                            Outcome::Answered | Outcome::CallFailed => seat.sequence += 1,
                            Outcome::Failed | Outcome::Refused => {}
                            Outcome::Stuck => {
                                let (agent, event) = (seat.agent, seat.sequence);
                                println!("{} agent {agent} is stuck on event {event}", kind.name);
                                return false;
                            }
                        }
                        seat.failed = state.get("rt.failed").cloned();
                        seat.turn = Turn::Pause(now + kind.pause.div_f64(pace.speed));
                    } else {
                        let most = if arrives { 50 } else { 250 };
                        let every = (every * 2).min(Duration::from_millis(most));
                        seat.turn = Turn::Wait {
                            since,
                            sent,
                            busy,
                            look: Instant::now() + every,
                            every,
                        };
                    }
                }
                Turn::Pause(_) | Turn::Wait { .. } => {}
            }
            next = next.min(match seat.turn {
                Turn::Pause(at) => at,
                Turn::Wait { look, .. } => look,
            });
            true
        });
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}

impl Reading {
    /// Reads what has come since the last look. False if no answer is arriving.
    fn read_on(&mut self, client: &mut Client, agent: AgentId) -> bool {
        let from = self.text.len() as u64;
        let part = match client.preview(agent, self.stream, from) {
            Ok(Some(part)) => part,
            Ok(None) | Err(Error::Busy | Error::NotServing) => return false,
            Err(err) => panic!("agent {agent}: {err}"),
        };
        if part.stream != self.stream {
            self.stream = part.stream;
            self.text.clear();
        }
        // Only a `huge` answer comes faster than its user reads, and no agent gets that.
        let start = usize::try_from(part.offset).expect("a small answer");
        self.text.resize(start, b'?');
        self.text.extend(part.bytes);
        self.began.get_or_insert_with(Instant::now);
        true
    }

    /// The agent must have got what its user read.
    fn check(&self, state: &State) {
        let line = self.text.iter().position(|&byte| byte == b'\n');
        let read = line.map_or(&[][..], |line| &self.text[line + 1..]);
        assert!(
            read.is_empty() || state["answer"].as_bytes().starts_with(read),
            "a user read another answer than the agent got"
        );
    }
}

/// How the event that the seat waits on ended, and its agent's state then. `None` if it hasn't and
/// isn't `late`, or if nobody can say because the agent's partition has no leader.
fn ended(client: &mut Client, seat: &Seat, late: bool) -> Option<(Outcome, State)> {
    let state = match client.state(seat.agent) {
        Ok(state) => state,
        Err(Error::Busy | Error::NotServing) if !late => return None,
        Err(err) => panic!("agent {}: {err}", seat.agent),
    };
    assert!(
        !state.contains_key("gap"),
        "agent {} missed one",
        seat.agent
    );
    let failed = state.get("rt.failed");
    let outcome = if number(&state, "count") == seat.sequence {
        if number(&state, "failed_calls") == 0 {
            Outcome::Answered
        } else {
            Outcome::CallFailed
        }
    } else if failed != seat.failed.as_ref() {
        if failed.is_some_and(|failed| failed.ends_with("refused")) {
            Outcome::Refused
        } else {
            Outcome::Failed
        }
    } else if late {
        Outcome::Stuck
    } else {
        return None;
    };
    Some((outcome, state))
}

fn number(state: &State, key: &str) -> u64 {
    state.get(key).map_or(0, |n| n.parse().expect("a number"))
}

/// Sends the seat's next event, and returns how often the cluster couldn't take it.
fn ask(client: &mut Client, kind: &Kind, seat: &Seat, patience: Duration) -> u32 {
    let argument = match kind.name {
        // Each of the ways to fail in turn.
        "rogue" => Some(1 + seat.sequence % 4),
        _ => seat.argument,
    };
    let argument = argument.map(|argument| format!(" {argument}"));
    let argument = argument.unwrap_or_default();
    let event = format!("{} {}{argument}", seat.sequence, kind.name);
    let request = RequestId::random().expect("the system has randomness");
    let start = Instant::now();
    let mut busy = 0;
    loop {
        match client.send_once(request, seat.agent, event.as_bytes()) {
            Ok(()) => return busy,
            Err(Error::Busy | Error::NotServing | Error::OutcomeUnknown)
                if start.elapsed() < patience =>
            {
                busy += 1;
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("agent {}: {err}", seat.agent),
        }
    }
}

/// Prints what each kind did, every minute and in all, and returns it.
fn report(mix: &[Kind], taken: &mpsc::Receiver<Sample>) -> Vec<Sample> {
    let start = Instant::now();
    let mut all: Vec<Sample> = Vec::new();
    let mut shown = 0;
    let mut due = start + REPORT;
    loop {
        match taken.recv_timeout(due.saturating_duration_since(Instant::now())) {
            Ok(sample) => all.push(sample),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                println!("after {:.0?}", start.elapsed());
                summarize(mix, &all[shown..], REPORT);
                shown = all.len();
                due += REPORT;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                println!("in all, {:.0?}", start.elapsed());
                summarize(mix, &all, start.elapsed());
                return all;
            }
        }
    }
}

/// The times are the median, the 99th percentile and the longest, of the events that were answered
/// with no call failing.
fn summarize(mix: &[Kind], samples: &[Sample], over: Duration) {
    for kind in mix {
        let samples: Vec<_> = samples
            .iter()
            .filter(|sample| sample.kind == kind.name)
            .collect();
        let count = |outcome| {
            let ended = samples.iter().filter(|sample| sample.outcome == outcome);
            u32::try_from(ended.count()).expect("few samples")
        };
        let of = |pick: fn(&Sample) -> Duration| {
            let answered = samples
                .iter()
                .filter(|sample| sample.outcome == Outcome::Answered);
            let mut times: Vec<_> = answered.map(|sample| pick(sample)).collect();
            if times.is_empty() {
                return "-".to_owned();
            }
            times.sort_unstable();
            let at = |percent: usize| times[(times.len() * percent).div_ceil(100) - 1];
            format!("{:.1?} {:.1?} {:.1?}", at(50), at(99), at(100))
        };
        let answered = count(Outcome::Answered);
        println!(
            "  {:<8} {answered:>7} done {:>6.1}/s | commit {} | first {} | answer {} | added {} | \
             busy {} | \
             {} done with a failed call, {} failed, {} refused, {} stuck",
            kind.name,
            f64::from(answered) / over.as_secs_f64(),
            of(|sample| sample.sent),
            of(|sample| sample.first),
            of(|sample| sample.seen),
            of(|sample| sample.added),
            samples.iter().map(|sample| sample.busy).sum::<u32>(),
            count(Outcome::CallFailed),
            count(Outcome::Failed),
            count(Outcome::Refused),
            count(Outcome::Stuck),
        );
    }
}

/// The agent that `id` sends its messages to.
fn after(id: u64, team: &Range<u64>) -> AgentId {
    AgentId(if id + 1 == team.end {
        team.start
    } else {
        id + 1
    })
}

/// Each agent of a team gets one message for each event that the one before it finished.
fn check_mail(client: &mut Client, team: &Range<u64>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    for id in team.clone() {
        let next = after(id, team);
        let sent = client.state(AgentId(id))?.remove("count");
        loop {
            let got = client.state(next)?.remove("mail");
            if got == sent {
                break;
            }
            if Instant::now() > deadline {
                return Err(format!("agent {next} got {got:?} of {sent:?} messages").into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}
