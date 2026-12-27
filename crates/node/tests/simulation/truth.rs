//! What the log says, in memory: the records that any machine applied, and the rows they lead to.
//!
//! Every machine's records are compared with it, and it never takes one back. So a record that was
//! lost after one machine acted on it shows up as another in its place.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::rc::Rc;

use colossal_core::testing::{
    History, State, assert_same, check, check_arrivals, check_named_state, check_right_of,
    is_allowed, who_may,
};
use colossal_core::{
    Agent, AgentRef, Attempt, BoundaryChange, BoundaryId, CallName, Caller, Command, Digest, Due,
    Entry, Error, Evidence, Key, NewAgent, Part, Record, RecordNumber, Refusal, RequestId, Row,
    Rows, Section, Sending, StuckCause, Task, Time, Verdict, apply, find_tool,
};
use colossal_node::Submission;

use crate::people::Wish;

/// The rows are kept for so many records back, for machines that lag behind.
const KEPT: usize = 200;

#[derive(Default)]
pub(crate) struct Truth {
    entries: BTreeMap<RecordNumber, (Entry, Result<(), Refusal>)>,
    /// The rows after the last records.
    states: BTreeMap<RecordNumber, Rc<State>>,
    history: History,
    /// The attempts that a record allowed to go out, and where their money counts.
    allowed: BTreeMap<Attempt, BoundaryId>,
    /// The calls that someone agreed to, with the hash of the request, and until when.
    agreed: BTreeMap<CallName, (Digest, Time)>,
    /// How often a step had to wait because of a limit on steps.
    put_off: u64,
    /// How often a turn failed since it came to something else on another engine.
    other_engine: u64,
    accepted: BTreeMap<(Caller, RequestId), RecordNumber>,
    /// The attempts that were said not to have happened.
    denied: BTreeSet<Attempt>,
    /// The attempts of `once` calls that were said to be lost since the last look.
    lost: Vec<Attempt>,
    /// The texts from outside, all different, with the records that brought them.
    texts: BTreeMap<Vec<u8>, RecordNumber>,
}

impl Truth {
    pub(crate) fn last(&self) -> RecordNumber {
        let last = self.entries.last_key_value();
        last.map_or(RecordNumber(0), |(number, _)| *number)
    }

    pub(crate) fn state(&self) -> Rc<State> {
        let last = self.states.last_key_value();
        last.map(|(_, state)| state.clone()).unwrap_or_default()
    }

    pub(crate) fn entry(&self, number: RecordNumber) -> &(Entry, Result<(), Refusal>) {
        &self.entries[&number]
    }

    pub(crate) fn numbers(&self) -> impl Iterator<Item = RecordNumber> {
        self.entries.keys().copied()
    }

    pub(crate) fn is_denied(&self, attempt: Attempt) -> bool {
        self.denied.contains(&attempt)
    }

    pub(crate) fn take_lost(&mut self) -> Vec<Attempt> {
        mem::take(&mut self.lost)
    }

    /// Someone heard that this record was refused. If a copy of it was accepted all the same, that
    /// was later.
    pub(crate) fn check_refused(&self, submission: Submission, refusal: Refusal) {
        let Submission { request, command } = submission;
        let record = Record::Outside { request, command };
        let is_this = |(_, (entry, result)): &(&RecordNumber, &(Entry, _))| {
            entry.record == record && *result == Err(refusal)
        };
        let refused = self.entries.iter().find(is_this);
        let (refused, _) = refused.expect("a record says so");
        let accepted = self.accepted.get(&(request.caller, request.id));
        let is_forgotten = refusal == Refusal::RequestExpired;
        assert!(
            is_forgotten || accepted.is_none_or(|accepted| accepted > refused),
            "{record:?} was accepted before"
        );
    }

    /// The boundary that pays for this attempt.
    pub(crate) fn payer(&self, attempt: Attempt) -> BoundaryId {
        let payer = self.allowed.get(&attempt).copied();
        payer.unwrap_or_else(|| panic!("{attempt:?} was never allowed to go out"))
    }

    /// Takes in what a machine applied, in its order.
    pub(crate) fn take(&mut self, entries: Vec<Entry>) {
        for entry in entries {
            if let Some((known, _)) = self.entries.get(&entry.number) {
                assert_eq!(*known, entry, "two machines applied different records");
            } else {
                self.add(entry);
            }
        }
    }

    fn add(&mut self, entry: Entry) {
        let (number, last) = (entry.number, self.last());
        assert!(number > last, "{number:?} was left out by others");
        let before = self.state();
        let mut after = State::clone(&before);
        let result = apply(&mut after, entry.clone());
        let result = match result {
            Ok(applied) => {
                self.note_yes(&entry.record, clock(&after));
                self.note(&after, &applied.tasks);
                Ok(())
            }
            Err(Error::Refused(refusal)) => Err(refusal),
            Err(Error::Rows(error)) => panic!("{entry:?}: {error}"),
        };
        if let Record::Outside { request, command } = &entry.record {
            let now = entry.time.max(clock(&before));
            let is_allowed = is_allowed(&before, request.caller, command, now);
            check_right_of(is_allowed, result.err());
        }
        match (&entry.record, &result) {
            (Record::Outside { request, command }, Ok(())) => {
                let twice = self.accepted.insert((request.caller, request.id), number);
                assert_eq!(twice, None, "{request:?} was accepted twice");
                self.note_command(command, number);
            }
            (Record::Settle { attempt, evidence }, Ok(()))
                if *evidence == Evidence::Lost && is_once(&before, *attempt) =>
            {
                self.lost.push(*attempt);
            }
            (
                Record::Stuck {
                    agent,
                    cause: StuckCause::Diverged,
                    ..
                },
                Ok(()),
            ) if head(&after, *agent).held.is_none() => self.other_engine += 1,
            _ => {}
        }
        check(&after);
        self.history.note(&before, &after);
        check_named_state(&before, &after, &entry.record);
        check_arrivals(&before, &after, &entry.record);
        self.entries.insert(number, (entry, result));
        self.states.insert(number, Rc::new(after));
        if self.states.len() > KEPT {
            self.states.pop_first();
        }
    }

    /// Someone who may want this now, or the first person.
    pub(crate) fn wish_of_someone(&self, command: Command) -> Wish {
        let state = self.state();
        let caller = who_may(&state, &command, clock(&state)).unwrap_or(Caller::FIRST);
        Wish { caller, command }
    }

    fn note_command(&mut self, command: &Command, number: RecordNumber) {
        match command {
            Command::MakeAgent {
                new: NewAgent { text, .. },
                ..
            }
            | Command::Message { text, .. } => {
                self.texts.insert(text.clone(), number);
            }
            Command::Settle { attempt, evidence } => {
                if matches!(evidence, Evidence::NotDone { .. }) {
                    self.denied.insert(*attempt);
                }
            }
            _ => {}
        }
    }

    fn note(&mut self, after: &State, tasks: &[Task]) {
        for task in tasks {
            if let Task::Wake(_, Due::Step(_)) = task {
                self.put_off += 1;
            }
            let Task::Send(attempt) = *task else {
                continue;
            };
            let boundary = head(after, attempt.call.agent).boundary;
            let twice = self.allowed.insert(attempt, boundary);
            assert_eq!(twice, None, "{attempt:?} was allowed twice");
            self.check_yes(after, attempt.call);
        }
    }

    fn note_yes(&mut self, record: &Record, now: Time) {
        if let Record::Outside { command, .. } = record
            && let Command::Decide(decision) = command
            && let Verdict::Yes { lasts } = decision.verdict
        {
            let agreed = (decision.digest, now.after(lasts));
            self.agreed.insert(decision.call, agreed);
        }
    }

    /// If its tool asks first, someone agreed to what goes out now.
    fn check_yes(&self, after: &State, call: CallName) {
        let part = |part| after.get(&Key::Agent(call.agent, part));
        let (Some(Row::Request(request)), Some(Row::Call(sent))) = (
            part(Part::Request(call.effect)),
            part(Part::Call(call.effect)),
        ) else {
            panic!("{call:?} goes out and isn't there");
        };
        let tool = find_tool(after, call.agent, &request.address, Some(&request.tool));
        if tool.unwrap().unwrap().tool.ask_first {
            let (digest, until) = self.agreed[&call];
            assert_eq!(digest, request.digest(sent.terms.worst));
            assert!(until > clock(after), "{call:?} goes out by an old yes");
        }
    }

    /// Compares a machine's rows with those that its last record leads to. If its disk is failing,
    /// what can't be read is left out.
    pub(crate) fn compare(&self, rows: &dyn Rows, applied: RecordNumber, is_failing: bool) {
        let Some(state) = self.states.get(&applied) else {
            return;
        };
        if !is_failing {
            return assert_same(rows, state);
        }
        for (key, row) in &**state {
            if let Ok(found) = rows.get(key) {
                assert_eq!(found.as_ref(), Some(row), "{key:?}");
            }
        }
    }

    /// Counts the records by what they say, and those that were refused.
    pub(crate) fn count(&self, seen: &mut BTreeMap<&'static str, u64>) {
        for (entry, result) in self.entries.values() {
            let what = match (&entry.record, result) {
                (_, Err(_)) => "refused",
                (Record::Step(_), _) => "steps",
                (
                    Record::Settle { evidence, .. }
                    | Record::Outside {
                        command: Command::Settle { evidence, .. },
                        ..
                    },
                    _,
                ) => match evidence {
                    Evidence::Answered { .. } => "answered",
                    Evidence::Failed { .. } => "failed",
                    Evidence::Lost => "lost",
                    Evidence::NotDone { .. } => "not done",
                },
                (Record::Claim { .. }, _) => "claims",
                (Record::Tick, _) => "ticks",
                (Record::Rebuild { .. }, _) => "rebuilds",
                (Record::Stuck { .. }, _) => "stuck",
                (
                    Record::Outside {
                        command:
                            Command::Boundary {
                                change: BoundaryChange::Entrust(_),
                                ..
                            },
                        ..
                    },
                    _,
                ) => "private",
                (
                    Record::Outside {
                        command: Command::Decide(_),
                        ..
                    },
                    _,
                ) => "decided",
                _ => "others",
            };
            *seen.entry(what).or_default() += 1;
        }
        *seen.entry("put off").or_default() += self.put_off;
        *seen.entry("other engine").or_default() += self.other_engine;
    }

    /// Nothing is left to do, and every message was used in its sender's order.
    pub(crate) fn check_end(&self) {
        let state = self.state();
        for (key, row) in &*state {
            match (key, row) {
                (Key::Agent(agent, Part::Head), Row::Agent(head)) => {
                    assert_eq!(head.inbox.events, 0, "{agent} has work left");
                    let open = (head.waits, head.calls, head.owed);
                    assert_eq!(open, (0, 0, 0), "{agent} waits");
                    self.check_order(&state, *agent);
                }
                (Key::Boundary(id, Section::Head), Row::Boundary(boundary)) => {
                    for tally in boundary.budget.spending {
                        assert_eq!(tally.held.0, 0, "{id} never got it back");
                    }
                }
                _ => {}
            }
        }
    }

    /// The agent's code notes the messages of each turn that is done in the list `seen`. A text from
    /// an agent begins with its name and the numbers that it counts up.
    fn check_order(&self, state: &State, agent: AgentRef) {
        let items = state.iter().filter_map(|(key, row)| match (key, row) {
            (Key::Agent(owner, Part::Item(list, _)), Row::Bytes(item))
                if *owner == agent && list.0 == "seen" =>
            {
                Some(item)
            }
            _ => None,
        });
        let mut last: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for item in items {
            let (sender, place) = if let Some(number) = self.texts.get(item) {
                (String::new(), vec![number.0])
            } else {
                let text = str::from_utf8(item).unwrap().trim_end();
                let mut words = text.split(':');
                let sender = words.next().unwrap().to_owned();
                (sender, words.map(|word| word.parse().unwrap()).collect())
            };
            if let Some(before) = last.insert(sender.clone(), place.clone()) {
                assert!(
                    before < place,
                    "{agent} saw {before:?} of {sender:?} before {place:?}"
                );
            }
        }
    }
}

fn clock(state: &State) -> Time {
    match state.get(&Key::Clock) {
        Some(Row::Time(time)) => *time,
        _ => Time(0),
    }
}

fn is_once(state: &State, attempt: Attempt) -> bool {
    let part = Part::Call(attempt.call.effect);
    let call = state.get(&Key::Agent(attempt.call.agent, part));
    matches!(call, Some(Row::Call(call)) if call.terms.sending == Sending::Once)
}

pub(crate) fn head(state: &State, agent: AgentRef) -> &Agent {
    match state.get(&Key::Agent(agent, Part::Head)) {
        Some(Row::Agent(head)) => head,
        other => panic!("{agent}: {other:?}"),
    }
}
