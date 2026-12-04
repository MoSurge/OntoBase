//! Scores are a read-side projection of already authorized evidence.
use ontobase_id::TimestampNs;
use ontobase_traits::{Error, Result};

#[derive(Clone, Copy, Debug)]
pub struct DecayPolicy {
    base: f64,
    boost: f64,
    cap: u32,
    half_life_seconds: f64,
}

impl DecayPolicy {
    pub fn new(base: f64, boost: f64, cap: u32, half_life_seconds: f64) -> Result<Self> {
        if !(0.0..=1.0).contains(&base)
            || !boost.is_finite()
            || boost < 0.0
            || !half_life_seconds.is_finite()
            || half_life_seconds <= 0.0
        {
            return Err(Error::InvalidInput {
                field: "memory decay",
                reason: "expected a unit base, nonnegative boost and positive finite half-life"
                    .into(),
            });
        }
        Ok(Self {
            base,
            boost,
            cap,
            half_life_seconds,
        })
    }

    pub fn weight(
        self,
        at: TimestampNs,
        last_access: TimestampNs,
        sources: usize,
        immortal: bool,
    ) -> f64 {
        let count = sources.min(self.cap as usize);
        let initial = (self.base + self.boost * count as f64).min(1.0);
        if immortal || last_access >= at {
            return initial;
        }
        let ns = i128::from(at.0) - i128::from(last_access.0);
        initial * (-(ns as f64 * 1e-9) / self.half_life_seconds).exp2()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn half_life_extremes_and_bounded_boost() {
        let p = DecayPolicy::new(0.5, 0.05, 4, 1.0).unwrap();
        for (n, expected) in [0.55, 0.275, 0.1375].into_iter().enumerate() {
            let t = TimestampNs(n as i64 * 1_000_000_000);
            assert!((p.weight(t, TimestampNs(0), 1, false) - expected).abs() < 1e-12);
            assert_eq!(p.weight(t, TimestampNs(0), 1, true), 0.55);
        }
        assert_eq!(
            p.weight(TimestampNs(0), TimestampNs(0), usize::MAX, false),
            0.7
        );
        assert_eq!(
            p.weight(TimestampNs(i64::MAX), TimestampNs(i64::MIN), 1, false),
            0.
        );
    }
}
