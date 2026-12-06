use super::*;

fn rows() -> (FactRecord, RdfMemberChange, RdfMemberChange) {
    let mut source = record(10, 1, 1, 2, 0, Some(12));
    source.object = EncodedValue::int64(1);
    source.confidence = Confidence::from_bits(0x3800).unwrap();
    let member = |id, ns, score, terms: &'static [u8]| {
        let mut r = source.clone();
        r.handle.id = FactId::new(1, id).unwrap();
        r.handle.namespace = ns;
        r.handle.trust = TrustTier::ExternalUntrusted;
        r.confidence = Confidence::from_bits(score).unwrap();
        RdfMemberChange {
            change: plus(r),
            terms: Bytes::from_static(terms),
        }
    };
    let public = member(
        11,
        "N".into(),
        0x3900,
        b"\"01\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    );
    let secret = member(
        12,
        "private".into(),
        0x3c00,
        b"\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>",
    );
    (source, public, secret)
}

#[test]
fn native_replacement_and_private_member_retraction_preserve_the_public_proof() {
    let program = compile(vec![
        rule("copy", atom(6, 0, 1), vec![atom(1, 0, 1)]),
        rule("to_seven", atom(7, 0, 1), vec![atom(6, 0, 1)]),
        rule("back", atom(6, 0, 1), vec![atom(7, 0, 1)]),
    ]);
    let (native, public, mut secret) = rows();
    let key = Triple {
        predicate: PredId::new(7),
        ..Source::from(&native).triple
    };
    let at = TimestampNs(7);
    let b = Budget::default();
    let mut engine = Engine::default();
    engine
        .apply_members(
            &program,
            &[plus(native.clone())],
            std::slice::from_ref(&public),
            &b,
        )
        .unwrap();
    let visible = |e: &Engine| {
        let result = e
            .explain_with_work(
                key,
                at,
                |_, h| h.namespace.as_ref() == "N",
                &Default::default(),
                None,
                &mut Work::new(&b),
            )
            .unwrap()
            .unwrap();
        (
            result.scores,
            result
                .proofs
                .into_iter()
                .map(|p| (p.leaves, p.scores, p.trust))
                .collect::<Vec<_>>(),
        )
    };
    let baseline = visible(&engine);
    assert_eq!(baseline.1.len(), 2);
    engine
        .apply_members(&program, &[], std::slice::from_ref(&secret), &b)
        .unwrap();
    assert_eq!(visible(&engine), baseline);
    assert_eq!(
        engine.materialized_scores(key, at),
        Some(Scores::from_confidence(secret.change.fact.confidence))
    );
    let mut replaced = native.clone();
    replaced.handle.id = FactId::new(1, 13).unwrap();
    engine
        .apply(&program, &[plus(replaced.clone())], &b)
        .unwrap();
    let ids: BTreeSet<_> = engine
        .leaf_handles(key, at, &b)
        .unwrap()
        .into_iter()
        .map(|h| h.id)
        .collect();
    assert_eq!(
        ids,
        BTreeSet::from([
            replaced.handle.id,
            public.change.fact.handle.id,
            secret.change.fact.handle.id
        ])
    );
    engine.apply(&program, &[minus(native)], &b).unwrap();
    let alone = visible(&engine);
    assert_eq!(alone.1.len(), 1);
    assert_eq!(alone.1[0].0, [public.change.fact.handle.id]);
    secret.change.fact.valid = ValidInterval::new(TimestampNs(0), Some(TimestampNs(4))).unwrap();
    engine
        .apply_members(&program, &[], std::slice::from_ref(&secret), &b)
        .unwrap();
    assert_eq!(visible(&engine), alone);
    assert_eq!(
        engine.materialized_scores(key, at),
        Some(Scores::from_confidence(public.change.fact.confidence))
    );
    assert_eq!(
        engine.materialized_scores(key, TimestampNs(3)),
        Some(Scores::from_confidence(secret.change.fact.confidence))
    );
    secret.change.kind = ChangeKind::Retract;
    engine.apply_members(&program, &[], &[secret], &b).unwrap();
    assert_eq!(visible(&engine), alone);
    assert_eq!(
        engine.materialized_scores(key, TimestampNs(3)),
        Some(Scores::from_confidence(public.change.fact.confidence))
    );
    assert_eq!(
        engine.member_terms(&Source::from(&public.change.fact)),
        Some(&public.terms)
    );
}

#[test]
fn coincident_clipped_native_intervals_remain_independent_in_snapshot() {
    let program = compile(vec![rule("copy", atom(6, 0, 1), vec![atom(1, 0, 1)])]);
    let (native, public, _) = rows();
    let mut second = native.clone();
    second.handle.id = FactId::new(1, 22).unwrap();
    let key = Triple {
        predicate: PredId::new(6),
        ..Source::from(&native).triple
    };
    let b = Budget::default();
    let mut engine = Engine::default();
    engine
        .load_snapshot(
            &program,
            &[plus(native.clone()), plus(second.clone())],
            std::slice::from_ref(&public),
            &b,
        )
        .unwrap();
    let ids: BTreeSet<_> = engine
        .leaf_handles(key, TimestampNs(0), &b)
        .unwrap()
        .into_iter()
        .map(|h| h.id)
        .collect();
    assert_eq!(
        ids,
        BTreeSet::from([
            native.handle.id,
            second.handle.id,
            public.change.fact.handle.id
        ])
    );
}
