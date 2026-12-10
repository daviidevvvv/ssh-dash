use std::collections::VecDeque;

use ssh_dash_core::HostStatus;

const MAX_CHECKS: usize = 60;

#[derive(Default)]
pub(super) struct ProbeHistory(VecDeque<Sample>);

#[derive(Clone, Copy)]
pub(super) struct Sample {
    cycle: u64,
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
    pub(super) fn record(&mut self, cycle: u64, status: HostStatus, latency_ms: Option<u128>) {
        if status == HostStatus::Unknown {
            return;
        }
        if self.0.len() == MAX_CHECKS {
            self.0.pop_front();
        }
        self.0.push_back(Sample {
            cycle,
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

/// Common axes for every row in the comparison. A column corresponds to one
/// refresh cycle even if some hosts were not configured or produced no result.
#[derive(Clone, Copy)]
pub(super) struct ComparisonScale {
    last: u64,
    pub(super) max_ms: u128,
}

impl ComparisonScale {
    pub(super) fn new<'a>(
        last: u64,
        histories: impl IntoIterator<Item = &'a ProbeHistory>,
    ) -> Self {
        let first = first_cycle(last);
        let max = histories
            .into_iter()
            .flat_map(ProbeHistory::samples)
            .filter(|sample| (first..=last).contains(&sample.cycle))
            .filter_map(|sample| sample.latency_ms)
            .max()
            .unwrap_or(0);
        let max_ms = [10, 20, 50, 100, 200, 500, 1000, 2000, 5000]
            .into_iter()
            .find(|&tick| tick >= max)
            .unwrap_or(max);
        Self { last, max_ms }
    }

    pub(super) fn columns(self) -> usize {
        self.last.min(MAX_CHECKS as u64) as usize
    }

    pub(super) fn row(self, history: &ProbeHistory) -> Vec<Option<Sample>> {
        let first = first_cycle(self.last);
        let mut row = vec![None; self.columns()];
        for sample in history.samples() {
            if (first..=self.last).contains(&sample.cycle) {
                row[(sample.cycle - first) as usize] = Some(*sample);
            }
        }
        row
    }
}

fn first_cycle(last: u64) -> u64 {
    last.saturating_sub((MAX_CHECKS - 1) as u64).max(1)
}

#[cfg(test)]
mod tests {
    use super::{ComparisonScale, HostStatus, ProbeHistory};

    #[test]
    fn keeps_only_the_latest_checks_and_summarizes_successful_latencies() {
        let mut history = ProbeHistory::default();
        history.record(1, HostStatus::Unknown, None);
        assert!(history.summary().is_none());

        history.record(1, HostStatus::Online, Some(99));
        for cycle in 2..=57 {
            history.record(cycle, HostStatus::Offline, None);
        }
        history.record(58, HostStatus::AuthFailed, Some(200));
        history.record(59, HostStatus::Online, None); // profilo via proxy
        history.record(60, HostStatus::Online, Some(10));
        history.record(61, HostStatus::Online, Some(20));

        let summary = history.summary().unwrap();
        assert_eq!((summary.total, summary.online), (60, 3));
        let latency = summary.latency.unwrap();
        assert_eq!((latency.min, latency.mean, latency.max), (10, 15, 20));
    }
    #[test]
    fn aligns_cycles_and_uses_one_latency_ceiling_for_every_host() {
        let mut first = ProbeHistory::default();
        first.record(1, HostStatus::Online, Some(1000)); // outside the compared window
        first.record(3, HostStatus::Online, Some(9));
        first.record(62, HostStatus::AuthFailed, Some(90));
        let mut second = ProbeHistory::default();
        second.record(61, HostStatus::Online, Some(25));
        second.record(62, HostStatus::Online, None);
        let scale = ComparisonScale::new(62, [&first, &second]);
        assert_eq!(scale.max_ms, 50);
        assert_eq!(scale.columns(), 60);
        let a = scale.row(&first);
        let b = scale.row(&second);
        assert_eq!(a[0].unwrap().latency_ms, Some(9));
        assert!(a[58].is_none());
        assert_eq!(b[58].unwrap().latency_ms, Some(25));
        assert_eq!(a[59].unwrap().status, HostStatus::AuthFailed);
        assert!(b[59].unwrap().latency_ms.is_none());

        let blank = ComparisonScale::new(0, [&first, &second]);
        assert!(blank.row(&first).is_empty());
        assert_eq!(blank.max_ms, 10);
    }
}
