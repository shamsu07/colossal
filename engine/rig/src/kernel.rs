//! Agents in the kernel: the core's rules, steps on locked workers, and the services of this rig.
//!
//! `rig kernel TURNS CALLS AGENT...` runs each agent's turns twice, all of them at once. The second
//! time its workers are killed now and then, which must not change anything.

use std::collections::{BTreeMap, BTreeSet};
use std::process::{self, Command};
use std::time::{Duration, Instant};
use std::{slice, thread};

use colossal_core::{
    AgentRef, Attempt, Evidence, Limits, Micros, Millis, Money, Name, Price, Record, Run, Sending,
    Step, StepResult, Tool, ToolRequest,
};
use colossal_gateway::{Request, Response};
use colossal_node::Ran;
use colossal_steps::Done;
use colossal_steps::testing::{HOME, World};
use colossal_worker::Tag;
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{Rng, SeedableRng};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::Result;
use crate::protocol::{Answer, Call};
use crate::services::{Plan, Services};
use crate::site::Site;
use crate::turn::Difference;

/// What the agents may call, and the addresses that belong to it.
const TOOLS: [(&str, &str); 8] = [
    ("anthropic", "https://api.anthropic.com/"),
    ("openai", "https://api.openai.com/"),
    ("firecrawl", "https://api.firecrawl.dev/"),
    ("duffel", "https://api.duffel.com/"),
    ("search", "https://search.example/"),
    ("east", "https://east.example/"),
    ("west", "https://west.example/"),
    ("notes", "https://notes.example/"),
];
/// What a call costs, in billionths of a dollar.
const COST: Money = Money(50_000_000);
/// What each step is said to have run. Programs see what is left of a turn's time, and no two runs
/// of a step take the same.
const RAN: Micros = Micros(5_000);
/// More rounds than this mean a turn that never ends.
const MOST_ROUNDS: usize = 20_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Workers {
    LeftAlone,
    KilledNowAndThen,
}

/// What a turn came to.
#[derive(Debug, Default, PartialEq, Eq)]
struct Turn {
    /// Each step's events, result and log.
    steps: Vec<String>,
    /// Each call that went out.
    calls: Vec<(Attempt, ToolRequest)>,
    end: Option<std::result::Result<(), String>>,
}

/// An agent with one turn to run.
struct Agent {
    turn: Turn,
    services: Services,
}

/// All turns of one agent's program.
pub(crate) struct Trial<'a> {
    site: &'a mut Site,
    world: World,
    agents: BTreeMap<AgentRef, Agent>,
    /// When the workers are killed, which comes from no seed of the world's.
    kills: Option<ChaCha20Rng>,
}

fn compare(turn: &Turn, other: &Turn) -> Option<Difference> {
    let count = turn.steps.len().max(other.steps.len());
    let step = |turn: &Turn, step| turn.steps.get(step).cloned().unwrap_or_default();
    (0..count)
        .map(|index| Difference {
            step: index,
            was: step(turn, index),
            is: step(other, index),
        })
        .find(|difference| difference.was != difference.is)
}

/// The end of a call never says "done twice", so this looks at what went out.
fn has_doubles(calls: &[(Attempt, ToolRequest)]) -> bool {
    let calls_of: BTreeSet<_> = calls.iter().map(|(attempt, _)| attempt.call).collect();
    calls_of.len() != calls.len()
}

pub(crate) fn run(mut arguments: impl Iterator<Item = String>) -> Result<()> {
    let turns = arguments.next().ok_or("how many turns?")?.parse()?;
    let calls = arguments.next().ok_or("how many calls a turn?")?.parse()?;
    println!("agent, turns, steps, calls, failed, workers killed");
    for name in arguments {
        let mut site = Site::new()?;
        let plan = Plan { open: 5, calls };
        let (left_alone, _) = trial(&mut site, &name, plan, turns, Workers::LeftAlone)?;
        let (killed, kills) = trial(&mut site, &name, plan, turns, Workers::KilledNowAndThen)?;
        let mut failed = Vec::new();
        for (seed, (turn, other)) in left_alone.iter().zip(&killed).enumerate() {
            if let Some(difference) = compare(turn, other) {
                return Err(format!("{name}, turn {seed}: {difference}").into());
            }
            if has_doubles(&turn.calls) {
                return Err(format!("{name}: turn {seed} made a call twice").into());
            }
            match &turn.end {
                Some(Ok(())) => {}
                Some(Err(why)) => failed.push(why),
                None => return Err(format!("{name}: turn {seed} has no end").into()),
            }
        }
        println!(
            "{name}, {turns}, {}, {}, {}, {kills}",
            left_alone
                .iter()
                .map(|turn| turn.steps.len())
                .sum::<usize>(),
            left_alone
                .iter()
                .map(|turn| turn.calls.len())
                .sum::<usize>(),
            failed.len(),
        );
        for example in failed.iter().take(2) {
            println!("{example}");
        }
    }
    Ok(())
}

fn trial(
    site: &mut Site,
    name: &str,
    plan: Plan,
    turns: u64,
    workers: Workers,
) -> Result<(Vec<Turn>, u64)> {
    let mut trial = Trial::new(site, name, plan, turns)?;
    trial.kills = (workers == Workers::KilledNowAndThen).then(|| ChaCha20Rng::seed_from_u64(1));
    let mut kills = 0;
    for _ in 0..MOST_ROUNDS {
        let Some(runs) = trial.ready() else {
            let turns = trial.agents.into_values().map(|agent| agent.turn);
            return Ok((turns.collect(), kills));
        };
        kills += u64::from(trial.round(&runs)?);
    }
    Err("the turns don't end".into())
}

/// A tool whose calls go out once, whatever becomes of them.
fn tool(address: &str) -> Result<Tool> {
    Ok(Tool {
        address: address.parse().map_err(|error| format!("{error:?}"))?,
        key: None,
        sending: Sending::Once,
        price: Price::Fixed(COST),
        room: 1 << 20,
        patience: Millis(120_000),
        ask_first: false,
    })
}

impl<'a> Trial<'a> {
    pub(crate) fn new(site: &'a mut Site, name: &str, plan: Plan, turns: u64) -> Result<Self> {
        let limits = Limits {
            all: Money(1_000_000_000_000),
            ..Limits::NONE
        };
        let mut world = World::new(1, limits);
        for (name, address) in TOOLS {
            world.put_tool(HOME, name, tool(address)?);
        }
        let program = site.add(&mut world, name)?;
        let mut trial = Self {
            site,
            world,
            agents: BTreeMap::new(),
            kills: None,
        };
        for seed in 0..turns {
            trial.make_agent(&program, seed, plan);
        }
        Ok(trial)
    }

    fn make_agent(&mut self, program: &Name, seed: u64, plan: Plan) {
        let message = json!({"question": format!("question {seed}"), "stream": seed % 2 == 1, "open": plan.open});
        let name = seed.to_string();
        let agent = self.world.make_agent(&name, program, &message.to_string());
        let turn = Turn::default();
        let services = Services::new(plan);
        self.agents.insert(agent, Agent { turn, services });
    }

    /// The next steps of all agents that have one. Lets time pass until there are any, and gives none
    /// if nothing is left to happen.
    pub(crate) fn ready(&mut self) -> Option<Vec<Run>> {
        while self.agents.values().any(|agent| agent.turn.end.is_none()) {
            let agents: Vec<_> = self.agents.keys().copied().collect();
            let next = agents.into_iter();
            let runs: Vec<_> = next
                .filter_map(|agent| self.world.next_run(agent))
                .collect();
            if !runs.is_empty() {
                return Some(runs);
            }
            if !self.world.wait() {
                break;
            }
        }
        None
    }

    /// Runs these steps, saves them, and has their calls answered. Says whether the workers were
    /// killed meanwhile.
    pub(crate) fn round(&mut self, runs: &[Run]) -> Result<bool> {
        let (done, killed) = self.steps(runs)?;
        // In the order of the agents, so that nothing depends on which worker was first.
        for (run, done) in runs.iter().zip(done) {
            self.save(run, done)?;
        }
        self.answer()?;
        Ok(killed)
    }

    /// Runs the step, and forgets what came of it.
    pub(crate) fn time(&mut self, run: &Run) -> Result<Duration> {
        let begun = Instant::now();
        self.steps(slice::from_ref(run))?;
        Ok(begun.elapsed())
    }

    fn steps(&mut self, runs: &[Run]) -> Result<(Vec<Done>, bool)> {
        let rows = &self.world.state;
        let mut tickets = Vec::new();
        for run in runs {
            let ticket = self.site.steps.start(rows, run)?;
            tickets.push(ticket.ok_or("too much waits for a start")?);
        }
        let mut killed = false;
        // Once a round and before the pool looks again, so that no step loses two workers. It would
        // count as the culprit.
        if let Some(random) = &mut self.kills
            && random.next_u32().is_multiple_of(3)
        {
            thread::sleep(Duration::from_micros(u64::from(random.next_u32() % 20_000)));
            let own = process::id().to_string();
            let kill = Command::new("pkill").args(["-KILL", "-P", &own]).status();
            killed = kill?.success();
        }
        let mut done = BTreeMap::new();
        while done.len() < tickets.len() {
            self.site.go_on(rows)?;
            let all = self.site.steps.take_done().into_iter();
            done.extend(all.map(|done| (done.ticket, done)));
        }
        let mut in_order = Vec::new();
        for ticket in tickets {
            let done = done.remove(&ticket).ok_or("a job is missing")?;
            in_order.push(done);
        }
        Ok((in_order, killed))
    }

    fn save(&mut self, run: &Run, done: Done) -> Result<()> {
        let Ran::Step {
            events,
            ran: _,
            digest,
            result,
            build: _,
        } = done.ran
        else {
            return Err(format!("{:?}: {:?}", done.ran, done.log).into());
        };
        let log = done.log.lines;
        let next = &run.next;
        let agent = self.agents.get_mut(&next.agent);
        let turn = &mut agent.ok_or("a step of nobody's")?.turn;
        turn.steps
            .push(format!("{events} {digest:?} {result:?} {log:?}"));
        match &result {
            StepResult::Open(_) => {}
            StepResult::Done { .. } => turn.end = Some(Ok(())),
            StepResult::Failed(why) => turn.end = Some(Err(why.clone())),
        }
        let step = Step {
            agent: next.agent,
            turn: next.turn,
            step: next.step,
            given: next.given.clone(),
            events,
            ran: RAN,
            digest,
            result,
        };
        let saved = self.world.save(Record::Step(step));
        saved
            .map(|_| ())
            .map_err(|refusal| format!("{refusal:?}").into())
    }

    /// Lets the services answer the calls that went out.
    fn answer(&mut self) -> Result<()> {
        for (attempt, asked) in self.world.take_calls() {
            let agent = self.agents.get_mut(&attempt.call.agent);
            let Agent { turn, services } = agent.ok_or("a call of nobody's")?;
            turn.calls.push((attempt, asked.clone()));
            let number = turn.calls.len();
            let request = Request::decode(&asked.content)?;
            let seed = Sha256::new()
                .chain_update(attempt.call.agent.id.0.to_le_bytes())
                .chain_update(number.to_le_bytes())
                .chain_update(&asked.content)
                .finalize();
            let mut random = ChaCha20Rng::from_seed(seed.into());
            let answer = services.answer(&call(&asked, &request)?, number, &mut random)?;
            let millis = 5 + u64::from(random.next_u32() % 8_000);
            // The call was made, and nobody hears of it.
            let is_lost = random.next_u32().is_multiple_of(16);
            let evidence = if is_lost {
                Evidence::Lost
            } else {
                evidence(answer)?
            };
            self.world.answer(attempt, millis, evidence);
        }
        Ok(())
    }
}

/// The call as this rig's services read it.
fn call(asked: &ToolRequest, request: &Request) -> Result<Call> {
    let headers = request.headers.iter();
    Ok(Call {
        tag: Tag::Number(0),
        method: format!("{:?}", request.method).to_uppercase(),
        url: asked.address.clone(),
        headers: headers
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        body: String::from_utf8(request.body.clone())?,
        bytes: None,
    })
}

fn evidence(answer: Answer) -> Result<Evidence> {
    Ok(match answer {
        Answer::Came {
            status,
            headers,
            body,
        } => {
            let body = body.into_bytes();
            let response = Response {
                status,
                headers,
                body,
            };
            Evidence::Answered {
                answer: colossal_gateway::Answer::Response(response).encode(),
                cost: COST,
            }
        }
        Answer::Lost { .. } => Evidence::Lost,
        Answer::Said { .. } | Answer::Rang {} => return Err("no answer to a call".into()),
    })
}
