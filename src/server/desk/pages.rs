//! Lists, a page at a time, and how much one read does. The node does nothing else meanwhile, so a
//! page may have fewer items than there is room for.

use std::ops::Range;
use std::time::{Duration, Instant};

use colossal_core::{Key, Row, Rows};
use colossal_door::view;

use super::visitor::Result;

/// The bytes that one read goes through, but for the last row.
pub(crate) const BYTES: u64 = 1 << 20;
/// How long one read goes on. Rows that aren't in memory can take a disk a tenth of a millisecond
/// each.
const TIME: Duration = Duration::from_millis(2);
/// Rows that are worth more time than that, so that short lists come whole.
const ROWS: usize = 16;

/// What one read has done, and whether that is enough.
pub(crate) struct Budget {
    rows: usize,
    bytes: u64,
    until: Instant,
}

impl Budget {
    pub(crate) fn new() -> Self {
        Self {
            rows: 0,
            bytes: 0,
            until: Instant::now() + TIME,
        }
    }

    pub(crate) fn spend(&mut self, bytes: u64) {
        self.rows += 1;
        self.bytes += bytes;
    }

    /// False at first, so that each read gets somewhere.
    pub(crate) fn is_spent(&self) -> bool {
        self.bytes > BYTES || (self.rows >= ROWS && Instant::now() >= self.until)
    }
}

/// Goes through the rows with these keys. `view` says what someone sees of one, or None to leave it
/// out, and `cursor` what stands for it in `?after=`.
pub(crate) fn page<T>(
    rows: &dyn Rows,
    keys: Range<Key>,
    limit: u32,
    cursor: impl Fn(&Key) -> String,
    mut view: impl FnMut(&Key, Row) -> Result<Option<T>>,
) -> Result<view::Page<T>> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut items = Vec::new();
    let mut budget = Budget::new();
    let mut last = None;
    for row in rows.scan(&keys.start..&keys.end) {
        let (key, row) = row?;
        if items.len() >= limit || budget.is_spent() {
            let next = last.as_ref().map(cursor);
            return Ok(view::Page { items, next });
        }
        budget.spend(row.bytes());
        items.extend(view(&key, row)?);
        last = Some(key);
    }
    Ok(view::Page { items, next: None })
}

/// The first text after this one.
pub(crate) fn after(text: Option<&str>) -> String {
    text.map_or_else(String::new, |text| format!("{text}\0"))
}
