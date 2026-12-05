//! Event-time Schmitt trigger for one authenticated, replayable stream partition.
use std::collections::VecDeque;

use ontobase_traits::{ActionControl, Error, Result, TimestampNs, async_trait};

fn invalid(reason: &'static str) -> Error {
    Error::InvalidInput {
        field: "stream bridge",
        reason: reason.into(),
    }
}

/// Durations use nanoseconds; values and thresholds use the source's fixed-point unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeConfig {
    pub low: i64,
    pub high: i64,
    pub window_ns: i64,
    pub enter_ns: i64,
    pub recover_ns: i64,
    pub sample_period_ns: i64,
    pub max_sample_gap: i64,
    pub max_window_samples: u32,
    pub checkpoint_every: u32,
}

impl BridgeConfig {
    pub fn validate(self) -> Result<()> {
        if self.low >= self.high
            || self.window_ns < self.sample_period_ns
            || self.sample_period_ns <= 0
            || self.max_sample_gap < self.sample_period_ns
            || self.enter_ns <= 0
            || self.recover_ns <= 0
            || !(1..=1_000_000).contains(&self.max_window_samples)
            || !(1..=1_000_000).contains(&self.checkpoint_every)
        {
            return Err(invalid("invalid thresholds, durations or bounds"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub seq: u64,
    pub at: TimestampNs,
    pub value: i64,
    /// Authority has acknowledged an event-time gap. This decision is part of raw replay.
    pub restart_window: bool,
}

/// Trusted, durable input adapter. The partition is opaque and host-bound. Before
/// acknowledging, verify the source belongs to this partition. A repeated sequence must
/// match the **entire** immutable sample; a mismatch returns IdempotencyConflict.
#[async_trait]
pub trait RawArchive: Send + Sync {
    async fn acknowledge(
        &self,
        partition: &[u8],
        sample: Sample,
        control: &ActionControl,
    ) -> Result<()>;
    /// Contiguous immutable samples starting at first. Return an empty page at end of log.
    async fn read(
        &self,
        partition: &[u8],
        first: u64,
        limit: usize,
        control: &ActionControl,
    ) -> Result<Vec<Sample>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    Enter,
    Recover,
}

/// A preview leaves the ring, dwell and offset untouched until durable publication succeeds.
pub struct Pending<'w> {
    window: &'w mut Window,
    sample: Sample,
    discard: usize,
    sum: i128,
    contiguous_since: i64,
    dwell_since: Option<i64>,
    first_seq: u64,
    active: bool,
    pub transition: Option<Transition>,
}

impl Pending<'_> {
    pub fn accept(self) {
        self.window.rows.drain(..self.discard);
        self.window.rows.push_back(self.sample);
        self.window.sum = self.sum;
        self.window.contiguous_since = self.contiguous_since;
        self.window.dwell_since = self.dwell_since;
        self.window.active = self.active;
    }

    /// Compact recovery cursor: raw details remain in the host archive.
    pub fn checkpoint(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(43);
        bytes.push(1);
        bytes.extend(self.first_seq.to_be_bytes());
        bytes.extend(self.sample.seq.to_be_bytes());
        bytes.extend(self.sample.at.0.to_be_bytes());
        bytes.extend(self.contiguous_since.to_be_bytes());
        bytes.push(u8::from(self.active));
        bytes.push(u8::from(self.dwell_since.is_some()));
        bytes.extend(self.dwell_since.unwrap_or(0).to_be_bytes());
        bytes
    }
}

pub struct Window {
    config: BridgeConfig,
    rows: VecDeque<Sample>,
    sum: i128,
    contiguous_since: i64,
    dwell_since: Option<i64>,
    active: bool,
}

impl Window {
    pub fn new(config: BridgeConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            rows: VecDeque::new(),
            sum: 0,
            contiguous_since: 0,
            dwell_since: None,
            active: false,
        })
    }

    pub fn last_seq(&self) -> Option<u64> {
        self.rows.back().map(|s| s.seq)
    }

    pub fn active(&self) -> bool {
        self.active
    }

    pub fn preview(&mut self, sample: Sample) -> Result<Pending<'_>> {
        let last = self.rows.back();
        let next = last.map_or(Some(0), |s| s.seq.checked_add(1));
        if next != Some(sample.seq) {
            return Err(invalid("unexpected source sequence"));
        }
        if let Some(last) = last {
            let dt = i128::from(sample.at.0) - i128::from(last.at.0);
            if dt <= 0 {
                return Err(invalid("event time must advance"));
            }
            if (dt > i128::from(self.config.max_sample_gap)) != sample.restart_window {
                return Err(invalid(
                    "event-time gap requires explicit restart at the first sample following the gap",
                ));
            }
        } else if sample.restart_window {
            return Err(invalid("cannot restart an empty partition"));
        }
        let fresh = last.is_none() || sample.restart_window;
        let start = if fresh {
            sample.at.0
        } else {
            self.contiguous_since
        };
        let cutoff = i128::from(sample.at.0) - i128::from(self.config.window_ns);
        let mut sum = self.sum;
        let mut discard = 0;
        if fresh {
            sum = 0;
            discard = self.rows.len();
        } else {
            for old in self
                .rows
                .iter()
                .take_while(|old| i128::from(old.at.0) <= cutoff)
            {
                sum -= i128::from(old.value);
                discard += 1;
            }
        }
        let count = self.rows.len() - discard + 1;
        if count > self.config.max_window_samples as usize {
            return Err(invalid("window sample budget exceeded"));
        }
        sum += i128::from(sample.value);
        let full = i128::from(sample.at.0) - i128::from(start)
            + i128::from(self.config.sample_period_ns)
            >= i128::from(self.config.window_ns);
        let threshold = if self.active {
            self.config.low
        } else {
            self.config.high
        };
        let threshold_sum = i128::from(threshold) * count as i128;
        let qualifying = full
            && if self.active {
                sum <= threshold_sum
            } else {
                sum >= threshold_sum
            };
        let mut dwell_since = qualifying.then(|| {
            if fresh {
                sample.at.0
            } else {
                self.dwell_since.unwrap_or(sample.at.0)
            }
        });
        let dwell = if self.active {
            self.config.recover_ns
        } else {
            self.config.enter_ns
        };
        let switch = dwell_since
            .is_some_and(|since| i128::from(sample.at.0) - i128::from(since) >= i128::from(dwell));
        let transition = switch.then_some(if self.active {
            Transition::Recover
        } else {
            Transition::Enter
        });
        if switch {
            dwell_since = None;
        }
        let first_seq = self.rows.get(discard).map_or(sample.seq, |s| s.seq);
        let active = self.active ^ switch;
        Ok(Pending {
            window: self,
            sample,
            discard,
            sum,
            contiguous_since: start,
            dwell_since,
            first_seq,
            active,
            transition,
        })
    }

    pub async fn restore(
        config: BridgeConfig,
        archive: &dyn RawArchive,
        partition: &[u8],
        revision: u64,
        bytes: &[u8],
        control: &ActionControl,
    ) -> Result<Self> {
        let mut state = Self::new(config)?;
        let bad = || invalid("invalid recovery checkpoint or raw evidence");
        if bytes.len() != 43 || bytes[0] != 1 || bytes[33] > 1 || bytes[34] > 1 {
            return Err(bad());
        }
        let word = |at| -> Result<[u8; 8]> {
            bytes
                .get(at..at + 8)
                .and_then(|v| v.try_into().ok())
                .ok_or_else(bad)
        };
        let first = u64::from_be_bytes(word(1)?);
        let last = u64::from_be_bytes(word(9)?);
        let at = i64::from_be_bytes(word(17)?);
        let start = i64::from_be_bytes(word(25)?);
        let dwell = i64::from_be_bytes(word(35)?);
        let count = last
            .checked_sub(first)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(bad)?;
        if revision != last
            || count > u64::from(config.max_window_samples)
            || start > at
            || (bytes[34] == 1 && !(start..=at).contains(&dwell))
        {
            return Err(bad());
        }
        while state.rows.len() < count as usize {
            control.check()?;
            let expected = first + state.rows.len() as u64;
            let limit = (count as usize - state.rows.len()).min(1024);
            let page = archive.read(partition, expected, limit, control).await?;
            if page.is_empty() || page.len() > limit {
                return Err(bad());
            }
            for s in page {
                if s.seq != first + state.rows.len() as u64
                    || s.at.0 < start
                    || s.at.0 > at
                    || i128::from(at) - i128::from(s.at.0) >= i128::from(config.window_ns)
                {
                    return Err(bad());
                }
                if let Some(prev) = state.rows.back() {
                    let gap = i128::from(s.at.0) - i128::from(prev.at.0);
                    if s.restart_window || gap <= 0 || gap > i128::from(config.max_sample_gap) {
                        return Err(bad());
                    }
                }
                state.sum += i128::from(s.value);
                state.rows.push_back(s);
            }
        }
        if state.rows.back().map(|s| s.at.0) != Some(at) {
            return Err(bad());
        }
        state.contiguous_since = start;
        state.active = bytes[33] != 0;
        state.dwell_since = (bytes[34] != 0).then_some(dwell);
        Ok(state)
    }
}
