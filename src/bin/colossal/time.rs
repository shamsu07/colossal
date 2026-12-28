//! Moments, as people say them: how far away they are, since a clock's time needs a time zone.

use std::time::{SystemTime, UNIX_EPOCH};

/// In milliseconds since 1970, as a cluster has it.
pub(crate) fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_millis());
    u64::try_from(now).unwrap_or(u64::MAX)
}

/// "in 5 minutes", or "5 minutes ago".
pub(crate) fn away(moment: u64) -> String {
    away_from(now(), moment)
}

fn away_from(now: u64, moment: u64) -> String {
    let seconds = now.abs_diff(moment) / 1_000;
    let units = [
        (86_400, "day"),
        (3_600, "hour"),
        (60, "minute"),
        (1, "second"),
    ];
    // Two of a unit are said in it, but one is said in smaller ones: 90 minutes.
    let unit = units.into_iter().find(|(length, _)| seconds >= 2 * length);
    let (length, unit) = unit.unwrap_or((1, "second"));
    let count = seconds / length;
    let plural = if count == 1 { "" } else { "s" };
    if moment >= now {
        format!("in {count} {unit}{plural}")
    } else {
        format!("{count} {unit}{plural} ago")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_are_said_in_the_unit_that_fits() {
        let now = 1_000_000_000;
        for (moment, text) in [
            (now, "in 0 seconds"),
            (now + 1_999, "in 1 second"),
            (now + 90_000, "in 90 seconds"),
            (now + 5 * 60_000, "in 5 minutes"),
            (now - 119 * 60_000, "119 minutes ago"),
            (now - 3 * 86_400_000, "3 days ago"),
        ] {
            assert_eq!(away_from(now, moment), text);
        }
    }
}
