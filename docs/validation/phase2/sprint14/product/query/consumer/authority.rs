//! Public-host Q3 consumer. Only B has the complete template triples at [4, 6).
use ontobase_cli_sdk::{Embedded, binding::w3c_error, interop::sparql_bounded_with_view};
use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_traits::*;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path, time::Duration};

const TENANT: TenantId = TenantId(7);
const QUERY: &str = "CONSTRUCT { ?s <urn:target> ?v } WHERE { ?s <urn:condition> ?v }";

fn fact(seq: u64, subject: u64, p: u32, value: i64, trust: TrustTier, hidden: bool) -> FactChange {
    let (start, end) = if p == 3 { (4, 6) } else { (0, 10) };
    FactChange {
        kind: ChangeKind::Insert,
        fact: FactRecord {
            handle: FactHandle {
                id: FactId::new(TENANT.0, seq).unwrap(),
                tenant: TENANT,
                namespace: "records".into(),
                kind: FactKind::Stated,
                trust,
                policy_tags: if hidden {
                    BTreeSet::from(["staff".into()]).into()
                } else {
                    Default::default()
                },
            },
            subject: NodeId::Entity(EntityId::new(TENANT.0, subject).unwrap()),
            predicate: PredId::new(p),
            object: EncodedValue::int64(value),
            valid: ValidInterval::new(TimestampNs(start), Some(TimestampNs(end))).unwrap(),
            confidence: Confidence::ONE,
            props_ref: None,
        },
    }
}

async fn seeded(path: &Path, include_hidden: bool) -> (Embedded, CommitEpoch) {
    let db = Embedded::open(path, TENANT, "main").await.unwrap();
    let mut model = OntologyDefinition::new(1, 1);
    for (id, name) in [(2, "urn:condition"), (3, "urn:target")] {
        model.tbox.predicates.insert(
            id,
            Property {
                name: name.into(),
                datatype: Datatype::Int64,
                domain: None,
                range: None,
            },
        );
    }
    db.define_schema(&model, SchemaEpoch(0)).await.unwrap();
    let mut changes = Vec::new();
    for (i, (left, right)) in [
        (TrustTier::UserDirect, TrustTier::ExternalUntrusted),
        (TrustTier::ExternalUntrusted, TrustTier::UserDirect),
        (TrustTier::UserDirect, TrustTier::UserDirect),
    ]
    .into_iter()
    .enumerate()
    {
        let i = i as u64 + 1;
        changes.push(fact(i, i, 2, i as i64, left, false));
        // The predicate AND object are publicly visible on a different subject.
        changes.push(fact(
            10 + i,
            10 + i,
            3,
            i as i64,
            TrustTier::UserDirect,
            false,
        ));
        if include_hidden {
            changes.push(fact(20 + i, i, 3, i as i64, right, true));
        }
    }
    let e = db
        .write(
            WriteBatch {
                changes,
                ..Default::default()
            },
            Default::default(),
            None,
        )
        .await
        .unwrap();
    db.wait(e, Duration::from_secs(20)).await.unwrap();
    (db, e)
}

fn witnesses(row: &Value) -> BTreeSet<String> {
    row["witnesses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["fact_id"].as_str().unwrap().to_string())
        .collect()
}
fn id(seq: u64) -> String {
    format!(
        "{:016x}",
        u64::from_be_bytes(FactId::new(TENANT.0, seq).unwrap().to_be_bytes())
    )
}

#[test]
fn construct_reauthorizes_the_exact_template_on_both_stores() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(check());
}
async fn check() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (a, ea) = seeded(a.path(), false).await;
    let (b, eb) = seeded(b.path(), true).await;
    assert_eq!(ea, eb);
    for view in [GovernanceView::Global, GovernanceView::AuthorizedDomain] {
        for t in [None, Some(3), Some(4), Some(5), Some(6)] {
            let point = t.map(TimestampNs);
            let low = a
                .context("reader", "records", Some(ea), point)
                .await
                .unwrap();
            let mut high = b
                .context("reader", "records", Some(eb), point)
                .await
                .unwrap();
            high.policy_tags.insert("staff".into());
            let default = ReasoningBudget::default();
            let la = sparql_bounded_with_view(&a, low.clone(), QUERY, default, view)
                .await
                .unwrap();
            let lb = sparql_bounded_with_view(&b, low.clone(), QUERY, default, view)
                .await
                .unwrap();
            assert_eq!(la, serde_json::json!({"type":"construct","rows":[]}));
            assert_eq!(la, lb);
            let ha = sparql_bounded_with_view(&a, high.clone(), QUERY, default, view)
                .await
                .unwrap();
            assert_eq!(ha, la);
            let hb = sparql_bounded_with_view(&b, high.clone(), QUERY, default, view)
                .await
                .unwrap();
            let expected = t.is_none_or(|p| (4..6).contains(&p));
            let rows = hb["rows"].as_array().unwrap();
            assert_eq!(rows.len(), if expected { 3 } else { 0 }, "{hb}");
            let mut checked = BTreeSet::new();
            for row in rows {
                assert_eq!(row["triple"]["predicate"], "urn:target");
                let value = row["triple"]["object"]["literal"]["lexical"]
                    .as_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                assert!(checked.insert(value) && (1..=3).contains(&value));
                assert_eq!(
                    row["trust"],
                    if value == 3 {
                        "user_direct"
                    } else {
                        "external_untrusted"
                    }
                );
                assert_eq!(witnesses(row), BTreeSet::from([id(value), id(20 + value)]));
                assert_eq!(row["valid_start_ns"], t.unwrap_or(4).to_string());
                assert_eq!(row["valid_end_ns"], t.map_or(6, |p| p + 1).to_string());
            }
            if t == Some(4) {
                // The low reader sees both each condition and an actual target using
                // the identical object. Their subjects differ for every public pair.
                for db in [&a, &b] {
                    let mut subjects = Vec::new();
                    for name in ["urn:condition", "urn:target"] {
                        let source = format!("SELECT ?s ?v WHERE {{ ?s <{name}> ?v }}");
                        let eligible =
                            sparql_bounded_with_view(db, low.clone(), &source, default, view)
                                .await
                                .unwrap();
                        let eligible = eligible["rows"].as_array().unwrap();
                        assert_eq!(eligible.len(), 3);
                        let nodes: BTreeSet<_> = eligible
                            .iter()
                            .map(|row| row["bindings"]["s"].to_string())
                            .collect();
                        let values: BTreeSet<_> = eligible
                            .iter()
                            .map(|row| row["bindings"]["v"]["literal"]["lexical"].as_str().unwrap())
                            .collect();
                        assert_eq!(values, BTreeSet::from(["1", "2", "3"]));
                        subjects.push(nodes);
                    }
                    assert!(subjects[0].is_disjoint(&subjects[1]));
                }
                let mixed = "CONSTRUCT { ?s <urn:condition> ?v . ?s <urn:target> ?v . ?s <urn:absent> ?v } WHERE { ?s <urn:condition> ?v }";
                let mixed_low = sparql_bounded_with_view(&a, low.clone(), mixed, default, view)
                    .await
                    .unwrap();
                assert_eq!(
                    mixed_low,
                    sparql_bounded_with_view(&b, low.clone(), mixed, default, view)
                        .await
                        .unwrap()
                );
                let public = mixed_low["rows"].as_array().unwrap();
                assert_eq!(public.len(), 3);
                assert!(
                    public
                        .iter()
                        .all(|r| r["triple"]["predicate"] == "urn:condition")
                );
                let mixed_high = sparql_bounded_with_view(&b, high.clone(), mixed, default, view)
                    .await
                    .unwrap();
                let all = mixed_high["rows"].as_array().unwrap();
                assert_eq!(all.len(), 6);
                for name in ["urn:condition", "urn:target"] {
                    assert_eq!(
                        all.iter()
                            .filter(|r| r["triple"]["predicate"] == name)
                            .count(),
                        3
                    );
                }
                // This request shares the budget between authorized source
                // enumeration and the result set. Measure the exact boundary.
                let mut lo = 0usize;
                let mut hi = 256usize;
                while hi - lo > 1 {
                    let cap = (lo + hi) / 2;
                    let limit = ReasoningBudget {
                        max_derived: cap,
                        ..default
                    };
                    match sparql_bounded_with_view(&b, high.clone(), QUERY, limit, view).await {
                        Ok(value) => {
                            assert_eq!(value, hb);
                            hi = cap;
                        }
                        Err(error) => {
                            assert_eq!(w3c_error(error)["code"], "BudgetExceeded");
                            lo = cap;
                        }
                    }
                }
                let exact = ReasoningBudget {
                    max_derived: hi,
                    ..default
                };
                assert_eq!(
                    sparql_bounded_with_view(&b, high.clone(), QUERY, exact, view)
                        .await
                        .unwrap(),
                    hb
                );
                let tight = ReasoningBudget {
                    max_derived: lo,
                    ..default
                };
                let denied = sparql_bounded_with_view(&b, high.clone(), QUERY, tight, view)
                    .await
                    .unwrap_err();
                let err = w3c_error(denied);
                assert_eq!(err["code"], "BudgetExceeded", "{err}");
                assert!(err.get("rows").is_none() && err.get("result").is_none());
                for db in [&a, &b] {
                    assert_eq!(
                        sparql_bounded_with_view(db, low.clone(), QUERY, tight, view)
                            .await
                            .unwrap(),
                        la
                    );
                }
                println!(
                    "view={view:?} exact_budget={hi} one_below={lo} authorized_answers=3 error={err} no_partial_result=true low_twins_equal=true public_where=3 public_other_subject_targets=3 mixed_templates_public=3 mixed_templates_staff=6 absent_output=0"
                );
            }
            println!(
                "view={view:?} valid_at={t:?} low_A=0 low_B=0 staff_A=0 staff_B={} exact_witness_pairs={} trust_and_intersection_checked=true",
                rows.len(),
                checked.len()
            );
        }
    }
}
