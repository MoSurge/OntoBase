use std::cmp::Ordering;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DecimalError {
    #[error("decimal scale {0} is outside 0..=38")]
    InvalidScale(u8),
    #[error("coefficient exceeds 38 decimal digits")]
    CoefficientOverflow,
    #[error("rescaling from {from} to {to} would discard fractional digits")]
    PrecisionLoss { from: u8, to: u8 },
}

/// The predicate's scale is shared by every value in its decimal range scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DecimalScale(u8);

impl DecimalScale {
    pub fn new(scale: u8) -> Result<Self, DecimalError> {
        if scale > 38 {
            return Err(DecimalError::InvalidScale(scale));
        }
        Ok(Self(scale))
    }

    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for DecimalScale {
    fn default() -> Self {
        Self(18)
    }
}

/// An exact Arrow-compatible Decimal(38, S), representing coefficient × 10⁻ˢ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decimal128 {
    coefficient: i128,
    scale: DecimalScale,
}

impl Decimal128 {
    pub const MAX_COEFFICIENT: i128 = 10_i128.pow(38) - 1;

    pub fn new(coefficient: i128, scale: DecimalScale) -> Result<Self, DecimalError> {
        if !(-Self::MAX_COEFFICIENT..=Self::MAX_COEFFICIENT).contains(&coefficient) {
            return Err(DecimalError::CoefficientOverflow);
        }
        Ok(Self { coefficient, scale })
    }

    pub const fn coefficient(self) -> i128 {
        self.coefficient
    }

    pub const fn scale(self) -> DecimalScale {
        self.scale
    }

    /// Convert to a predicate's scale, rejecting overflow and rounding.
    pub fn rescale(self, target: DecimalScale) -> Result<Self, DecimalError> {
        let from = self.scale.get();
        let to = target.get();
        let coefficient = match to.cmp(&from) {
            Ordering::Equal => return Ok(self),
            Ordering::Greater => self
                .coefficient
                .checked_mul(10_i128.pow(u32::from(to - from)))
                .ok_or(DecimalError::CoefficientOverflow)?,
            Ordering::Less => {
                let divisor = 10_i128.pow(u32::from(from - to));
                if self.coefficient % divisor != 0 {
                    return Err(DecimalError::PrecisionLoss { from, to });
                }
                self.coefficient / divisor
            }
        };
        Self::new(coefficient, target)
    }
}
