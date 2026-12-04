use super::*;
use ontobase_runtime::{extraction::SystemConflict, memory::SlotCommand};
use std::{collections::BTreeSet, time::Duration};

const OBS: u32 = 9;
const OWL_FUNCTIONAL: u32 = 10;

#[test]
fn non_replacing_observations_require_two_authorized_witnesses_on_the_same_slice() {
    futures_executor::block_on(async {
        for stack in [sprint11::Stack::Local, sprint11::Stack::Memory] {
            let dir = tempfile::tempdir().unwrap();
            let mut m = model();
            for (p, name) in [
                (7, "alternate-root"),
                (8, "recursive"),
                (OBS, "proposed-status"),
                (OWL_FUNCTIONAL, "ordinary-functional"),
            ] {
                m.tbox.predicates.insert(
                    p,
                    Property {
                        name: name.into(),
                        datatype: Datatype::Node,
                        domain: None,
                        range: None,
                    },
                );
            }
            m.functional_at_time.insert(STATUS);
            m.observation_of.insert(OBS, STATUS);
            m.rbox.functional.insert(OWL_FUNCTIONAL);
            let mut invalid = m.clone();
            invalid.rbox.subproperty.push((OBS, STATUS));
            assert!(invalid.compile(Default::default()).is_err());
            let branch = BranchName {
                tenant: TENANT,
                name: "main".into(),
            };
            let mem = matches!(stack, sprint11::Stack::Memory)
                .then(|| Arc::new(memory::Memory::new(branch.clone(), &m)));
            let mut f = sprint11::Fixture::assemble(dir.path(), branch.clone(), m, mem).await;
            let declare = SlotCommand {
                generation: f.version.generation,
                schema: f.version.schema,
                key: "truth".into(),
                slot: f.slot,
                at: TimestampNs(0),
                value: Some(f.on),
                trust: TrustTier::UserDirect,
                policy_tags: Default::default(),
                origins: vec![],
            };
            let receipt =
                f.db.transition_memory(
                    &f.ctx,
                    &declare,
                    ActionControl::new(Duration::from_secs(10)),
                )
                .await
                .unwrap();
            let fact_id = FactId::from_be_bytes(receipt.output[..].try_into().unwrap()).unwrap();
            f.refresh().await;
            let before = f.ctx.clone();
            let observation = |id, p, value, start, end, tag: Option<&'static str>| {
                let mut r = fact(
                    id,
                    1,
                    p,
                    EncodedValue::node(n(value)),
                    TrustTier::UserDirect,
                );
                r.fact.valid =
                    ValidInterval::new(TimestampNs(start), Some(TimestampNs(end))).unwrap();
                if let Some(t) = tag {
                    r.fact.handle.policy_tags = Arc::new([Arc::from(t)].into_iter().collect());
                }
                r
            };
            let rows = vec![
                observation(30, OBS, 2, 2, 10, Some("observation-until-5")),
                observation(31, OBS, 3, 3, 6, Some("secret")),
                observation(32, OBS, 2, 4, 7, None),
                observation(40, OWL_FUNCTIONAL, 3, 1, 9, None),
                observation(41, OWL_FUNCTIONAL, 4, 1, 9, None),
            ];
            let commit =
                f.db.apply_and_entail(
                    WriteBatch {
                        changes: rows,
                        properties: vec![],
                    },
                    WriteOptions {
                        branch: branch.clone(),
                        expected_head: Some(f.version.head),
                    },
                )
                .await
                .unwrap();
            commit.entailment.unwrap();
            f.refresh().await;
            let mut visible = f.ctx.clone();
            visible.policy_tags.insert("observation-until-5".into());
            visible.snapshot.valid_at = Some(TimestampNs(4));
            let conflicts = f.db.system_conflicts(&visible).await.unwrap();
            assert!(conflicts.iter().any(|c|matches!(c,SystemConflict::Reasoned(r) if r.kind==ConflictKind::FunctionalProperty && r.left.predicate==PredId::new(OWL_FUNCTIONAL))));
            let reported = conflicts
                .into_iter()
                .filter_map(|c| match c {
                    SystemConflict::ManagedObservation(row) => Some(row),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(reported.len(), 2); // same value, independent reports
            let authorize = |id| FactId::new(TENANT.0, id).unwrap();
            for (id, start, end) in [(30, 2, 5), (32, 4, 7)] {
                assert!(reported.iter().any(|r| r.valid
                    == ReasoningSpan {
                        start,
                        end: Some(end)
                    }
                    && BTreeSet::from([r.left.evidence, r.right.evidence])
                        == BTreeSet::from([fact_id, authorize(id)])));
            }
            let mut privileged = visible.clone();
            privileged.policy_tags.insert("secret".into());
            let all = f.db.observation_conflicts(&privileged).await.unwrap();
            assert_eq!(all.len(), 5);
            assert!(all.iter().any(|r| r.valid
                == ReasoningSpan {
                    start: 3,
                    end: Some(5)
                }
                && BTreeSet::from([r.left.evidence, r.right.evidence])
                    == BTreeSet::from([authorize(30), authorize(31)])));
            let mut history = visible.clone();
            history.snapshot.valid_at = None;
            assert_eq!(
                f.db.observation_conflicts(&history).await.unwrap(),
                reported
            );
            for (t, count) in [(1, 0), (2, 1), (4, 2), (5, 1), (7, 0)] {
                visible.snapshot.valid_at = Some(TimestampNs(t));
                assert_eq!(
                    f.db.observation_conflicts(&visible).await.unwrap().len(),
                    count
                );
            }
            assert!(
                f.db.observation_conflicts(&before)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let authority =
                f.db.storage()
                    .memory_slot(&history.snapshot, f.slot)
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(
                (authority.handle.id, authority.object, authority.valid.end()),
                (fact_id, f.on, None)
            );
            println!(
                "non_replacing_observations stack={stack:?} public_independent_witnesses=2 privileged_pairs=5 historical_permission_expiry=5 managed_overwrites=0 hidden_leaks=0"
            );
        }
    });
}
