use crate::*;

#[test]
fn routed_ids_and_predicates_have_fixed_bytes() {
    let sequence = 0x0003_0405_0607;
    let entity = EntityId::new(0x1234, sequence).unwrap();
    let concept = ConceptId::new(0x1234, sequence).unwrap();
    let fact = FactId::new(0x1234, sequence).unwrap();
    for (node, tag) in [
        (NodeId::Concept(concept), 1),
        (NodeId::Entity(entity), 2),
        (NodeId::Fact(fact), 3),
    ] {
        let bytes = [tag, 0x12, 0x34, 3, 4, 5, 6, 7];
        assert_eq!(node.to_be_bytes(), bytes);
        assert_eq!(NodeId::from_be_bytes(bytes), Ok(node));
        assert_eq!(EncodedValue::node(node).as_bytes(), bytes);
        assert_eq!(Value::decode(&bytes, None).unwrap(), Value::Node(node));
    }
    assert_eq!(
        (entity.route_prefix(), entity.sequence()),
        (0x1234, sequence)
    );
    assert_eq!(size_of::<ConceptId>(), 8);
    assert_eq!(size_of::<EntityId>(), 8);
    assert_eq!(size_of::<FactId>(), 8);
    assert_eq!(size_of::<PredId>(), 4);
    assert_eq!(PredId::new(0xff00_0102).to_be_bytes(), [0xff, 0, 1, 2]);
    assert_eq!(PredId::from_be_bytes([255; 4]).get(), u32::MAX);
    assert_eq!(
        FactId::new(u16::MAX, (1 << 40) - 1).unwrap().to_be_bytes(),
        [3, 255, 255, 255, 255, 255, 255, 255]
    );
    assert!(matches!(
        EntityId::new(0, 1 << 40),
        Err(IdError::SequenceOverflow(_))
    ));
    assert!(matches!(
        EntityId::from_be_bytes(fact.to_be_bytes()),
        Err(IdError::WrongTag { .. })
    ));
}

#[test]
fn scalar_bytes_at_signed_boundaries() {
    assert_eq!(
        EncodedValue::int64(i64::MIN).as_bytes(),
        [0x10, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        EncodedValue::int64(-1).as_bytes(),
        [0x10, 0x7f, 255, 255, 255, 255, 255, 255, 255]
    );
    assert_eq!(
        EncodedValue::int64(i64::MAX).as_bytes(),
        [0x10, 255, 255, 255, 255, 255, 255, 255, 255]
    );
    assert_eq!(
        EncodedValue::timestamp_ns(TimestampNs(0)).as_bytes(),
        [0x12, 0x80, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(EncodedValue::boolean(false).as_bytes(), [0x14, 0]);
    assert_eq!(EncodedValue::boolean(true).as_bytes(), [0x14, 1]);
}

#[test]
fn float_bytes_and_canonical_nan_order() {
    let fixtures = [
        (
            f64::NEG_INFINITY,
            [0x11, 0x00, 0x0f, 255, 255, 255, 255, 255, 255],
        ),
        (-1.0, [0x11, 0x40, 0x0f, 255, 255, 255, 255, 255, 255]),
        (0.0, [0x11, 0x80, 0, 0, 0, 0, 0, 0, 0]),
        (1.0, [0x11, 0xbf, 0xf0, 0, 0, 0, 0, 0, 0]),
        (f64::INFINITY, [0x11, 255, 0xf0, 0, 0, 0, 0, 0, 0]),
        (
            f64::from_bits(0x7ff8_0000_0000_0000),
            [0x11, 255, 0xf8, 0, 0, 0, 0, 0, 0],
        ),
    ];
    let mut previous = None;
    for (value, bytes) in fixtures {
        let key = EncodedValue::float64(value);
        assert_eq!(key.as_bytes(), bytes);
        if let Some(previous) = previous {
            assert!(previous < key);
        }
        previous = Some(key);
        let Value::Float64(decoded) = key.decode(None).unwrap() else {
            panic!("float tag");
        };
        assert_eq!(decoded.to_bits(), value.to_bits());
    }
    assert_eq!(EncodedValue::float64(-0.0), EncodedValue::float64(0.0));
    for bits in [
        0x7ff0_0000_0000_0001,
        0x7fff_ffff_ffff_ffff,
        0xfff0_0000_0000_0001,
        0xfff8_0000_0000_0000,
        u64::MAX,
    ] {
        assert_eq!(
            EncodedValue::float64(f64::from_bits(bits)).as_bytes(),
            [0x11, 255, 0xf8, 0, 0, 0, 0, 0, 0]
        );
    }
}

#[test]
fn decimal_bytes_are_exact_scaled_coefficients() {
    let scale_two = DecimalScale::new(2).unwrap();
    let scale_three = DecimalScale::new(3).unwrap();
    let one_cent = Decimal128::new(10, scale_three).unwrap();
    let bytes = [0x13, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    assert_eq!(
        EncodedValue::decimal128(one_cent, Some(scale_two))
            .unwrap()
            .as_bytes(),
        bytes
    );
    assert_eq!(
        Value::decode(&bytes, Some(scale_two)).unwrap(),
        Value::Decimal128(Decimal128::new(1, scale_two).unwrap())
    );
    assert_eq!(
        Value::decode(&bytes, None).unwrap(),
        Value::Decimal128(Decimal128::new(1, DecimalScale::new(18).unwrap()).unwrap())
    );
    let negative = Decimal128::new(-1, scale_two).unwrap();
    assert_eq!(
        EncodedValue::decimal128(negative, Some(scale_two))
            .unwrap()
            .as_bytes(),
        [
            0x13, 0x7f, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255
        ]
    );
    let unit = Decimal128::new(1, DecimalScale::new(0).unwrap()).unwrap();
    // 10^18 is 0x0de0b6b3a7640000.
    assert_eq!(
        EncodedValue::decimal128(unit, None).unwrap().as_bytes(),
        [
            0x13, 0x80, 0, 0, 0, 0, 0, 0, 0, 0x0d, 0xe0, 0xb6, 0xb3, 0xa7, 0x64, 0, 0
        ]
    );
    let thousandth = Decimal128::new(-1, scale_three).unwrap();
    assert_eq!(
        EncodedValue::decimal128(thousandth, Some(scale_two)),
        Err(DecimalError::PrecisionLoss { from: 3, to: 2 })
    );
    for invalid in [i128::MIN, i128::MAX, 10_i128.pow(38), -10_i128.pow(38)] {
        assert_eq!(
            Decimal128::new(invalid, scale_two),
            Err(DecimalError::CoefficientOverflow)
        );
    }
    for coefficient in [-Decimal128::MAX_COEFFICIENT, Decimal128::MAX_COEFFICIENT] {
        let input = Decimal128::new(coefficient, scale_two).unwrap();
        let key = EncodedValue::decimal128(input, Some(scale_two)).unwrap();
        assert_eq!(
            key.decode(Some(scale_two)).unwrap(),
            Value::Decimal128(input)
        );
        assert_eq!(
            input.rescale(scale_three),
            Err(DecimalError::CoefficientOverflow)
        );
    }
    assert!(DecimalScale::new(38).is_ok());
    let zero_scale = DecimalScale::new(0).unwrap();
    let max_scale = DecimalScale::new(38).unwrap();
    let zero = Decimal128::new(0, max_scale).unwrap();
    assert_eq!(
        zero.rescale(zero_scale)
            .unwrap()
            .rescale(max_scale)
            .unwrap(),
        zero
    );
    assert_eq!(
        unit.rescale(max_scale),
        Err(DecimalError::CoefficientOverflow)
    );
    assert_eq!(
        Decimal128::new(1, max_scale).unwrap().rescale(zero_scale),
        Err(DecimalError::PrecisionLoss { from: 38, to: 0 })
    );
    assert_eq!(DecimalScale::new(39), Err(DecimalError::InvalidScale(39)));
}

#[test]
fn text_chooses_fixed_inline_slot_or_dictionary() {
    let mut dict = StringDictionary::default();
    for (value, bytes) in [
        ("", [0x20, 0, 0, 0, 0, 0, 0, 0]),
        ("aa", [0x20, b'a', b'a', 0, 0, 0, 0, 0]),
        ("币币a", [0x20, 0xe5, 0xb8, 0x81, 0xe5, 0xb8, 0x81, b'a']),
    ] {
        let key = EncodedValue::text(value, &mut dict).unwrap();
        assert_eq!(key.as_bytes(), bytes);
        assert_eq!(key.resolve_text(&dict).unwrap(), value);
    }
    for value in ["\0", "a\0", "ab\0cd", "12345678", "币币币"] {
        let key = EncodedValue::text(value, &mut dict).unwrap();
        assert_eq!((key.as_bytes()[0], key.as_bytes().len()), (0x30, 9));
        assert_eq!(key.resolve_text(&dict).unwrap(), value);
    }
    for (a, b) in [("a", "aa"), ("aa", "z"), ("z", "币")] {
        assert!(
            EncodedValue::text(a, &mut dict).unwrap() < EncodedValue::text(b, &mut dict).unwrap()
        );
    }
}

#[test]
fn empty_training_samples_accept_empty_and_nul_values() {
    for samples in [&[][..], &[""][..], &["", ""][..], &["\0"][..]] {
        let mut dictionary = StringDictionary::with_samples(samples);
        let nul = EncodedValue::text("\0", &mut dictionary).unwrap();
        assert_eq!(nul.resolve_text(&dictionary).unwrap(), "\0");
        let empty = dictionary.intern("").unwrap();
        assert_eq!(dictionary.resolve(empty).unwrap(), "");
    }
}

#[test]
fn malformed_or_noncanonical_slots_are_rejected() {
    for bytes in [
        &[][..],
        &[0xff],
        &[0x10],
        &[0x12; 10],
        &[0x13; 16],
        &[0x14, 2],
        &[0x20, 0, 1, 0, 0, 0, 0, 0],
        &[0x20, 0xff, 0, 0, 0, 0, 0, 0],
        &[0x30; 8],
        &[0x01; 9],
        &[0x11, 0x7f, 255, 255, 255, 255, 255, 255, 255], // unnormalized negative zero
        &[0x11, 255, 0xf0, 0, 0, 0, 0, 0, 1],             // noncanonical signaling NaN
        &[0x13, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // decoded i128::MIN
    ] {
        assert!(EncodedValue::from_bytes(bytes).is_err(), "{bytes:x?}");
    }
}
