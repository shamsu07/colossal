//! The machines, and the numbers to watch.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cluster {
    pub machines: Vec<Machine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub machine: u64,
    /// Where the others find it. None if there are no others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub role: Role,
    /// None if the machine that answered doesn't know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<Health>,
    /// Whether this is the machine that answered.
    pub here: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Leads,
    Follows,
    /// The others haven't heard of it for a while.
    Away,
}

/// Whether a machine can do a leader's work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Well,
    /// Even a program of ours fails there.
    WorkersFail,
    /// It is nearly full, so nothing new begins there.
    DiskFull,
    /// It was asked to end.
    Leaving,
    /// Its disk was empty, and it gets everything from the others.
    Filling,
}

/// The seven numbers of `kernel.md`, 3.12. Those that nobody has measured yet are left out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    /// Those that answered within ten seconds.
    pub partitions_answering: Option<f64>,
    /// From a message to its step, the 99th percentile.
    pub message_to_step_seconds: Option<f64>,
    /// To save a record on two machines, the 99th percentile.
    pub save_seconds: Option<f64>,
    pub agents_held: Option<f64>,
    pub disk_days_left: Option<f64>,
    pub restore_age_hours: Option<f64>,
    pub upload_lag_seconds: Option<f64>,
}

impl Metrics {
    /// In the text format of Prometheus.
    pub fn to_text(&self) -> String {
        let numbers = [
            ("partitions_answering", self.partitions_answering),
            ("message_to_step_seconds", self.message_to_step_seconds),
            ("save_seconds", self.save_seconds),
            ("agents_held", self.agents_held),
            ("disk_days_left", self.disk_days_left),
            ("restore_age_hours", self.restore_age_hours),
            ("upload_lag_seconds", self.upload_lag_seconds),
        ];
        let known = numbers.into_iter().filter_map(|(name, number)| {
            let number = number?;
            Some(format!(
                "# TYPE colossal_{name} gauge\ncolossal_{name} {number}\n"
            ))
        });
        known.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_that_nobody_measured_is_left_out() {
        let metrics = Metrics {
            save_seconds: Some(0.0021),
            ..Metrics::default()
        };
        let text = "# TYPE colossal_save_seconds gauge\ncolossal_save_seconds 0.0021\n";
        assert_eq!(metrics.to_text(), text);
    }
}
