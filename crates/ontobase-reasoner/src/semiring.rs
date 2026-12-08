//! Exact arithmetic for finite, non-negative evidence weights. A fixed-size
//! exponent alone is insufficient: multiplying 128 full binary16 significands
//! can require 1,408 numerator bits even if the result stays in [0,1].
use crate::engine::EngineError;
use ontobase_traits::Confidence;
use std::{cmp::Ordering, fmt, sync::Arc};

/// Maximum numerator bits and maximum denominator exponent of an exact value.
pub const MAX_DYADIC_BITS: usize = 16_384;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Numerator {
    Small(u64),
    Wide(Arc<[u32]>),
}

impl Numerator {
    fn len(&self) -> usize {
        match self {
            Self::Small(0) => 0,
            Self::Small(n) if *n <= u64::from(u32::MAX) => 1,
            Self::Small(_) => 2,
            Self::Wide(words) => words.len(),
        }
    }

    fn word(&self, i: usize) -> u32 {
        match self {
            Self::Small(n) if i < 2 => (n >> (i * 32)) as u32,
            Self::Small(_) => 0,
            Self::Wide(words) => words.get(i).copied().unwrap_or(0),
        }
    }

    fn bit_len(&self) -> usize {
        let words = self.len();
        if words == 0 {
            return 0;
        }
        words * 32 - self.word(words - 1).leading_zeros() as usize
    }

    // Callers exclude zero first. Used to bound a wide product before
    // allocating it, including cancellations with powers of two.
    fn trailing_zeros(&self) -> usize {
        match self {
            Self::Small(n) => n.trailing_zeros() as usize,
            Self::Wide(words) => {
                let low = words.iter().take_while(|&&w| w == 0).count();
                low * 32 + words[low].trailing_zeros() as usize
            }
        }
    }

    // Read a word of (self << shift) without constructing the aligned integer.
    fn shifted(&self, i: usize, shift: usize) -> u32 {
        let Some(i) = i.checked_sub(shift / 32) else {
            return 0;
        };
        let r = shift % 32;
        let main = self.word(i) << r;
        if r == 0 || i == 0 {
            main
        } else {
            main | (self.word(i - 1) >> (32 - r))
        }
    }
}

fn precision(used: usize) -> Result<(), EngineError> {
    if used > MAX_DYADIC_BITS {
        return Err(EngineError::Budget {
            resource: "exact arithmetic bits",
            used,
            limit: MAX_DYADIC_BITS,
            rule: None,
            stratum: None,
        });
    }
    Ok(())
}

/// A canonical non-negative number `numerator / 2^fractional_bits`. Its
/// numerator is odd when the denominator is nontrivial. Zero has exponent 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dyadic {
    numerator: Numerator,
    fractional: usize,
}

impl Dyadic {
    pub const fn zero() -> Self {
        Self::from_u64(0)
    }
    pub const fn one() -> Self {
        Self::from_u64(1)
    }
    pub const fn from_u64(n: u64) -> Self {
        Self {
            numerator: Numerator::Small(n),
            fractional: 0,
        }
    }

    pub fn from_parts(numerator: u64, fractional_bits: usize) -> Result<Self, EngineError> {
        let value = Self::small(numerator, fractional_bits);
        precision(value.fractional)?;
        Ok(value)
    }

    fn small(n: u64, fractional: usize) -> Self {
        if n == 0 {
            return Self::zero();
        }
        let shift = (n.trailing_zeros() as usize).min(fractional);
        Self {
            numerator: Numerator::Small(n >> shift),
            fractional: fractional - shift,
        }
    }

    fn binary16_parts(confidence: Confidence) -> (u64, usize) {
        let bits = confidence.to_bits();
        let mantissa = u64::from(bits & 0x03ff);
        let exponent = usize::from(bits >> 10);
        match exponent {
            0 => (mantissa, 24),
            _ => (mantissa + 1024, 25 - exponent),
        }
    }

    pub fn from_confidence(confidence: Confidence) -> Self {
        let (n, fractional) = Self::binary16_parts(confidence);
        Self::small(n, fractional)
    }

    /// The RDF annotation is binary16. Compare the exact Viterbi value to
    /// adjacent half floats and their exact midpoint, including subnormals.
    pub(crate) fn rounded_confidence(&self) -> Result<Confidence, EngineError> {
        let half = |bits| {
            Confidence::from_bits(bits).map_err(|_| EngineError::Invalid("binary16 confidence"))
        };
        let mut lo = 0u16;
        let mut hi = 0x3c00u16;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if Self::from_confidence(half(mid)?) <= *self {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo == 0x3c00 {
            return half(lo);
        }
        let lower = Self::from_confidence(half(lo)?);
        let upper = Self::from_confidence(half(lo + 1)?);
        let midpoint = lower.checked_add(&upper)?.checked_mul(&Self::small(1, 1))?;
        half(lo + u16::from(self > &midpoint || (self == &midpoint && lo % 2 == 1)))
    }

    pub fn fractional_bits(&self) -> usize {
        self.fractional
    }

    /// Convert to the backend-neutral proof representation without rounding.
    pub fn to_exact(&self) -> ontobase_traits::ExactDyadic {
        let mut numerator_le = Vec::with_capacity(self.numerator.len().div_ceil(2).max(1));
        for i in (0..self.numerator.len()).step_by(2) {
            numerator_le.push(
                u64::from(self.numerator.word(i)) | (u64::from(self.numerator.word(i + 1)) << 32),
            );
        }
        if numerator_le.is_empty() {
            numerator_le.push(0);
        }
        ontobase_traits::ExactDyadic {
            numerator_le,
            fractional_bits: self.fractional,
        }
    }

    /// Exact numerator, base 2^32, least significant word first.
    pub fn numerator_words(&self) -> impl DoubleEndedIterator<Item = u32> + ExactSizeIterator + '_ {
        (0..self.numerator.len()).map(|i| self.numerator.word(i))
    }

    fn normalize(mut words: Vec<u32>, fractional: usize) -> Result<Self, EngineError> {
        let Some(last) = words.iter().rposition(|&w| w != 0) else {
            return Ok(Self::zero());
        };
        words.truncate(last + 1);
        let zeros = words.iter().take_while(|&&w| w == 0).count();
        let shift = fractional.min(zeros * 32 + words[zeros].trailing_zeros() as usize);
        let offset = shift / 32;
        let r = shift % 32;
        let len = words.len() - offset;
        for i in 0..len {
            let lower = words[i + offset] >> r;
            words[i] = if r == 0 {
                lower
            } else {
                lower | (words.get(i + offset + 1).copied().unwrap_or(0) << (32 - r))
            };
        }
        words.truncate(len);
        if words.last() == Some(&0) {
            words.pop();
        }
        let numerator = match words.as_slice() {
            [] => Numerator::Small(0),
            [a] => Numerator::Small(u64::from(*a)),
            [a, b] => Numerator::Small(u64::from(*a) | (u64::from(*b) << 32)),
            _ => Numerator::Wide(words.into()),
        };
        let fractional = fractional - shift;
        precision(fractional.max(numerator.bit_len()))?;
        Ok(Self {
            numerator,
            fractional,
        })
    }

    pub fn checked_mul(&self, rhs: &Self) -> Result<Self, EngineError> {
        if self == &Self::zero() || rhs == &Self::zero() {
            return Ok(Self::zero());
        }
        if self == &Self::one() {
            return Ok(rhs.clone());
        }
        if rhs == &Self::one() {
            return Ok(self.clone());
        }
        let fractional = self.fractional + rhs.fractional;
        if let (Numerator::Small(a), Numerator::Small(b)) = (&self.numerator, &rhs.numerator)
            && let Some(n) = a.checked_mul(*b)
        {
            return Self::from_parts(n, fractional);
        }
        let cancelled =
            fractional.min(self.numerator.trailing_zeros() + rhs.numerator.trailing_zeros());
        let min_width = self.numerator.bit_len() + rhs.numerator.bit_len() - 1 - cancelled;
        precision((fractional - cancelled).max(min_width))?;
        let mut out = vec![0u32; self.numerator.len() + rhs.numerator.len()];
        for i in 0..self.numerator.len() {
            let a = u64::from(self.numerator.word(i));
            let mut carry = 0;
            for j in 0..rhs.numerator.len() {
                let index = i + j;
                let total = a * u64::from(rhs.numerator.word(j)) + u64::from(out[index]) + carry;
                out[index] = total as u32;
                carry = total >> 32;
            }
            out[i + rhs.numerator.len()] = carry as u32;
        }
        Self::normalize(out, fractional)
    }

    pub fn checked_add(&self, rhs: &Self) -> Result<Self, EngineError> {
        if self == &Self::zero() {
            return Ok(rhs.clone());
        }
        if rhs == &Self::zero() {
            return Ok(self.clone());
        }
        let fractional = self.fractional.max(rhs.fractional);
        let left = fractional - self.fractional;
        let right = fractional - rhs.fractional;
        let width = (self.numerator.bit_len() + left).max(rhs.numerator.bit_len() + right);
        if width < 64
            && let (Numerator::Small(a), Numerator::Small(b)) = (&self.numerator, &rhs.numerator)
        {
            return Self::from_parts((a << left) + (b << right), fractional);
        }
        let len = width.div_ceil(32);
        let mut words = Vec::with_capacity(len + 1);
        let mut carry = 0;
        for i in 0..len {
            let sum = u64::from(self.numerator.shifted(i, left))
                + u64::from(rhs.numerator.shifted(i, right))
                + carry;
            words.push(sum as u32);
            carry = sum >> 32;
        }
        words.push(carry as u32);
        Self::normalize(words, fractional)
    }

    /// Exact 1 - p for probabilities p in [0,1].
    pub fn complement(&self) -> Result<Self, EngineError> {
        match self.cmp(&Self::one()) {
            Ordering::Greater => return Err(EngineError::Invalid("event probability exceeds one")),
            Ordering::Equal => return Ok(Self::zero()),
            Ordering::Less => {}
        }
        if self.fractional < 64
            && let Numerator::Small(n) = self.numerator
        {
            return Ok(Self::small((1u64 << self.fractional) - n, self.fractional));
        }
        let mut words = Vec::with_capacity(self.fractional / 32 + 1);
        let mut borrow = 0;
        for i in 0..=self.fractional / 32 {
            let a = u64::from(i == self.fractional / 32) << (self.fractional % 32);
            let b = u64::from(self.numerator.word(i)) + borrow;
            words.push(a.wrapping_sub(b) as u32);
            borrow = u64::from(a < b);
        }
        Self::normalize(words, self.fractional)
    }
}

impl Ord for Dyadic {
    fn cmp(&self, other: &Self) -> Ordering {
        let a = self.numerator.bit_len();
        let b = other.numerator.bit_len();
        if a == 0 || b == 0 {
            return a.cmp(&b);
        }
        let magnitude =
            (a as isize - self.fractional as isize).cmp(&(b as isize - other.fractional as isize));
        if magnitude != Ordering::Equal {
            return magnitude;
        }
        let common = self.fractional.max(other.fractional);
        let left = common - self.fractional;
        let right = common - other.fractional;
        for i in (0..(a + left).div_ceil(32)).rev() {
            let next = self
                .numerator
                .shifted(i, left)
                .cmp(&other.numerator.shifted(i, right));
            if next != Ordering::Equal {
                return next;
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for Dyadic {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Dyadic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.numerator {
            Numerator::Small(n) => write!(f, "{n}")?,
            Numerator::Wide(words) => {
                write!(f, "0x")?;
                let mut sequence = words.iter().rev();
                if let Some(high) = sequence.next() {
                    write!(f, "{high:x}")?;
                }
                for rest in sequence {
                    write!(f, "{rest:08x}")?;
                }
            }
        }
        if self.fractional > 0 {
            write!(f, "/2^{}", self.fractional)?;
        }
        Ok(())
    }
}

/// One inhabited evidence score in three independent semirings. An absent
/// proof is represented by `None` (0, 0, +infinity); zero-weight proofs live.
/// Ord is a deterministic index order, not a ranking across semirings.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Scores {
    pub viterbi: Dyadic,
    pub godel: Dyadic,
    pub tropical: Dyadic,
}

impl Scores {
    /// Rules have an explicit nonnegative cost independent of their confidence.
    pub fn from_rule(weight: ontobase_traits::RuleWeight) -> Self {
        let p = Dyadic::from_confidence(weight.confidence);
        Self {
            viterbi: p.clone(),
            godel: p,
            tropical: Dyadic::from_u64(weight.cost),
        }
    }
    /// Multiplicative identity for an unweighted rule.
    pub fn one() -> Self {
        Self {
            viterbi: Dyadic::one(),
            godel: Dyadic::one(),
            tropical: Dyadic::zero(),
        }
    }
    /// Stated probabilities use the stored binary16 confidence. The declared
    /// Sprint 6 cost policy maps p to the exact nonnegative cost 1 - p.
    pub fn from_confidence(c: Confidence) -> Self {
        let (n, fractional) = Dyadic::binary16_parts(c);
        let p = Dyadic::small(n, fractional);
        Self {
            viterbi: p.clone(),
            godel: p,
            tropical: Dyadic::small((1u64 << fractional) - n, fractional),
        }
    }
    pub fn product(&self, other: &Self) -> Result<Self, EngineError> {
        Ok(Self {
            viterbi: self.viterbi.checked_mul(&other.viterbi)?,
            godel: (&self.godel).min(&other.godel).clone(),
            tropical: self.tropical.checked_add(&other.tropical)?,
        })
    }
    pub fn choice(&self, other: &Self) -> Self {
        Self {
            viterbi: (&self.viterbi).max(&other.viterbi).clone(),
            godel: (&self.godel).max(&other.godel).clone(),
            tropical: (&self.tropical).min(&other.tropical).clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn p(bits: u16) -> Dyadic {
        Dyadic::from_confidence(Confidence::from_bits(bits).unwrap())
    }

    #[test]
    fn binary16_chains_are_exact_at_depth_128() {
        let tiny = p(1);
        let full = p(0x3bff); // (2^11 - 1) / 2^11
        let mut tiny_power = Dyadic::one();
        let mut full_power = Dyadic::one();
        for _ in 0..128 {
            tiny_power = tiny_power.checked_mul(&tiny).unwrap();
            full_power = full_power.checked_mul(&full).unwrap();
        }
        assert_eq!(tiny_power, Dyadic::from_parts(1, 3072).unwrap());
        assert_eq!(full_power.fractional_bits(), 1408);
        assert_eq!(full_power.numerator.bit_len(), 1408);
        assert_eq!(full_power.numerator.word(0), (2047u32).wrapping_pow(128));
        let mut squares = full;
        for _ in 0..7 {
            squares = squares.checked_mul(&squares).unwrap();
        }
        assert_eq!(squares, full_power);
        assert_eq!(
            full_power
                .complement()
                .unwrap()
                .checked_add(&full_power)
                .unwrap(),
            Dyadic::one()
        );
        let maximum_scale = Dyadic::from_parts(1, MAX_DYADIC_BITS).unwrap();
        let near_one = maximum_scale.complement().unwrap();
        assert!(near_one < Dyadic::one());
        assert_eq!(near_one.checked_add(&maximum_scale).unwrap(), Dyadic::one());
        assert!(matches!(
            maximum_scale.checked_mul(&p(0x3800)),
            Err(EngineError::Budget {
                resource: "exact arithmetic bits",
                ..
            })
        ));
    }

    #[test]
    fn rdf_binary16_exchange_rounds_midpoints_to_even_including_subnormals() {
        for bits in [0, 1, 2, 0x3ff, 0x400, 0x3800, 0x3801, 0x3bfe, 0x3bff] {
            let lower = p(bits);
            let upper = p(bits + 1);
            let midpoint = lower
                .checked_add(&upper)
                .unwrap()
                .checked_mul(&p(0x3800))
                .unwrap();
            assert_eq!(lower.rounded_confidence().unwrap().to_bits(), bits);
            assert_eq!(upper.rounded_confidence().unwrap().to_bits(), bits + 1);
            assert_eq!(
                midpoint.rounded_confidence().unwrap().to_bits(),
                bits + (bits % 2)
            );
        }
    }

    #[test]
    fn wire_words_and_order_cover_wide_integers() {
        let max = Dyadic::from_u64(u64::MAX);
        let wide = max.checked_mul(&max).unwrap();
        assert_eq!(wide.to_exact().numerator_le, [1, u64::MAX - 1]);
        assert!(wide > max);
        let boundary = max.checked_add(&Dyadic::one()).unwrap();
        assert_eq!(boundary.to_exact().numerator_le, [0, 1]);
        assert_eq!(
            boundary
                .checked_mul(&Dyadic::from_parts(1, 64).unwrap())
                .unwrap(),
            Dyadic::one()
        );
        assert_eq!(Dyadic::zero().to_exact().numerator_le, [0]);
        assert_eq!(p(0x0001).checked_add(&p(0x03ff)).unwrap(), p(0x0400));
        assert_eq!(p(0x3800).complement().unwrap(), p(0x3800));
        assert!(p(0x3801) > p(0x3800));
        assert!(max.complement().is_err());
    }

    proptest! {
        #[test]
        fn all_three_semirings_distribute_and_reassociate(
            a in 0u16..=0x3c00,b in 0u16..=0x3c00,c in 0u16..=0x3c00
        ) {
            let [a,b,c]=[a,b,c].map(|bits|Scores::from_confidence(Confidence::from_bits(bits).unwrap()));
            prop_assert_eq!(a.product(&Scores::one()).unwrap(),a.clone());
            prop_assert_eq!(a.product(&b).unwrap(),b.product(&a).unwrap());
            prop_assert_eq!(a.product(&b.choice(&c)).unwrap(),a.product(&b).unwrap().choice(&a.product(&c).unwrap()));
            prop_assert_eq!(a.product(&b.product(&c).unwrap()).unwrap(),a.product(&b).unwrap().product(&c).unwrap());
        }
        #[test]
        fn compare_and_add_match_independent_u128_alignment(a in any::<u32>(),b in any::<u32>(),i in 0usize..64,j in 0usize..64){
            let x=Dyadic::from_parts(u64::from(a),i).unwrap();
            let y=Dyadic::from_parts(u64::from(b),j).unwrap();
            let s=i.max(j);
            let a128=u128::from(a)<<(s-i);
            let b128=u128::from(b)<<(s-j);
            prop_assert_eq!(x.cmp(&y),a128.cmp(&b128));
            let z=x.checked_add(&y).unwrap();
            let numer=z.numerator_words().rev().fold(0u128,|n,word|(n<<32)|u128::from(word));
            prop_assert_eq!(numer<<(s-z.fractional_bits()),a128+b128);
        }
    }
}
