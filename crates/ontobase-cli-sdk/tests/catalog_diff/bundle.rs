use super::*;
use ontobase_cli_sdk::{language::Dialect, wire::node_hex};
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

async fn panel(db: &Embedded, epoch: CommitEpoch) -> Vec<String> {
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
            if point == Some(4) {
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
        model.rbox.transitive.insert(2);model.rbox.functional.insert(3);model.rbox.same_as=Some(4);
        src.define_schema(&model,SchemaEpoch(0)).await.unwrap();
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
        let mut expected=Vec::new();
        for &e in &epochs{expected.push(panel(&src,e).await);}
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
        let after=panel(&src,e).await;
        drop(s);drop(src);from.close().unwrap();drop(d);drop(dest);
        let dst=Embedded::open(to.path(),TenantId(1),"main").await.unwrap();
        for (&e,reference) in epochs.iter().zip(&expected){assert_eq!(&panel(&dst,e).await,reference);}
        let restored=dst.write(revoke,Default::default(),None).await.unwrap();
        assert_eq!(restored,e);assert_eq!(panel(&dst,e).await,after);
        assert_eq!(panel(&dst,epochs[0]).await,expected[0]);
        eprintln!("historical_epochs=2 reader_roles=2 valid_times=9 post_restore_retractions=1 compared_rows_or_projections={} differences=0",expected.iter().map(Vec::len).sum::<usize>()+after.len()+expected[0].len());
    });
}
