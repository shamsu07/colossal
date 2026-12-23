//! The users of the agents. Each sends its agent an event, waits for the answer, checks it, and
//! thinks for a while before it asks again.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use colossal::{AgentId, Client, Cluster, Error, Handle, RequestId};

use super::{Kind, Result};

/// Threads that play the users of one kind of agent.
const PLAYERS: usize = 8;
const REPORT: Duration = Duration::from_secs(60);
/// Most of the fuel that a step may burn.
const ROUNDS: u64 = 10_000_000;

/// What one event took.
struct Sample {
    tenant: usize,
    /// Until the event was committed.
    sent: Duration,
    /// Until its user saw the answer.
    seen: Duration,
    /// Between the agent's first and last step, less what the services took.
    added: Duration,
    refused: u32,
}

/// An agent and its only user.
struct Seat {
    agent: AgentId,
    /// What the kind's events carry after their name.
    argument: Option<u64>,
    sequence: u64,
    turn: Turn,
}

enum Turn {
    /// The user thinks until then.
    Pause(Instant),
    Wait {
        since: Instant,
        sent: Duration,
        refused: u32,
        look: Instant,
        every: Duration,
    },
}

/// How the users of a run behave.
#[derive(Clone, Copy)]
struct Pace {
    speed: f64,
    until: Instant,
    /// How long an agent may take before we call it stuck.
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
        patience: Duration::from_secs(600)
            .div_f64(speed)
            .max(Duration::from_secs(60)),
    };
    let (samples, taken) = mpsc::channel();
    let players: Vec<_> = tables
        .into_iter()
        .map(|(kind, client, seats)| {
            let samples = samples.clone();
            thread::spawn(move || (kind.name, play(&kind, client, seats, pace, &samples)))
        })
        .collect();
    drop(samples);
    report(mix, &taken);

    let mut finished = 0;
    let mut stuck = BTreeMap::new();
    for player in players {
        let (name, (events, late)) = player.join().map_err(|_| "a player failed")?;
        finished += events;
        if late > 0 {
            *stuck.entry(name).or_insert(0) += late;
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
            sequence: 0,
            turn: Turn::Pause(now + arrival),
        });
    }
    Ok(tables)
}

/// Plays the users of `seats` until it is time to stop, and then waits for the last answers.
/// Returns how many events finished, and how many agents never did.
fn play(
    kind: &Kind,
    mut client: Client,
    mut seats: Vec<Seat>,
    pace: Pace,
    samples: &mpsc::Sender<Sample>,
) -> (u64, u32) {
    let (mut finished, mut stuck) = (0, 0);
    while !seats.is_empty() {
        let mut next = Instant::now() + Duration::from_millis(100);
        seats.retain_mut(|seat| {
            let now = Instant::now();
            match &mut seat.turn {
                Turn::Pause(_) if now >= pace.until => {
                    finished += seat.sequence;
                    return false;
                }
                Turn::Pause(at) if now >= *at => {
                    seat.sequence += 1;
                    let refused = ask(&mut client, kind, seat);
                    let every = Duration::from_millis(5);
                    seat.turn = Turn::Wait {
                        since: now,
                        sent: now.elapsed(),
                        refused,
                        look: Instant::now() + every,
                        every,
                    };
                }
                Turn::Wait {
                    since,
                    sent,
                    refused,
                    look,
                    every,
                } if now >= *look => {
                    let state = client.state(seat.agent).expect("the cluster answers");
                    assert!(
                        !state.contains_key("gap"),
                        "agent {} missed one",
                        seat.agent
                    );
                    let number = |key| state.get(key).map_or(0, |n| n.parse().expect("a number"));
                    if number("count") == seat.sequence {
                        let added = number("took").saturating_sub(number("waited"));
                        let _ = samples.send(Sample {
                            tenant: kind.tenant,
                            sent: *sent,
                            seen: since.elapsed(),
                            added: Duration::from_millis(added),
                            refused: *refused,
                        });
                        seat.turn = Turn::Pause(now + kind.pause.div_f64(pace.speed));
                    } else if since.elapsed() > pace.patience {
                        finished += seat.sequence - 1;
                        stuck += 1;
                        return false;
                    } else {
                        *every = (*every * 2).min(Duration::from_millis(250));
                        *look = Instant::now() + *every;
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
    (finished, stuck)
}

/// Sends the seat's next event, and returns how often the cluster was too busy to take it.
fn ask(client: &mut Client, kind: &Kind, seat: &Seat) -> u32 {
    let mut refused = 0;
    if kind.name == "rogue" {
        // Each of the ways to fail in turn. It must not keep the proper event from its agent.
        let way = 1 + seat.sequence % 4;
        refused += send(client, seat.agent, &format!("0 rogue {way}"));
    }
    let argument = seat.argument.map(|argument| format!(" {argument}"));
    let argument = argument.unwrap_or_default();
    let event = format!("{} {}{argument}", seat.sequence, kind.name);
    refused + send(client, seat.agent, &event)
}

fn send(client: &mut Client, agent: AgentId, event: &str) -> u32 {
    let request = RequestId::random().expect("the system has randomness");
    let mut refused = 0;
    loop {
        match client.send_once(request, agent, event.as_bytes()) {
            Ok(()) => return refused,
            Err(Error::Busy) => {
                refused += 1;
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("agent {agent}: {err}"),
        }
    }
}

/// Prints what each kind did, every minute and in all.
fn report(mix: &[Kind], taken: &mpsc::Receiver<Sample>) {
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
                return;
            }
        }
    }
}

/// The times are the median, the 99th percentile and the longest.
fn summarize(mix: &[Kind], samples: &[Sample], over: Duration) {
    for kind in mix {
        let samples: Vec<_> = samples
            .iter()
            .filter(|sample| sample.tenant == kind.tenant)
            .collect();
        if samples.is_empty() {
            println!("  {:<8} none finished", kind.name);
            continue;
        }
        let of = |pick: fn(&Sample) -> Duration| {
            let mut times: Vec<_> = samples.iter().map(|sample| pick(sample)).collect();
            times.sort_unstable();
            let at = |percent: usize| times[(times.len() * percent).div_ceil(100) - 1];
            format!("{:.1?} {:.1?} {:.1?}", at(50), at(99), at(100))
        };
        println!(
            "  {:<8} {:>7} done {:>6.1}/s | commit {} | answer {} | added {} | busy {}",
            kind.name,
            samples.len(),
            f64::from(u32::try_from(samples.len()).expect("few samples")) / over.as_secs_f64(),
            of(|sample| sample.sent),
            of(|sample| sample.seen),
            of(|sample| sample.added),
            samples.iter().map(|sample| sample.refused).sum::<u32>(),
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
