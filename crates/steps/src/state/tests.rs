use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::Range;

use colossal_core::testing::State;
use colossal_core::{AgentId, Key, Part, RecordNumber, Row, Span};

use super::*;

const MB: usize = 1 << 20;

/// Rows that count the bytes of what is read of them.
struct Counted {
    rows: State,
    bytes: Cell<u64>,
}

impl Rows for Counted {
    fn get(&self, key: &Key) -> io::Result<Option<Row>> {
        Rows::get(&self.rows, key)
    }

    fn scan(&self, keys: Range<&Key>) -> Box<dyn Iterator<Item = io::Result<(Key, Row)>> + '_> {
        let rows = self.rows.scan(keys);
        Box::new(rows.inspect(|row| {
            let bytes = row.as_ref().map_or(0, |(_, row)| row.bytes());
            self.bytes.set(self.bytes.get() + bytes);
        }))
    }

    fn put(&mut self, _: Key, _: Row) -> io::Result<()> {
        unreachable!("a program only reads")
    }

    fn delete(&mut self, _: &Key) -> io::Result<()> {
        unreachable!("a program only reads")
    }
}

#[test]
#[ignore = "shows a fault: a list of 1 GB is in the node's memory before anyone looks at its length"]
fn no_more_of_a_list_is_read_than_a_worker_may_have() {
    const WORKER: usize = 64 * MB;
    let agent = AgentRef {
        id: AgentId(1),
        birth: RecordNumber(1),
    };
    let list = Name::from("list");
    let span = Row::Span(Span { start: 0, end: 80 });
    let mut rows: State = BTreeMap::from([(Key::Agent(agent, Part::List(list.clone())), span)]);
    for place in 0..80 {
        let key = Key::Agent(agent, Part::Item(list.clone(), place));
        rows.insert(key, Row::Bytes(vec![b'1'; MB]));
    }
    let rows = Counted {
        rows,
        bytes: Cell::new(0),
    };
    let what = r#"{"list":{"name":"list","from":0,"to":80}}"#;
    read(&rows, agent, what).unwrap();
    let most = u64::try_from(WORKER + 2 * MB).unwrap();
    assert!(rows.bytes.get() <= most, "{} bytes", rows.bytes.get());
}
