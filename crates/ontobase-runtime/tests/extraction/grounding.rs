use super::*;
use ontobase_runtime::grounding::{GroundQuery, ground_entities};
use ontobase_segment::{
    Direction, SegmentReader, encode_segment,
    graph::GraphBudget,
    search_fields::{fields, seal_with_analyzer},
    text::{
        AnalyzerSpec, TextAnalyzerRegistry, TextError,
        tokenizer::{NgramTokenizer, TextAnalyzer},
    },
};

pub(super) fn custom_analyzer(epoch: u32) -> (AnalyzerSpec, Arc<TextAnalyzerRegistry>) {
    let spec = AnalyzerSpec {
        profile: "custom-test-v1".into(),
        epoch,
    };
    let mut registry = TextAnalyzerRegistry::default();
    registry
        .register(spec.clone(), || {
            TextAnalyzer::from(NgramTokenizer::new(2, 2, false).unwrap())
        })
        .unwrap();
    (spec, Arc::new(registry))
}

// External manifest replacements are not certified reasoning transactions.
// Keep the real compacted graph and its checkpoint, and let this catalog serve
// the same rows with a different text index only at the compacted epoch.
struct SealedCatalog {
    inner: Arc<dyn CatalogControlPlane>,
    snapshot: SemanticSnapshot,
}

#[async_trait]
impl CatalogControlPlane for SealedCatalog {
    async fn read_manifest(
        &self,
        branch: &BranchName,
        at: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        let mut state = self.inner.read_manifest(branch, at).await?;
        if state.branch == self.snapshot.branch && state.commit == self.snapshot.commit {
            state.segments = self.snapshot.segments.clone();
        }
        Ok(state)
    }
    async fn branch_version(&self, branch: &BranchName) -> Result<BranchVersion> {
        self.inner.branch_version(branch).await
    }
    async fn read_ontology(&self, tenant: TenantId, schema: SchemaEpoch) -> Result<Option<Bytes>> {
        self.inner.read_ontology(tenant, schema).await
    }
    fn current_tbox(&self, tenant: TenantId, branch: &BranchName) -> Result<Arc<ImmutableTBox>> {
        self.inner.current_tbox(tenant, branch)
    }
    async fn commit_manifest(&self, delta: ManifestDelta) -> Result<SemanticSnapshot> {
        self.inner.commit_manifest(delta).await
    }
    async fn create_branch(&self, from: &BranchName, name: &BranchName) -> Result<BranchMeta> {
        self.inner.create_branch(from, name).await
    }
}

pub(super) async fn seal_custom_text(
    store: &LocalStorage,
    mut builder: OntoBaseBuilder,
    ctx: &mut AuthContext,
    spec: &AnalyzerSpec,
    registry: &TextAnalyzerRegistry,
) -> OntoBaseBuilder {
    let branch = &ctx.snapshot.branch;
    let mut snapshot = store
        .compact(branch, Default::default())
        .await
        .unwrap()
        .snapshot;
    assert_eq!(snapshot.segment_checkpoint, ctx.snapshot.commit);
    assert_eq!(snapshot.segments.len(), 1);
    let original = store.open_segment(snapshot.segments[0]).await.unwrap();
    let source = SegmentReader::open(&original).unwrap();
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for ordinal in (0..original.node_count).map(LocalOrdinal) {
        nodes.push((
            source.node(ordinal).unwrap(),
            source.is_alive(ordinal).unwrap(),
        ));
        for edge in source.neighbors(ordinal, Direction::Out).unwrap() {
            edges.push(edge.unwrap());
        }
    }
    let graph = encode_segment(TENANT, &nodes, &edges).unwrap();
    let analyzer = registry.get(spec).unwrap();
    let segment = seal_with_analyzer(graph, &fields(&original).unwrap(), spec, analyzer).unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    assert_ne!(reader.header().capabilities & 0x20, 0);
    assert_eq!(
        reader.extension(0x183).unwrap().bytes,
        source.extension(0x183).unwrap().bytes
    );
    assert!(reader.extension(0x184).unwrap().bytes.starts_with(b"TA01"));
    store.import_segment(&segment).await.unwrap();
    snapshot.segments = [segment.id].into();
    ctx.snapshot.commit = snapshot.commit;
    builder
        .reasoner
        .submit_committed(branch, snapshot.commit)
        .await
        .unwrap();
    builder.catalog = Arc::new(SealedCatalog {
        inner: builder.catalog,
        snapshot,
    });
    builder
}

async fn decision<'a>(
    host: &'a OntoBase,
    ctx: &AuthContext,
) -> ontobase_runtime::ActionContext<'a> {
    let budget = GraphBudget {
        max_segments: 1,
        max_nodes: 32,
        max_edges: 64,
    };
    host.action_context(
        ctx.clone(),
        TrustTier::UserDirect,
        budget,
        Default::default(),
    )
    .await
    .unwrap()
}

#[test]
fn ground_entities_uses_the_authorized_sealed_text_profile_and_epoch() {
    runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (store, builder, mut ctx) =
            builder_with_model(dir.path(), corpus::definition(), None).await;
        let (spec, analyzers) = custom_analyzer(1);
        let host = builder.clone().build_with_text_analyzers(analyzers.clone());
        assert!(Arc::ptr_eq(host.text_analyzers(), &analyzers));
        seed(&host, &mut ctx).await;
        // Only bigrams match these fragments of public, secret and expired.
        let query = GroundQuery {
            text: Some("ubl ecr xpi".into()),
            dense: None,
        };
        let classes = [word(class(2))];
        let mut hot = decision(&host, &ctx).await;
        assert!(
            ground_entities(&host, &mut hot, &query, &classes, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let builder = seal_custom_text(&store, builder, &mut ctx, &spec, &analyzers).await;
        let host = builder.clone().build_with_text_analyzers(analyzers);
        let mut sealed = decision(&host, &ctx).await;
        let hits = ground_entities(&host, &mut sealed, &query, &classes, 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entity, node(PASSAGE));
        assert_eq!(hits[0].concepts, classes);
        assert_eq!(
            hits[0].evidence.iter().map(|f| f.id).collect::<Vec<_>>(),
            [id(BODY), id(100 + BODY)]
        );
        assert_eq!(sealed.taint(), TrustTier::ExternalUntrusted);

        for missing in [
            builder.clone().build(),
            builder.build_with_text_analyzers(custom_analyzer(2).1),
        ] {
            let mut decision = decision(&missing, &ctx).await;
            assert!(matches!(
                ground_entities(&missing, &mut decision, &query, &classes, 10).await,
                Err(Error::Backend { operation: "search full text", source })
                    if matches!(source.downcast_ref::<TextError>(), Some(TextError::Invalid(_)))
            ));
        }
    });
}
