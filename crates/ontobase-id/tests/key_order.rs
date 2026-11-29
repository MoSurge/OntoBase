use std::cmp::Ordering;

use ontobase_id::{
    Decimal128, DecimalScale, EncodedValue, EntityId, PredId, StringDictionary, TimestampNs, Value,
};
use proptest::prelude::*;

// NaNs are a single value after +infinity. IEEE partial_cmp already treats
// signed zeros as equal, independently of the codec's bit transformation.
fn float_order(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.partial_cmp(&b).unwrap(),
    }
}

fn float_bits() -> impl Strategy<Value = u64> {
    prop_oneof![
        8 => any::<u64>(),
        1 => prop::sample::select(vec![
            0, 1 << 63, 1, (1 << 63) | 1,
            f64::MIN_POSITIVE.to_bits() - 1, f64::MIN_POSITIVE.to_bits(),
            (-f64::MIN_POSITIVE).to_bits(), f64::MAX.to_bits(), f64::MIN.to_bits(),
            f64::INFINITY.to_bits(), f64::NEG_INFINITY.to_bits(),
        ]),
        1 => (any::<bool>(), 1..=(1u64 << 52) - 1)
            .prop_map(|(negative, payload)| (u64::from(negative) << 63) | f64::INFINITY.to_bits() | payload),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    #[test]
    fn signed_int_and_timestamp_order(a: i64, b: i64) {
        let key = EncodedValue::int64(a);
        prop_assert_eq!(key.as_bytes().cmp(EncodedValue::int64(b).as_bytes()), a.cmp(&b));
        prop_assert_eq!(key.decode(None).unwrap(), Value::Int64(a));
        let time = EncodedValue::timestamp_ns(TimestampNs(a));
        prop_assert_eq!(time.as_bytes().cmp(EncodedValue::timestamp_ns(TimestampNs(b)).as_bytes()), a.cmp(&b));
        prop_assert_eq!(time.decode(None).unwrap(), Value::TimestampNs(TimestampNs(a)));
    }

    #[test]
    fn floating_order_including_zeros_and_nan_payloads(a in float_bits(), b in float_bits()) {
        let (left, right) = (f64::from_bits(a), f64::from_bits(b));
        let key = EncodedValue::float64(left);
        prop_assert_eq!(key.as_bytes().cmp(EncodedValue::float64(right).as_bytes()), float_order(left, right));
        let Value::Float64(decoded) = key.decode(None).unwrap() else { unreachable!() };
        let expected_bits = if left.is_nan() { 0x7ff8_0000_0000_0000 } else if left == 0.0 { 0 } else { a };
        prop_assert_eq!(decoded.to_bits(), expected_bits);
    }

    #[test]
    fn decimal_order_and_roundtrip(a in -Decimal128::MAX_COEFFICIENT..=Decimal128::MAX_COEFFICIENT,
                                   b in -Decimal128::MAX_COEFFICIENT..=Decimal128::MAX_COEFFICIENT,
                                   scale in 0_u8..=38) {
        let scale = DecimalScale::new(scale).unwrap();
        let left = Decimal128::new(a, scale).unwrap();
        let key = EncodedValue::decimal128(left, Some(scale)).unwrap();
        let other = EncodedValue::decimal128(Decimal128::new(b, scale).unwrap(), Some(scale)).unwrap();
        prop_assert_eq!(key.as_bytes().cmp(other.as_bytes()), a.cmp(&b));
        prop_assert_eq!(key.decode(Some(scale)).unwrap(), Value::Decimal128(left));
    }

    #[test]
    fn short_string_order_and_roundtrip(a in "[a-zé币]{0,2}[a-z]?", b in "[a-zé币]{0,2}[a-z]?") {
        let mut dict = StringDictionary::default();
        let key = EncodedValue::text(&a, &mut dict).unwrap();
        let other = EncodedValue::text(&b, &mut dict).unwrap();
        prop_assert_eq!(key.as_bytes().cmp(other.as_bytes()), a.as_bytes().cmp(b.as_bytes()));
        prop_assert_eq!(key.resolve_text(&dict).unwrap(), a);
    }

    #[test]
    fn routed_id_parts_and_predicate_width(route: u16, sequence in 0..(1u64 << 40), pred: u32) {
        let id = EntityId::new(route, sequence).unwrap();
        prop_assert_eq!(id.route_prefix(), route);
        prop_assert_eq!(id.sequence(), sequence);
        prop_assert_eq!(EntityId::from_be_bytes(id.to_be_bytes()).unwrap(), id);
        prop_assert_eq!(PredId::new(pred).to_be_bytes(), pred.to_be_bytes());
    }
}

// SplitMix64 is fully specified in integer operations, so a failure can be
// replayed across machines, dependency updates and test runner processes.
fn next_word(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn random_decimal(high: u64, low: u64) -> i128 {
    let bits = (u128::from(high) << 64) | u128::from(low);
    (bits as i128) % (Decimal128::MAX_COEFFICIENT + 1)
}

fn ascii_bytes(word: u64) -> ([u8; 7], usize) {
    let bytes = word.to_be_bytes();
    let text = std::array::from_fn(|index| b'a' + bytes[index] % 26);
    (text, usize::from(bytes[7] % 8))
}

#[test]
fn one_million_seeded_physical_key_comparisons() {
    let mut state = 0x3798_3556_1f0d_6620;
    let scale = DecimalScale::default();
    let mut dict = StringDictionary::default();

    for i in 0..1_000_000 {
        let (a, b) = (next_word(&mut state), next_word(&mut state));
        let (left, right, expected) = match i % 5 {
            0 => (
                EncodedValue::int64(a as i64),
                EncodedValue::int64(b as i64),
                (a as i64).cmp(&(b as i64)),
            ),
            1 => {
                let (a, b) = (f64::from_bits(a), f64::from_bits(b));
                (
                    EncodedValue::float64(a),
                    EncodedValue::float64(b),
                    float_order(a, b),
                )
            }
            2 => {
                let (a, b) = (TimestampNs(a as i64), TimestampNs(b as i64));
                (
                    EncodedValue::timestamp_ns(a),
                    EncodedValue::timestamp_ns(b),
                    a.cmp(&b),
                )
            }
            3 => {
                let a = random_decimal(a, next_word(&mut state));
                let b = random_decimal(b, next_word(&mut state));
                let decimal_key = |n| {
                    EncodedValue::decimal128(Decimal128::new(n, scale).unwrap(), Some(scale))
                        .unwrap()
                };
                (decimal_key(a), decimal_key(b), a.cmp(&b))
            }
            _ => {
                let (left, n) = ascii_bytes(a);
                let (right, m) = ascii_bytes(b);
                let a = std::str::from_utf8(&left[..n]).unwrap();
                let b = std::str::from_utf8(&right[..m]).unwrap();
                (
                    EncodedValue::text(a, &mut dict).unwrap(),
                    EncodedValue::text(b, &mut dict).unwrap(),
                    a.cmp(b),
                )
            }
        };
        assert_eq!(
            left.as_bytes().cmp(right.as_bytes()),
            expected,
            "comparison {i}"
        );
    }
}
