//! Query and re-extract from a Passage whose only media version is sealed.
use super::*;
use ontobase_cli_sdk::{
    QueryFailure,
    interop::sparql_on_host_with_options,
    language::{self, QueryResult, Witness},
};
use ontobase_query::GovernanceView;
use ontobase_runtime::{
    OntoBase,
    extraction::{ExtractionDisposition, ExtractionRequest},
};
use ontobase_segment::{
    SegmentReader, encode_segment,
    graph::GraphBudget,
    search_fields::seal_with_analyzer,
    text::{
        AnalyzerSpec, TextAnalyzerRegistry,
        tokenizer::{NgramTokenizer, TextAnalyzer},
    },
};

struct Access(Policy<false>);
#[async_trait]
impl SecurityEvaluator for Access {
    async fn authorize_rdf_scope(&self, ctx: &AuthContext) -> Result<()> {
        if ctx.snapshot.branch.tenant == TENANT && ctx.principal.as_ref() == "operator" {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    async fn authorize_grammar(&self, ctx: &AuthContext, class: ConceptId) -> Result<()> {
        self.0.authorize_grammar(ctx, class).await
    }
    async fn authorize_action_effects(
        &self,
        ctx: &AuthContext,
        action: &ActionSpec,
        _: &[FactRecord],
        _: &[FactChange],
    ) -> Result<()> {
        if action.name.as_ref() != "_sys_extract" {
            return Err(Error::PermissionDenied);
        }
        self.authorize_rdf_scope(ctx).await
    }
    async fn filter_facts(&self, ctx: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        self.0.filter_facts(ctx, facts).await
    }
    async fn historical_grants(
        &self,
        ctx: &AuthContext,
        facts: &[FactHandle],
    ) -> Result<HistoryGrants> {
        self.0.historical_grants(ctx, facts).await
    }
    async fn allowed_ordinals(&self, ctx: &AuthContext, id: SegmentId) -> Result<RoaringBitmap> {
        self.0.allowed_ordinals(ctx, id).await
    }
}

fn registry(epoch: u32) -> (AnalyzerSpec, Arc<TextAnalyzerRegistry>) {
    let spec = AnalyzerSpec {
        profile: "custom-test-v1".into(),
        epoch,
    };
    let mut registry = TextAnalyzerRegistry::new();
    registry
        .register(spec.clone(), || {
            TextAnalyzer::from(NgramTokenizer::new(2, 2, false).unwrap())
        })
        .unwrap();
    (spec, Arc::new(registry))
}

// The local reasoning journal rejects external graph rewrites. This catalog
// adds an immutable, media-only Passage to snapshots from its first commit.
// All graph facts, write leases and extraction proofs remain in LocalStorage.
struct PassageCatalog {
    store: Arc<LocalStorage>,
    from: SnapshotView,
    segment: SegmentId,
}
#[async_trait]
impl CatalogControlPlane for PassageCatalog {
    async fn read_manifest(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        let mut snapshot = self.store.read_manifest(branch, at).await?;
        if branch == &self.from.branch && snapshot.commit >= self.from.commit {
            assert!(snapshot.segments.is_empty());
            snapshot.segments = [self.segment].into();
        }
        Ok(snapshot)
    }
    async fn branch_version(&self, branch: &BranchName) -> Result<BranchVersion> {
        self.store.branch_version(branch).await
    }
    async fn read_ontology(&self, tenant: TenantId, epoch: SchemaEpoch) -> Result<Option<Bytes>> {
        self.store.read_ontology(tenant, epoch).await
    }
    fn current_tbox(&self, tenant: TenantId, branch: &BranchName) -> Result<Arc<ImmutableTBox>> {
        self.store.current_tbox(tenant, branch)
    }
    async fn commit_manifest(&self, delta: ManifestDelta) -> Result<SemanticSnapshot> {
        self.store.commit_manifest(delta).await
    }
    async fn create_branch(&self, source: &BranchName, name: &BranchName) -> Result<BranchMeta> {
        self.store.create_branch(source, name).await
    }
}

async fn publish(store: &LocalStorage, segment: &UnifiedSegment) -> AuthContext {
    let branch = store.ensure_main(TENANT).unwrap();
    store.import_segment(segment).await.unwrap();
    let head = store.branch_version(&branch).await.unwrap();
    let manifest = store
        .publish_schema(
            &head,
            Bytes::from_static(include_bytes!("../fixtures/chk08-ontology.json")),
        )
        .await
        .unwrap();
    let commit = store
        .apply_batch(
            WriteBatch {
                changes: vec![
                    fact(31, 31, 1, EncodedValue::node(cls(2)), TrustTier::UserDirect),
                    fact(71, 7, 1, EncodedValue::node(cls(3)), TrustTier::UserDirect),
                ],
                ..Default::default()
            },
            WriteOptions {
                branch: branch.clone(),
                expected_head: Some(manifest.commit),
            },
        )
        .await
        .unwrap();
    AuthContext {
        snapshot: SnapshotView {
            branch,
            commit,
            valid_at: Some(TimestampNs(0)),
        },
        principal: "operator".into(),
        namespace: "records".into(),
        policy_tags: Default::default(),
    }
}

async fn gql(
    host: &OntoBase,
    ctx: &AuthContext,
    view: GovernanceView,
) -> std::result::Result<QueryResult, QueryFailure> {
    let session = host
        .query_engine(Default::default())?
        .open_with_view(
            ctx.clone(),
            EntailmentRead::ReadMyWrites,
            GraphBudget {
                max_segments: 8,
                max_nodes: 256,
                max_edges: 4096,
            },
            Default::default(),
            view,
        )
        .await?;
    Ok(language::execute(
        host,
        &session,
        Dialect::Gql,
        "MATCH (a)-[:peer]->(b) RETURN a, b",
        &Default::default(),
        Default::default(),
    )
    .await?)
}

#[test]
fn sealed_passage_requires_the_exact_host_analyzer_for_extraction_and_queries() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let body = fact(
        131,
        31,
        4,
        EncodedValue::inline_text("source").unwrap(),
        TrustTier::ExternalUntrusted,
    )
    .fact;
    let (spec, analyzers) = registry(1);
    let segment = seal_with_analyzer(
        encode_segment(TENANT, &[(body.subject, true)], &[]).unwrap(),
        &[field(&body, Some("source"))],
        &spec,
        analyzers.get(&spec).unwrap(),
    )
    .unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    assert_ne!(reader.header().capabilities & 0x20, 0);
    assert!(reader.extension(0x183).is_some());
    assert!(reader.extension(0x184).unwrap().bytes.starts_with(b"TA01"));

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(LocalStorage::open(dir.path(), []).unwrap());
    let mut ctx = publish(&store, &segment).await;
    let catalog = Arc::new(PassageCatalog {
        store: store.clone(),
        from: ctx.snapshot.clone(),
        segment: segment.id,
    });
    let branch = &ctx.snapshot.branch;
    let reasoner = Arc::new(
        ReasoningSession::open(
            store.clone(),
            catalog.clone(),
            branch.clone(),
            None,
            vec![],
            Default::default(),
            Default::default(),
        )
        .await
        .unwrap(),
    );
    reasoner
        .submit_committed(branch, ctx.snapshot.commit)
        .await
        .unwrap();
    let security = Arc::new(Access(Policy(Arc::default())));
    let builder = OntoBaseBuilder {
        storage: store.clone(),
        catalog: catalog.clone(),
        reasoner,
        action_runtime: Arc::new(
            KBox::new(store.clone(), catalog, security.clone(), Default::default()).unwrap(),
        ),
        security,
        federation: Arc::new(Tables::<false>),
    };
    let host = builder.clone().build_with_text_analyzers(analyzers.clone());
    assert!(Arc::ptr_eq(host.text_analyzers(), &analyzers));
    let request = |key: &str| ExtractionRequest {
        target_class: u64::from_be_bytes(class().to_be_bytes()),
        passage: body.subject,
        body_fact: body.handle.id,
        document: serde_json::to_vec(&json!({"identity":["PKEY"],"peer":[node_hex(node(7))]}))
            .unwrap(),
        query: String::new(),
        vector: None,
        idempotency_key: key.into(),
    };
    let control = || ActionControl::new(Duration::from_secs(30));
    let first = host
        .extract_configured(&ctx, request("first"), control())
        .await
        .unwrap();
    assert_eq!(first.disposition, ExtractionDisposition::Created);
    ctx.snapshot.commit = first.commit;
    let facts = host.alias_facts(&ctx, first.subject).await.unwrap();
    let get = |predicate| {
        &facts
            .iter()
            .find(|r| r.fact.predicate == PredId::new(predicate))
            .unwrap()
            .fact
    };
    let peer = get(6);
    assert_eq!(peer.handle.kind, FactKind::Stated);
    let roots = store
        .protected_evidence_v1()
        .unwrap()
        .checked_lineage(&ctx.snapshot, &[peer.handle.id])
        .await
        .unwrap();
    assert_eq!(roots[0].len(), 1);
    assert_eq!(
        roots[0][0].source,
        ExtractionSource {
            passage: body.subject,
            body: body.handle.id
        }
    );
    let witness = node_hex(NodeId::Fact(peer.handle.id));
    let domain = GovernanceView::AuthorizedDomain;
    let result = gql(&host, &ctx, domain).await.unwrap();
    assert_eq!(
        result,
        gql(&host, &ctx, GovernanceView::Global).await.unwrap()
    );
    assert_eq!(result.rows.len(), 1);
    assert_eq!(
        result.rows[0].values,
        [json!(node_hex(first.subject)), json!(node_hex(node(7)))]
    );
    assert_eq!(result.rows[0].trust, "external_untrusted");
    assert_eq!(
        result.rows[0].witnesses,
        [Witness {
            fact_id: witness.clone(),
            kind: "Stated"
        }]
    );
    // "peer" and "identity" use hex-encoded catalog IRIs. Project identity
    // instead of the canonical blank-node labels assigned during RDF export.
    let sparql = sparql_on_host_with_options(
        &host,
        ctx.clone(),
        "SELECT ?id WHERE {
            ?a <urn:ontobase:schema:v1:predicate:70656572> ?b .
            ?a <urn:ontobase:schema:v1:predicate:6964656e74697479> ?id
        }",
        Default::default(),
        domain,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(sparql["rows"].as_array().unwrap().len(), 1);
    let row = &sparql["rows"][0];
    assert_eq!(
        row["bindings"],
        json!({"id":{"literal":{"lexical":"PKEY","datatype":"http://www.w3.org/2001/XMLSchema#string"}}})
    );
    assert_eq!(row["trust"], "external_untrusted");
    let mut ids = [witness, node_hex(NodeId::Fact(get(2).handle.id))];
    ids.sort();
    assert_eq!(
        row["witnesses"],
        json!(ids.map(|fact_id| Witness {
            kind: "stated",
            fact_id
        }))
    );
    for missing in [
        builder.clone().build(),
        builder.build_with_text_analyzers(registry(2).1),
    ] {
        let err = gql(&missing, &ctx, domain).await.unwrap_err();
        assert!(
            matches!(&err, QueryFailure::Engine(Error::Backend { operation: "search full text", source })
            if source.to_string().contains("unregistered text analyzer")),
            "{err:?}"
        );
        assert!(matches!(
            missing
                .extract_configured(&ctx, request("missing"), control())
                .await,
            Err(Error::Backend {
                operation: "search full text",
                ..
            })
        ));
    }
    // A new idempotency key forces the extraction transaction to run again.
    let again = host
        .extract_configured(&ctx, request("again"), control())
        .await
        .unwrap();
    assert_eq!(again.disposition, ExtractionDisposition::Merged);
    assert_eq!(again.subject, first.subject);
    assert!(again.commit > first.commit);
}
