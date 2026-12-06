use super::*;
use std::time::Duration;

#[test]
fn rdf_member_and_lexical_digest_survive_publication_reopen_and_fork() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStorage::open(dir.path(), []).unwrap();
        let branch = store.ensure_main(TenantId(1)).unwrap();
        let program = rule_program();
        let budget = Budget::default();
        let native = FactId::new(1, 10).unwrap();
        let e1 = insert(&store, &branch, native, false).await;
        let (mut state, delta) = Materialization::bootstrap(&store, &branch, &program, &budget, e1)
            .await
            .unwrap();
        let previous = state.checkpoint(&program);
        store
            .publish_entailed(&branch, None, previous.clone(), delta)
            .await
            .unwrap();
        let native_row = state.engine.stated().pop().unwrap();
        let member = |id, terms: &'static [u8]| {
            let mut fact = native_row.clone();
            fact.handle.id = FactId::new(1, id).unwrap();
            fact.handle.trust = TrustTier::ExternalUntrusted;
            RdfMemberChange {
                change: FactChange {
                    kind: ChangeKind::Insert,
                    fact,
                },
                terms: Bytes::from_static(terms),
            }
        };
        let members = vec![
            member(11, b"subject and source A"),
            member(12, b"subject and source B"),
        ];
        let version = store.branch_version(&branch).await.unwrap();
        let lease = store
            .acquire_write_lease(&version, Duration::from_secs(30))
            .await
            .unwrap();
        let e2 = store
            .commit_rdf(RdfCommit {
                action: ActionCommit {
                    key: ActionReceiptKey {
                        branch: branch.clone(),
                        principal: "tester".into(),
                        namespace: native_row.handle.namespace.clone(),
                        action: "rdf".into(),
                        key: "insert".into(),
                    },
                    request_hash: [1; 32],
                    expected_head: e1,
                    writes: Default::default(),
                    output: Bytes::new(),
                    control: ActionControl::new(Duration::from_secs(30)),
                },
                lease,
                fresh_nodes: Default::default(),
                texts: Default::default(),
                members: members.clone(),
            })
            .await
            .unwrap()
            .commit;
        let delta = state
            .step(&store, &branch, &program, &budget, e2)
            .await
            .unwrap();
        assert!(delta.is_empty());
        let next = state.checkpoint(&program);
        store
            .publish_entailed(&branch, Some(e1), next.clone(), delta)
            .await
            .unwrap();
        let record = Materialization::next(&store, &branch, Some(e1), e2)
            .await
            .unwrap();
        let mut changed = record.clone();
        changed.members[1].terms = Bytes::from_static(b"alternative lexical form");
        assert_ne!(
            extend_digest([0; 32], &record),
            extend_digest([0; 32], &changed)
        );
        let copy = BranchName {
            tenant: TenantId(1),
            name: "rdf-fork".into(),
        };
        store.create_branch(&branch, &copy).await.unwrap();
        drop(store);
        let store = LocalStorage::open(dir.path(), []).unwrap();
        for name in [&branch, &copy] {
            let before = Materialization::recover(&store, name, &program, &budget, &previous)
                .await
                .unwrap();
            assert_eq!(before.engine.stated().len(), 1);
            let view = Materialization::recover(&store, name, &program, &budget, &next)
                .await
                .unwrap();
            assert_eq!(view.engine.stated().len(), 3);
            for m in &members {
                assert_eq!(
                    view.engine
                        .member_terms(&crate::engine::Source::from(&m.change.fact)),
                    Some(&m.terms)
                );
            }
            let head = Triple {
                predicate: PredId::new(2),
                ..triple(&native_row)
            };
            let leaves = view
                .engine
                .leaf_handles(head, TimestampNs(5), &budget)
                .unwrap()
                .into_iter()
                .map(|h| h.id)
                .collect::<BTreeSet<_>>();
            assert_eq!(
                leaves,
                BTreeSet::from([
                    native,
                    members[0].change.fact.handle.id,
                    members[1].change.fact.handle.id
                ])
            );
        }
    });
}
