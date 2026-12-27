//! What always holds between a leader's work and the rows, for tests.

use std::io;

use colossal_core::{
    CallState, Key, Part, Row, Rows, Task, is_inside, is_running, next_wake, tasks,
};

use super::steps::Stepping;
use super::{Wake, Work};

impl Work {
    /// Checks what can be told without knowing which records are under way.
    pub(crate) fn check(&self, rows: &dyn Rows) -> io::Result<()> {
        for task in tasks(rows) {
            match task? {
                Task::Step(agent) => {
                    let is_known = self.steps.contains_key(&agent);
                    let head = Key::Agent(agent, Part::Head);
                    let Some(Row::Agent(head)) = rows.get(&head)? else {
                        panic!("1: a step of {agent}, which is gone");
                    };
                    let is_stopped = !is_running(rows, head.boundary)?;
                    let mut looks = self
                        .looks
                        .iter()
                        .map(|look| is_inside(rows, agent, &look.inside()));
                    let is_looked_for = looks.any(|it| it.is_ok_and(|it| it));
                    assert!(
                        is_known || is_stopped || is_looked_for,
                        "1: nobody knows that {agent} has a step to do"
                    );
                }
                Task::Wake(..) => break,
                Task::Claim(_) | Task::Send(_) | Task::Stop(_) => {}
            }
        }
        let count = |is: fn(&Stepping) -> bool| self.steps.values().filter(|it| is(it)).count();
        let ready = count(|it| matches!(it, Stepping::Ready));
        let paused = count(|it| matches!(it, Stepping::Paused));
        let running = count(|it| matches!(it, Stepping::Running(_)));
        assert_eq!(
            (ready, running),
            self.ready.count(),
            "1: ready agents, and jobs"
        );
        assert_eq!(paused, self.paused.len(), "1: paused agents");
        for attempt in &self.out {
            let key = Key::Agent(attempt.call.agent, Part::Call(attempt.call.effect));
            let Some(Row::Call(call)) = rows.get(&key)? else {
                panic!("2: {attempt:?} is out, and its call is gone");
            };
            let is_sent = matches!(call.state, CallState::Sent { .. });
            assert!(is_sent && call.attempt == attempt.number, "2: {attempt:?}");
        }
        if let Some(due) = next_wake(rows)? {
            let is_awaited = match self.wake {
                Wake::Never => false,
                Wake::At(time) => time <= due,
                Wake::Ticking => true,
            };
            assert!(is_awaited, "4: {:?}, but {due:?} is due", self.wake);
        }
        Ok(())
    }
}
