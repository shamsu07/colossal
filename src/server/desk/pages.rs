//! Lists, a page at a time. The node does nothing else meanwhile, so each page reads little, and may
//! have fewer items than there is room for.

use std::ops::Range;

use colossal_core::{Key, Row, Rows};
use colossal_door::view;

use super::visitor::Result;

/// The rows and the bytes that one page reads at most, but for the last row.
const ROWS: usize = 1_000;
pub(crate) const BYTES: u64 = 1 << 20;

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
    let (mut bytes, mut last) = (0, None);
    for (seen, row) in rows.scan(&keys.start..&keys.end).enumerate() {
        let (key, row) = row?;
        if items.len() >= limit || seen >= ROWS || bytes > BYTES {
            let next = last.as_ref().map(cursor);
            return Ok(view::Page { items, next });
        }
        bytes += row.bytes();
        items.extend(view(&key, row)?);
        last = Some(key);
    }
    Ok(view::Page { items, next: None })
}

/// The first text after this one.
pub(crate) fn after(text: Option<&str>) -> String {
    text.map_or_else(String::new, |text| format!("{text}\0"))
}
