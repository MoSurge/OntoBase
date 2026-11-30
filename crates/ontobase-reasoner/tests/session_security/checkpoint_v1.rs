use super::*;

// Exported by the unmodified reasoner in 3198ff2 from the two source writes
// below. The second publication contained no Boolean net changes.
const RULES: [u8; 32] = [
    193, 160, 124, 95, 197, 42, 27, 35, 255, 12, 10, 71, 202, 175, 217, 162, 46, 1, 147, 4, 125,
    47, 117, 201, 131, 200, 191, 20, 36, 143, 223, 195,
];
const FIRST: [u8; 49] = [
    1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 35, 95, 50, 200, 198, 80, 254, 164, 125,
    202, 181, 175, 20, 196, 6, 237, 181, 189, 94, 154, 19, 55, 241, 61, 15, 162, 174, 49, 95, 22,
    27, 203,
];
const SECOND: [u8; 49] = [
    1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 30, 10, 250, 142, 143, 162, 201, 55, 117,
    250, 109, 242, 137, 69, 199, 48, 206, 233, 146, 21, 109, 217, 122, 208, 64, 157, 26, 228, 82,
    223, 149, 210,
];

#[test]
fn sprint5_checkpoint_replays_metadata_only_changes_with_original_inferred_ids() {
    block_on(async {
        let path = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(path.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        let mut model = OntologyDefinition::new(1, 1);
        for (p, name) in [(2, "declared"), (3, "reported"), (4, "eligible")] {
            model.tbox.predicates.insert(
                p,
                Property {
                    name: name.to_owned(),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
        }
        store.register_ontology(TENANT, &model).unwrap();
        let mut next = store.read_manifest(&branch, None).await.unwrap();
        let expected_head = next.commit;
        next.commit = CommitEpoch(expected_head.0 + 1);
        next.schema = SchemaEpoch(1);
        store
            .commit_manifest(ManifestDelta {
                expected_head,
                next,
            })
            .await
            .unwrap();
        let session = open(&store, &branch, Default::default()).await.unwrap();
        let mut fact = change(2, 7, "public", TrustTier::UserDirect);
        fact.fact.confidence = Confidence::from_bits(0x3a00).unwrap();
        let e = write(&store, &branch, vec![fact.clone()]).await;
        session.submit_committed(&branch, e).await.unwrap();
        let cp = store
            .entailed_checkpoint(&branch, Some(e))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cp.rules, RULES);
        assert_eq!(cp.recovery.as_ref(), FIRST);
        let old = context(&branch, e, "public");
        let id = store.inferred_facts(old.snapshot.clone()).await.unwrap()[0]
            .handle
            .id;
        fact.fact.confidence = Confidence::from_bits(0x3400).unwrap();
        fact.fact.handle.policy_tags = Arc::new([Arc::from("restricted")].into());
        let end = write(&store, &branch, vec![fact]).await;
        // Install the actual Sprint 5 checkpoint, bypassing this version's writer.
        store
            .publish_entailed(
                &branch,
                Some(e),
                EntailedCheckpoint {
                    epoch: end,
                    schema: SchemaEpoch(1),
                    rules: RULES,
                    recovery: Bytes::from_static(&SECOND),
                },
                vec![],
            )
            .await
            .unwrap();
        drop(session);
        drop(store);
        let store = Arc::new(LocalStorage::open(path.path(), []).unwrap());
        let reader = open(&store, &branch, Default::default()).await.unwrap();
        let latest = context(&branch, end, "public");
        assert!(
            reader
                .explain_reasoning(&latest, target(), Default::default(), &Policy)
                .await
                .unwrap()
                .is_none()
        );
        let mut authorized = latest.clone();
        authorized.policy_tags.insert("restricted".into());
        for (ctx, numerator) in [(old, 3), (authorized, 1)] {
            let explanation = reader
                .explain_reasoning(&ctx, target(), Default::default(), &Policy)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                explanation.result.scores.viterbi,
                ExactDyadic {
                    numerator_le: vec![numerator],
                    fractional_bits: 2
                }
            );
            assert_eq!(
                store.inferred_facts(ctx.snapshot).await.unwrap()[0]
                    .handle
                    .id,
                id
            );
        }
    });
}
