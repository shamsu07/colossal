//! What a leader says when its engine is another than the last leader's.

use super::*;

fn rebuilds(records: &[Record]) -> usize {
    let is_rebuild = |record: &&Record| matches!(record, Record::Rebuild { .. });
    records.iter().filter(is_rebuild).count()
}

#[test]
fn another_engine_is_in_the_log_before_what_it_ran_and_once() {
    let mut desk = Desk::new(picky).with_agent("a");
    for id in 2..4 {
        desk.make(id, "a");
    }
    desk.run_step();
    // The next leader is of another release.
    desk.depose();
    desk.engine = 1;
    let [first, second] = [desk.take_job().unwrap(), desk.take_job().unwrap()];
    for job in [&first, &second] {
        desk.ran(job.id, desk.step(job));
    }
    let records = desk.work.take_records();
    assert!(matches!(records[0], Record::Rebuild { build: it, .. } if it == build(1)));
    assert_eq!((records.len(), rebuilds(&records)), (3, 1));
    for record in records {
        desk.apply(record);
    }
    assert!(desk.work.builds.is_empty(), "the rows say it now");
    desk.make(4, "a");
    let job = desk.take_job().unwrap();
    desk.ran(job.id, desk.step(&job));
    assert_eq!(rebuilds(&desk.work.take_records()), 0);
    // One of the release before it may lead again.
    desk.depose();
    desk.engine = 0;
    let job = desk.take_job().unwrap();
    desk.ran(job.id, desk.step(&job));
    assert_eq!(rebuilds(&desk.work.take_records()), 1);
}

#[test]
fn a_turn_that_another_engine_runs_otherwise_fails_and_holds_nobody_up() {
    let mut desk = Desk::new(thinker).with_agent("a");
    desk.run_step();
    let attempt = desk.take_call().attempt;
    desk.depose();
    desk.engine = 1;
    let evidence = ANSWERED;
    desk.apply(Record::Settle { attempt, evidence });
    let job = desk.take_job().unwrap();
    let build = build(desk.engine);
    desk.ran(job.id, Ran::Diverged { build });
    desk.apply_proposed();
    let (_, head) = desk.agent();
    assert_eq!((head.held, head.turn), (None, job.run.next.turn));
    assert!(!matches!(head.stage, Stage::Open(_)), "{head:?}");
    desk.send("b");
    assert!(desk.take_job().is_some());
}
