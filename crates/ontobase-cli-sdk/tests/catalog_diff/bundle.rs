use super::*;
use ontobase_cli_sdk::{language::Dialect, wire::node_hex};
use ontobase_metamodel::{AnchorKind, MultimodalAnchor};
use ontobase_runtime::grounding::{GroundQuery, ground_entities};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

fn edge(i: u64, s: u64, o: u64, hidden: bool, end: i64) -> FactChange {
    let mut c = fact(i, hidden, end);
    c.fact.subject = node(s);
    c.fact.object = EncodedValue::node(node(o));
    c
}
fn node(n: u64) -> NodeId {
    NodeId::Entity(EntityId::new(1, n).unwrap())
}
fn media_model(model: &mut OntologyDefinition) {
    let class = u64::from_be_bytes(ConceptId::new(1, 1).unwrap().to_be_bytes());
    model.tbox.classes.insert(class, "Record".into());
    for (p, name, datatype, kind) in [
        (5, "body", Datatype::Utf8, AnchorKind::FullText),
        (
            6,
            "vector",
            Datatype::Int64,
            AnchorKind::Dense { dimensions: 2 },
        ),
    ] {
        model.tbox.predicates.insert(
            p,
            Property {
                name: name.into(),
                datatype,
                domain: None,
                range: None,
            },
        );
        model.anchors.push(MultimodalAnchor {
            owner_class: class,
            predicate: p,
            physical_model_id: Some(1),
            model: name.into(),
            kind,
        });
    }
}
async fn insert_media(db: &Embedded, n: u64, hidden: bool) -> CommitEpoch {
    let doc = "record passage for historical retrieval";
    let text = db
        .host()
        .storage()
        .intern_text(db.branch(), doc)
        .await
        .unwrap();
    let class = NodeId::Concept(ConceptId::new(1, 1).unwrap());
    let edit = |p, obj| {
        let mut f = fact(1000 + n * 10 + p, hidden, 10);
        f.fact.subject = node(n);
        f.fact.predicate = PredId::new(p as u32);
        f.fact.object = obj;
        f.fact.handle.trust = TrustTier::ExternalUntrusted;
        f
    };
    let body = edit(5, EncodedValue::dict_ref(text));
    let vector = edit(6, EncodedValue::int64(1));
    let fields = vec![
        FieldChange {
            fact: body.fact.clone(),
            model_id: 1,
            format: FieldFormat::Text,
            value: Some(FieldValue::Text(doc.into())),
        },
        FieldChange {
            fact: vector.fact.clone(),
            model_id: 1,
            format: FieldFormat::Dense {
                dim: 2,
                bit_width: 4,
                metric: VectorMetric::SquaredL2,
            },
            value: Some(FieldValue::Dense(vec![0.1, n as f32].into())),
        },
    ];
    db.write(
        WriteBatch {
            changes: vec![edit(1, EncodedValue::node(class)), body, vector],
            properties: vec![],
        },
        MediaBatch {
            nodes: vec![(node(n), true)],
            fields,
        },
        None,
    )
    .await
    .unwrap()
}

// Independent transitive-closure interpreter for the two alternative proofs.
// The public path ends at its shortened boundary and is absent after retract.
fn reference_reaches_four(at: i64, public_end: i64, privileged: bool) -> bool {
    let edges = [
        (1, 2, public_end, false),
        (2, 4, 10, false),
        (1, 3, 10, true),
        (3, 4, 10, true),
    ];
    let mut reachable = BTreeSet::from([1]);
    let mut work = vec![1];
    while let Some(s) = work.pop() {
        for &(from, to, end, secret) in &edges {
            if s == from
                && (0..end).contains(&at)
                && (!secret || privileged)
                && reachable.insert(to)
            {
                work.push(to);
            }
        }
    }
    reachable.contains(&4)
}
async fn panel(db: &Embedded, epoch: CommitEpoch, public_end: i64) -> Vec<String> {
    let mut output = Vec::new();
    let params = BTreeMap::from([("anchor".to_owned(), json!(node_hex(node(1))))]);
    for privileged in [false, true] {
        for point in [
            None,
            Some(-1),
            Some(0),
            Some(4),
            Some(5),
            Some(7),
            Some(8),
            Some(9),
            Some(i64::MAX),
        ] {
            let mut ctx = db
                .context("operator", "ns", Some(epoch), point.map(TimestampNs))
                .await
                .unwrap();
            if privileged {
                ctx.policy_tags = ["secret".into()].into();
            }
            let session = db.session(ctx.clone()).await.unwrap();
            for (dialect, sql) in [
                (
                    Dialect::Gql,
                    "MATCH (a)-[:input]->(b) WHERE a=$anchor RETURN b ORDER BY b",
                ),
                (
                    Dialect::Pgq,
                    "SELECT b FROM GRAPH_TABLE(g MATCH (a)-[:input]->(b) WHERE a=:anchor COLUMNS (b)) ORDER BY b",
                ),
            ] {
                let result = db.query(ctx.clone(), dialect, sql, &params).await.unwrap();
                output.push(serde_json::to_string(&result).unwrap());
            }
            let closure = session
                .conclusions(&BTreeSet::from([PredId::new(2)]), false, Default::default())
                .await
                .unwrap();
            output.push(format!("{closure:?}"));
            for at in point.into_iter().chain(point.is_none().then_some(4)) {
                let reached = closure.iter().any(|f| {
                    f.subject == node(1)
                        && f.predicate == PredId::new(2)
                        && f.object == EncodedValue::node(node(4))
                        && f.valid.contains(TimestampNs(at))
                });
                assert_eq!(
                    reached,
                    reference_reaches_four(at, public_end, privileged),
                    "epoch {epoch:?}, time {at}, privileged={privileged}"
                );
            }
            if point.is_some() {
                let host = db.host();
                let conflicts = host
                    .reasoner()
                    .conflicts(&ctx, host.security())
                    .await
                    .unwrap();
                output.push(format!("{conflicts:?}"));
                let aliases = session.alias_facts(node(12)).await.unwrap();
                output.push(format!("{aliases:?}"));
                let proof = session
                    .explain(
                        ReasoningTriple {
                            subject: node(1),
                            predicate: PredId::new(2),
                            object: EncodedValue::node(node(4)),
                        },
                        Default::default(),
                    )
                    .await
                    .unwrap();
                output.push(format!("{proof:?}"));
            }
            if let Some(at) = point {
                use ontobase_query::retrieval::{PprOptions, RetrievalRequest};
                let host = db.host();
                let mut read = host
                    .action_context(
                        ctx.clone(),
                        TrustTier::UserDirect,
                        GraphBudget {
                            max_nodes: 128,
                            max_edges: 1024,
                            max_segments: 8,
                        },
                        Default::default(),
                    )
                    .await
                    .unwrap();
                for query in [
                    GroundQuery {
                        text: Some("record".into()),
                        dense: None,
                    },
                    GroundQuery {
                        text: None,
                        dense: Some((PredId::new(6), "vector".into(), vec![0.1, 24.0])),
                    },
                ] {
                    let hits = ground_entities(&host, &mut read, &query, &[], 10)
                        .await
                        .unwrap();
                    if (0..10).contains(&at) {
                        assert!(hits.iter().any(|h| h.entity == node(24)));
                        assert_eq!(hits.iter().any(|h| h.entity == node(25)), privileged);
                    } else {
                        assert!(hits.is_empty());
                    }
                    let panel: Vec<_> = hits
                        .into_iter()
                        .map(|h| (h.entity, h.score.to_bits(), h.concepts, h.evidence))
                        .collect();
                    output.push(format!("{panel:?}"));
                }
                if at != 4 {
                    continue;
                }
                let g = read
                    .retrieve(&RetrievalRequest {
                        seeds: vec![(node(4), 1.)],
                        edge_predicates: vec![PredId::new(2)],
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                let ranking = g.ppr(PprOptions::default()).unwrap();
                let tree = g.pcst(node(4), &ranking, 4000).unwrap();
                output.push(format!(
                    "{:?}/{:?}/{:?}/{}",
                    ranking.scores(),
                    tree.status,
                    tree.nodes,
                    tree.text
                ));
            }
        }
    }
    output
}

#[test]
fn bundle_replays_historical_authorized_queries_and_recomputes_after_withdrawal() {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let from=tempfile::tempdir().unwrap();let to=tempfile::tempdir().unwrap();
        let src=Embedded::open(from.path(),TenantId(1),"main").await.unwrap();
        let mut model=OntologyDefinition::new(1,1);
        for (id,name) in [(1,"type"),(2,"input"),(3,"attribute"),(4,"same")] {
            model.tbox.predicates.insert(id,Property{name:name.into(),datatype:Datatype::Node,domain:None,range:None});
        }
        media_model(&mut model);
        model.rbox.transitive.insert(2);model.rbox.functional.insert(3);model.rbox.same_as=Some(4);
        src.define_schema(&model,SchemaEpoch(0)).await.unwrap();
        insert_media(&src,24,false).await;
        insert_media(&src,25,true).await;
        let prop=|mut edit:FactChange,id|{edit.fact.predicate=PredId::new(id);edit};
        let mut epochs=Vec::new();
        // The recursive transitivity rule has two different proofs for (1,4).
        // Only the second proof requires the secret grant.
        for changes in [
            vec![edge(1,1,2,false,10),edge(2,2,4,false,10),edge(3,1,3,true,10),edge(4,3,4,true,10),
                prop(edge(6,11,12,false,10),4),prop(edge(7,11,1,true,10),4),
                prop(edge(8,16,17,false,8),3),prop(edge(9,16,18,true,6),3)],
            vec![edge(2,2,4,false,8)],
        ]{
            epochs.push(src.write(WriteBatch{changes,properties:vec![]},Default::default(),None).await.unwrap());
        }
        let h=src.host();
        let sealed=h.storage().compact(src.branch(),CompactionOptions{target_segment_bytes:64,..Default::default()}).await.unwrap();
        assert!(sealed.snapshot.segments.len()>=2);
        let mut first=BTreeSet::new();
        for id in sealed.snapshot.segments.iter() {
            let s=h.storage().open_segment(*id).await.unwrap();
            first.insert(ontobase_segment::SegmentReader::open(&s).unwrap().node(LocalOrdinal(0)).unwrap());
        }
        assert_eq!(first.len(),sealed.snapshot.segments.len());
        h.reasoner().submit_committed(src.branch(),sealed.snapshot.commit).await.unwrap();
        epochs.push(sealed.snapshot.commit);
        epochs.push(insert_media(&src,26,false).await);
        drop(h);
        let mut expected=Vec::new();
        let end=|e| if e==epochs[0]{10}else{8};
        for &e in &epochs{expected.push(panel(&src,e,end(e)).await);}
        let dest=Embedded::open(to.path(),TenantId(1),"main").await.unwrap();
        let s=src.host();let d=dest.host();
        let target=d.catalog().branch_version(dest.branch()).await.unwrap();
        let source=s.catalog().branch_version(src.branch()).await.unwrap();
        let limit=BundleLimits{max_objects:128,max_bytes:16<<20,max_chunk_bytes:65536};
        let m=s.storage().export_bundle(&source,limit).await.unwrap();
        for o in &m.objects {
            for offset in (0..o.length).step_by(limit.max_chunk_bytes as usize) {
                let bytes=s.storage().read_bundle_chunk(&source,o,offset,(o.length-offset).min(u64::from(limit.max_chunk_bytes)) as u32).await.unwrap();
                d.storage().stage_bundle_chunk(&target,&m,BundleChunk{digest:o.digest,offset,bytes},limit).await.unwrap();
            }
        }
        let lease=d.storage().acquire_write_lease(&target,Duration::from_secs(60)).await.unwrap();
        d.storage().import_bundle_fenced(&target,&m,limit,&lease,"fresh_restore").await.unwrap();
        let mut withdrawal=edge(1,1,2,false,10);withdrawal.kind=ChangeKind::Retract;
        let revoke=WriteBatch{changes:vec![withdrawal],properties:vec![]};
        let e=src.write(revoke.clone(),Default::default(),None).await.unwrap();
        let after=panel(&src,e,0).await;
        drop(s);drop(src);from.close().unwrap();drop(d);drop(dest);
        let dst=Embedded::open(to.path(),TenantId(1),"main").await.unwrap();
        for (&e,reference) in epochs.iter().zip(&expected){assert_eq!(&panel(&dst,e,end(e)).await,reference);}
        let restored=dst.write(revoke,Default::default(),None).await.unwrap();
        assert_eq!(restored,e);assert_eq!(panel(&dst,e,0).await,after);
        assert_eq!(panel(&dst,epochs[0],10).await,expected[0]);
        eprintln!("historical_epochs={} reader_roles=2 valid_times=9 post_restore_retractions=1 segments_with_reused_ordinal_zero={} authorized_media_projections={} compared_rows_or_projections={} differences=0",epochs.len(),first.len(),(epochs.len()+2)*2*8*2,expected.iter().map(Vec::len).sum::<usize>()+after.len()+expected[0].len());
    });
}
