//! Standalone phase-0 measurement, never linked into the workspace.
//! D2 uses the archived read driver verbatim. C2 uses its original Turtle generator.
#![forbid(unsafe_code)]
include!(env!("D2_READ"));
use std::collections::BTreeSet;
use std::time::Instant;

type Test<T> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Live<'a>(&'a dyn StorageBackend, &'a SnapshotView, CommitEpoch);
#[async_trait]
impl RdfEndpointGrants for Live<'_> {
    async fn visible_nodes(&self, nodes: &[NodeId]) -> Result<BTreeSet<NodeId>> {
        let map = self.0.rdf_node_liveness(self.1, self.2, nodes).await?;
        assert!(map.is_empty(), "fixtures must have no liveness overrides");
        Ok(nodes.iter().copied().collect())
    }
}
fn ns(t: Instant) -> u64 {
    t.elapsed().as_nanos() as u64
}

async fn phases(db: &Embedded, is_c: bool, point: i64, query: &str) -> Test<Value> {
    let view = if is_c && point == 6 {
        GovernanceView::Global
    } else {
        GovernanceView::AuthorizedDomain
    };
    let host = db.host();
    let ctx = db
        .context(
            "reader",
            if is_c { "default" } else { "public" },
            None,
            Some(TimestampNs(point)),
        )
        .await?;
    let snap = &ctx.snapshot;
    let b = ReasoningBudget::default();
    let storage = host.storage();
    let sec = host.protected_security();
    let gate = Instant::now();
    sec.authorize_rdf_scope(&ctx).await?;
    let ev = storage.protected_evidence_v1()?;
    ev.check_snapshot(snap).await?;
    let manifest = host
        .catalog()
        .read_manifest(&snap.branch, Some(snap.commit))
        .await?;
    assert!(manifest.segments.is_empty());
    assert_eq!(manifest.commit, snap.commit);
    let gate_ns = ns(gate);
    let t = Instant::now();
    let mut stream = storage.rdf_scope_candidates(&ctx).await?;
    let mut input = vec![];
    while let Some(x) = stream.try_next().await? {
        input.push(x);
    }
    let storage_ns = ns(t);
    let n = input.len();
    let t = Instant::now();
    let mut active = vec![];
    for row in input {
        let f = row.fact;
        assert!(
            row.committed_at <= snap.commit
                && f.handle.tenant == snap.branch.tenant
                && f.handle.kind == FactKind::Stated
                && f.handle.namespace == ctx.namespace
                && f.handle.policy_tags.is_subset(&ctx.policy_tags)
        );
        let g = authorized_intervals(sec, &ctx, std::slice::from_ref(&f.handle)).await?;
        for v in ValidInterval::intersect_unions(&[f.valid], &g[0]) {
            active.push((f.clone(), v));
        }
    }
    let grants_ns = ns(t);
    let live = Live(storage, snap, manifest.segment_checkpoint);
    let t = Instant::now();
    for (f, _) in &active {
        let other = <&[u8; 8]>::try_from(f.object.as_bytes())
            .ok()
            .and_then(|v| NodeId::from_be_bytes(*v).ok())
            .unwrap_or(f.subject);
        let nodes = BTreeSet::from([f.subject, other]);
        assert_eq!(
            live.visible_nodes(&nodes.iter().copied().collect::<Vec<_>>())
                .await?,
            nodes
        );
    }
    let endpoints_ns = ns(t);
    let t = Instant::now();
    for (f, _) in &active {
        assert!(ev.checked_lineage(snap, &[f.handle.id]).await?[0].is_empty());
    }
    let provenance_ns = ns(t);
    let t = Instant::now();
    let mut roots = RdfStatedCommit {
        native: StatedCommit {
            epoch: snap.commit,
            schema: manifest.schema,
            changes: vec![],
        },
        members: vec![],
    };
    for (mut fact, valid) in active {
        let member = storage.rdf_members(snap, &[fact.handle.id]).await?;
        if let [Some(m)] = member.as_slice() {
            let r = &m.change.fact;
            assert!(
                m.change.kind == ChangeKind::Insert
                    && r.handle == fact.handle
                    && r.valid == fact.valid
                    && r.object == fact.object
                    && r.predicate == fact.predicate
                    && r.subject == fact.subject
                    && r.confidence == fact.confidence
                    && r.props_ref == fact.props_ref
            );
        } else {
            assert!(matches!(member.as_slice(), [None]));
        }
        fact.valid = valid;
        let change = FactChange {
            kind: ChangeKind::Insert,
            fact,
        };
        if let Some(m) = &member[0] {
            roots.members.push(RdfMemberChange {
                change,
                terms: m.terms.clone(),
            });
        } else {
            roots.native.changes.push(change);
        }
    }
    let members_ns = ns(t);
    let count = roots.native.changes.len() + roots.members.len();
    let t = Instant::now();
    let pinned = if view == GovernanceView::Global {
        host.reasoner()
            .pin_global_rdf(&manifest, &ctx, roots, &[], b)
            .await?
    } else {
        host.reasoner()
            .pin_authorized_roots(&manifest, &ctx, roots, b)
            .await?
    };
    let pin_ns = ns(t);
    let mut probes = vec![];
    for p in if is_c { vec![0, 3] } else { vec![0, 2, 3, 7] } {
        let predicates = if p == 0 {
            BTreeSet::new()
        } else {
            BTreeSet::from([PredId::new(p)])
        };
        let t = Instant::now();
        let (out, _) = pinned.rdf_projection(&ctx, &predicates, &live, b).await?;
        let projection = ns(t);
        let trees: usize = out.proofs.iter().map(|x| x.explanation.proofs.len()).sum();
        let measures = (out.stated.len(), out.closure.len(), out.proofs.len());
        let t = Instant::now();
        drop(out);
        let free = ns(t);
        probes.push(json!({"p":p,"ns":projection,"drop_ns":free,"counts":measures,"trees":trees}));
    }
    drop(pinned);
    let engine = host.query_engine(Default::default())?;
    let t = Instant::now();
    let mut rdf = engine.open_rdf_with_view(ctx.clone(), b, view).await?;
    let open_ns = ns(t);
    let t = Instant::now();
    let out = rdf.materialize(&BTreeSet::new()).await?;
    let evaluate_ns = ns(t);
    assert_eq!(out.stated.len(), count);
    assert_eq!(
        json!([out.stated.len(), out.closure.len(), out.proofs.len()]),
        probes[0]["counts"]
    );
    let t = Instant::now();
    drop(out);
    drop(rdf);
    let release_ns = ns(t);
    let t = Instant::now();
    let rows = sparql_bounded_with_view(db, ctx, query, b, view).await?;
    let sparql_ns = ns(t);
    let size = rows["rows"].as_array().ok_or("no rows")?.len();
    assert_eq!(size, 1);
    let mut native_ns = 0;
    if !is_c {
        let hex = std::env::var("D2_ANCHOR")?;
        let req = Request {
            db,
            mode: "low_priv_authorized_domain",
            op: "native_point",
            a: NodeId::from_be_bytes(u64::from_str_radix(&hex, 16)?.to_be_bytes())?,
            text: String::new(),
            params: BTreeMap::from([("anchor".to_owned(), json!(hex))]),
        };
        let t = Instant::now();
        assert_eq!(req.run().await?, 1);
        native_ns = ns(t);
    }
    Ok(
        json!({"gate_ns":gate_ns,"scope_scan_ns":storage_ns,"grants_ns":grants_ns,"endpoints_ns":endpoints_ns,
        "lineage_ns":provenance_ns,"member_roots_ns":members_ns,"pin_ns":pin_ns,"projection":probes,
        "direct_open_ns":open_ns,"direct_materialize_ns":evaluate_ns,"direct_drop_ns":release_ns,
        "sparql_point_ns":sparql_ns,"native_point_ns":native_ns,"candidates":n,"granted":count,"point":point}),
    )
}
fn main() -> Test<()> {
    let args: Vec<_> = std::env::args().collect();
    if args[1] == "seed" {
        println!("{}", run(&args));
        return Ok(());
    }
    let dir = Path::new(&args[2]);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let is_c = args[1] == "c2";
        if is_c {
            let db = Embedded::open(dir, T, "main").await?;
            let schema: OntologyDefinition =
                serde_json::from_slice(&std::fs::read("schema.json")?)?;
            db.define_schema(&schema, SchemaEpoch(0)).await?;
            for ns in ["default", "private"] {
                let ctx = db.context("operator", ns, None, None).await?;
                let receipt = import_rdf(
                    &db,
                    &ctx,
                    Format::Turtle,
                    &std::fs::read(format!("{ns}.ttl"))?,
                    None,
                    &format!("expc-42-{ns}"),
                    &CallCancel::default(),
                )
                .await?;
                db.wait(receipt.commit, Duration::from_secs(120)).await?;
            }
        }
        let db = Embedded::open(dir, T, "main").await?;
        let text = if is_c {
            std::fs::read_to_string("point.rq")?
        } else {
            query_text("sparql_point")
        };
        for i in 0..12 {
            for &t in if is_c { &[6i64, 10][..] } else { &[42i64][..] } {
                let v = phases(&db, is_c, t, &text).await?;
                println!("{}", json!({"iteration":i,"measurement":v}));
            }
        }
        Ok(())
    })
}
