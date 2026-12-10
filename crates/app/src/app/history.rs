use std::collections::VecDeque;

use ssh_dash_core::HostStatus;

const MAX_CHECKS: usize = 60;

#[derive(Default)]
pub(super) struct ProbeHistory(VecDeque<Sample>);

pub(super) struct Sample {
    pub(super) status: HostStatus,
    pub(super) latency_ms: Option<u128>,
}

pub(super) struct Summary {
    pub(super) total: usize,
    pub(super) online: usize,
    pub(super) latency: Option<Latency>,
}

pub(super) struct Latency {
    pub(super) min: u128,
    pub(super) mean: u128,
    pub(super) max: u128,
}

impl ProbeHistory {
    pub(super) fn record(&mut self, status: HostStatus, latency_ms: Option<u128>) {
        if status == HostStatus::Unknown {
            return;
        }
        if self.0.len() == MAX_CHECKS {
            self.0.pop_front();
        }
        self.0.push_back(Sample {
            status,
            latency_ms: latency_ms.filter(|_| status.is_online()),
        });
    }

    pub(super) fn samples(&self) -> impl Iterator<Item = &Sample> {
        self.0.iter()
    }

    pub(super) fn summary(&self) -> Option<Summary> {
        if self.0.is_empty() {
            return None;
        }
        let mut online = 0;
        let mut count = 0;
        let mut total_latency = 0u128;
        let mut min = u128::MAX;
        let mut max = 0;
        for sample in &self.0 {
            online += usize::from(sample.status.is_online());
            if let Some(latency) = sample.latency_ms {
                count += 1;
                total_latency = total_latency.saturating_add(latency);
                min = min.min(latency);
                max = max.max(latency);
            }
        }
        Some(Summary {
            total: self.0.len(),
            online,
            latency: total_latency
                .checked_div(count)
                .map(|mean| Latency { min, mean, max }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{HostStatus, ProbeHistory};

    #[test]
    fn keeps_only_the_latest_checks_and_summarizes_successful_latencies() {
        let mut history = ProbeHistory::default();
        history.record(HostStatus::Unknown, None);
        assert!(history.summary().is_none());

        history.record(HostStatus::Online, Some(99));
        for _ in 0..56 {
            history.record(HostStatus::Offline, None);
        }
        history.record(HostStatus::AuthFailed, Some(200));
        history.record(HostStatus::Online, None); // profilo via proxy
        history.record(HostStatus::Online, Some(10));
        history.record(HostStatus::Online, Some(20));

        let summary = history.summary().unwrap();
        assert_eq!((summary.total, summary.online), (60, 3));
        let latency = summary.latency.unwrap();
        assert_eq!((latency.min, latency.mean, latency.max), (10, 15, 20));
    }
}
