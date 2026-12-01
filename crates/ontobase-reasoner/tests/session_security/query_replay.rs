use super::*;

#[test]
fn historical_cache_miss_and_inline_replay_share_a_request_budget() {
    block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
        let branch = store.ensure_main(TENANT).unwrap();
        schema(&store, &branch, 1).await;
        let session = open(&store, &branch, Default::default()).await.unwrap();
        let first = write(
            &store,
            &branch,
            vec![change(2, 1, "public", TrustTier::UserDirect)],
        )
        .await;
        session.submit_committed(&branch, first).await.unwrap();
        let old = store.read_manifest(&branch, Some(first)).await.unwrap();
        let latest = write(
            &store,
            &branch,
            vec![change(3, 2, "public", TrustTier::UserDirect)],
        )
        .await;
        session.submit_committed(&branch, latest).await.unwrap();
        let current = store.read_manifest(&branch, Some(latest)).await.unwrap();
        let tiny = ReasoningBudget {
            max_candidates: 0,
            ..Default::default()
        };
        for budget in [
            tiny,
            ReasoningBudget {
                max_bytes: 0,
                ..Default::default()
            },
        ] {
            assert!(matches!(
                session
                    .pin_query(&old, EntailmentRead::EventualSnapshot, budget)
                    .await,
                Err(Error::ReasoningBudget {
                    rule: None,
                    stratum: None,
                    ..
                })
            ));
        }
        let history = session
            .pin_query(&old, EntailmentRead::EventualSnapshot, Default::default())
            .await
            .unwrap();
        assert_eq!(history.epoch(), first);
        // A successful historical replay does not evict the published Arc.
        assert_eq!(
            session
                .pin_query(&current, EntailmentRead::EventualSnapshot, tiny)
                .await
                .unwrap()
                .epoch(),
            latest
        );
        let before = store.entailed_checkpoint(&branch, None).await.unwrap();
        let mut first_delta = None;
        for i in 3..=5 {
            write(
                &store,
                &branch,
                vec![change(3, i, "public", TrustTier::UserDirect)],
            )
            .await;
            if i == 3 {
                first_delta = Some(store.read_manifest(&branch, None).await.unwrap());
            }
        }
        let target = store.read_manifest(&branch, None).await.unwrap();
        let inline = EntailmentRead::StrictInlineDelta {
            max_commits: 3,
            max_changes: 3,
        };
        let one = first_delta.unwrap();
        // Find the exact allowance for recovery + one change independently in
        // each dimension. Subsequent commits must debit that same allowance.
        for bytes in [false, true] {
            let make_budget = |n| {
                if bytes {
                    ReasoningBudget {
                        max_bytes: n,
                        ..Default::default()
                    }
                } else {
                    ReasoningBudget {
                        max_candidates: n,
                        ..Default::default()
                    }
                }
            };
            let mut low = 0;
            let mut high = 1_000_000;
            while low < high {
                let n = low + (high - low) / 2;
                match session.pin_query(&one, inline, make_budget(n)).await {
                    Ok(_) => high = n,
                    Err(Error::ReasoningBudget { .. }) => low = n + 1,
                    Err(error) => panic!("{error}"),
                }
            }
            assert!(
                session
                    .pin_query(&one, inline, make_budget(low))
                    .await
                    .is_ok()
            );
            assert!(matches!(
                session.pin_query(&target, inline, make_budget(low)).await,
                Err(Error::ReasoningBudget { .. })
            ));
        }
        assert!(matches!(
            session
                .pin_query(
                    &target,
                    EntailmentRead::StrictInlineDelta {
                        max_commits: 2,
                        max_changes: 3
                    },
                    Default::default()
                )
                .await,
            Err(Error::ReasoningBudget {
                resource: "inline commits",
                limit: 2,
                ..
            })
        ));
        assert!(matches!(
            session
                .pin_query(
                    &target,
                    EntailmentRead::StrictInlineDelta {
                        max_commits: 3,
                        max_changes: 2
                    },
                    Default::default()
                )
                .await,
            Err(Error::ReasoningBudget {
                resource: "inline changes",
                limit: 2,
                ..
            })
        ));
        assert_eq!(
            session
                .pin_query(&target, inline, Default::default())
                .await
                .unwrap()
                .epoch(),
            target.commit
        );
        assert_eq!(
            before,
            store.entailed_checkpoint(&branch, None).await.unwrap()
        );
    });
}
