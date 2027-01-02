use super::{GraphBudget, SnapshotSearch};
use crate::{
    encode_segment, search_fields,
    text::{AnalyzerSpec, TextAnalyzerRegistry},
};
use ontobase_id::EntityId;
use ontobase_traits::*;
use std::{
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
};
use tantivy::tokenizer::{NgramTokenizer, TextAnalyzer};

const TENANT: TenantId = TenantId(17);
const P: PredId = PredId::new(43);

fn bigrams() -> TextAnalyzer {
    TextAnalyzer::from(NgramTokenizer::new(2, 2, false).unwrap())
}

fn spec(epoch: u32) -> AnalyzerSpec {
    AnalyzerSpec {
        profile: "cjk-bigram".into(),
        epoch,
    }
}

fn field(id: u64, text: &str) -> FieldChange {
    let subject = NodeId::Entity(EntityId::new(TENANT.0, id).unwrap());
    FieldChange {
        model_id: 1,
        format: FieldFormat::Text,
        value: Some(FieldValue::Text(text.into())),
        fact: FactRecord {
            handle: FactHandle {
                tenant: TENANT,
                id: FactId::new(TENANT.0, id).unwrap(),
                kind: FactKind::Stated,
                trust: TrustTier::ExternalUntrusted,
                namespace: "docs".into(),
                policy_tags: Default::default(),
            },
            subject,
            predicate: P,
            object: EncodedValue::node(subject),
            valid: ValidInterval::ALL,
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        },
    }
}

fn seal(fields: &[FieldChange], epoch: u32) -> UnifiedSegment {
    let nodes = fields
        .iter()
        .map(|f| (f.fact.subject, true))
        .collect::<Vec<_>>();
    let graph = encode_segment(TENANT, &nodes, &[]).unwrap();
    search_fields::seal_with_analyzer(graph, fields, &spec(epoch), bigrams()).unwrap()
}

#[test]
fn custom_bm25_matches_all_hot_scores_bit_for_bit() {
    let rows = [
        field(1, "查询查询图谱"),
        field(2, "无关内容"),
        field(3, "知识图谱"),
        field(4, "查询系统"),
        field(5, "不含检索词的热文档"),
    ];
    let mut registry = TextAnalyzerRegistry::default();
    registry.register(spec(1), bigrams).unwrap();
    let registry = Arc::new(registry);
    let cold = [seal(&rows[..2], 1), seal(&rows[2..3], 1)];
    let mixed = View(&cold, &rows[3..]).open(registry.clone()).unwrap();
    let all_hot = View(&[], &rows).open(registry).unwrap();
    let scores = |search: &SnapshotSearch| {
        search
            .text_with_analyzer(P, 1, "查询图谱", 10, &spec(1))
            .unwrap()
            .iter()
            .map(|hit| (hit.fact.handle.id.sequence(), hit.score.to_bits()))
            .collect::<Vec<_>>()
    };
    let actual = scores(&mixed);
    assert_eq!(actual, scores(&all_hot));
    assert_eq!(
        mixed
            .text_for_slot(P, 1, "查询图谱", 10)
            .unwrap()
            .iter()
            .map(|hit| (hit.fact.handle.id.sequence(), hit.score.to_bits()))
            .collect::<Vec<_>>(),
        actual
    );
    let mut ids = actual.iter().map(|&(id, _)| id).collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, [1, 3, 4]);
    assert!(
        all_hot
            .text_with_analyzer(P, 1, "查询", 10, &spec(2))
            .is_err()
    );
    assert!(mixed.text(P, 1, "查询", 10).is_err());
}

#[test]
fn slot_search_ignores_other_models_and_filtered_rows() {
    let mut other = field(1, "查询系统");
    other.model_id = 2;
    let cold = [
        seal(&[other, field(2, "查询系统")], 2),
        seal(&[field(3, "查询系统")], 1),
    ];
    let mut registry = TextAnalyzerRegistry::default();
    registry.register(spec(1), bigrams).unwrap();
    registry.register(spec(2), bigrams).unwrap();
    let mut hot = field(4, "Query System");
    hot.model_id = 3;
    let mut view = View(&cold, &[hot]).open(Arc::new(registry)).unwrap();
    view.restrict_fields(|f| f.handle.id.sequence() != 2);
    for (model, query, id) in [(1, "查询", 3), (2, "查询", 1), (3, "query", 4)] {
        let hits = view.text_for_slot(P, model, query, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].fact.handle.id.sequence(), id);
    }
}

#[test]
fn unknown_and_mixed_epochs_fail_even_for_nonmatching_documents() {
    let cold = [
        seal(&[field(1, "查询系统")], 1),
        seal(&[field(2, "无关内容")], 2),
    ];
    let mut registry = TextAnalyzerRegistry::default();
    assert!(View(&cold, &[]).open(Arc::new(registry.clone())).is_err());
    registry.register(spec(2), bigrams).unwrap();
    assert!(View(&cold, &[]).open(Arc::new(registry.clone())).is_err());
    registry.register(spec(1), bigrams).unwrap();
    let registry = Arc::new(registry);
    let mixed = View(&cold, &[]).open(registry.clone()).unwrap();
    assert!(mixed.text_for_slot(P, 1, "查询", 10).is_err());
    assert!(matches!(
        mixed.text_with_analyzer(P, 1, "查询", 10, &spec(1)),
        Err(Error::InvalidInput {
            field: "text analyzer",
            ..
        })
    ));

    // A superseded epoch-2 row no longer contributes to the visible corpus.
    let replaced = View(&cold, &[field(2, "查询接口")]).open(registry).unwrap();
    assert_eq!(replaced.text_for_slot(P, 1, "查询", 10).unwrap().len(), 2);
    assert_eq!(
        replaced
            .text_with_analyzer(P, 1, "查询", 10, &spec(1))
            .unwrap()
            .len(),
        2
    );
}

// Synchronous read-only plugins exercise the public snapshot opening path.
struct View<'a>(&'a [UnifiedSegment], &'a [FieldChange]);

impl View<'_> {
    fn open(&self, registry: Arc<TextAnalyzerRegistry>) -> Result<SnapshotSearch> {
        let ctx = AuthContext {
            snapshot: SnapshotView {
                branch: BranchName {
                    tenant: TENANT,
                    name: "main".into(),
                },
                commit: CommitEpoch(2),
                valid_at: Some(TimestampNs(1)),
            },
            principal: "reader".into(),
            namespace: "docs".into(),
            policy_tags: Default::default(),
        };
        let budget = GraphBudget {
            max_nodes: 8,
            max_edges: 8,
            max_segments: 2,
        };
        let future = SnapshotSearch::open_with_analyzers(self, self, self, &ctx, budget, registry);
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => result,
            Poll::Pending => panic!("in-memory read unexpectedly blocked"),
        }
    }
}

#[async_trait]
impl SecurityEvaluator for View<'_> {
    async fn allowed_ordinals(&self, _: &AuthContext, id: SegmentId) -> Result<RoaringBitmap> {
        Ok((0..self.open_segment(id).await?.node_count).collect())
    }
    async fn filter_facts(&self, _: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        Ok((0..facts.len() as u32).collect())
    }
}

#[async_trait]
impl CatalogControlPlane for View<'_> {
    async fn read_manifest(
        &self,
        branch: &BranchName,
        _: Option<CommitEpoch>,
    ) -> Result<SemanticSnapshot> {
        Ok(SemanticSnapshot {
            branch: branch.clone(),
            commit: CommitEpoch(2),
            schema: SchemaEpoch(0),
            segment_checkpoint: CommitEpoch(1),
            segments: self.0.iter().map(|seg| seg.id).collect(),
            lake: None,
        })
    }
    fn current_tbox(&self, _: TenantId, _: &BranchName) -> Result<Arc<ImmutableTBox>> {
        unreachable!()
    }
    async fn commit_manifest(&self, _: ManifestDelta) -> Result<SemanticSnapshot> {
        unreachable!()
    }
    async fn create_branch(&self, _: &BranchName, _: &BranchName) -> Result<BranchMeta> {
        unreachable!()
    }
}

#[async_trait]
impl StorageBackend for View<'_> {
    async fn open_segment(&self, id: SegmentId) -> Result<Arc<UnifiedSegment>> {
        Ok(Arc::new(
            self.0.iter().find(|seg| seg.id == id).unwrap().clone(),
        ))
    }
    async fn media_delta(&self, _: &SnapshotView, _: CommitEpoch) -> Result<MediaBatch> {
        Ok(MediaBatch {
            nodes: Vec::new(),
            fields: self.1.to_vec(),
        })
    }
    async fn apply_batch(&self, _: WriteBatch, _: WriteOptions) -> Result<CommitEpoch> {
        unreachable!()
    }
    async fn scan_spo(&self, _: SpoRange, _: SnapshotView) -> Result<FactStream> {
        unreachable!()
    }
    async fn scan_pos(&self, _: PosRange, _: SnapshotView) -> Result<FactStream> {
        unreachable!()
    }
    async fn scan_osp(&self, _: OspRange, _: SnapshotView) -> Result<FactStream> {
        unreachable!()
    }
    async fn read_property(
        &self,
        _: PropsRef,
        _: PredId,
        _: SnapshotView,
    ) -> Result<Option<Bytes>> {
        unreachable!()
    }
    async fn intern_text(&self, _: &BranchName, _: &str) -> Result<u64> {
        unreachable!()
    }
    async fn resolve_text(&self, _: &BranchName, _: u64) -> Result<String> {
        unreachable!()
    }
    async fn l0_delta_overlay(&self, _: SnapshotView) -> Result<Arc<DeltaAdjacencyView>> {
        unreachable!()
    }
}
