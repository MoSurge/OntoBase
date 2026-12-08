//! Extended test module compiled beside the unmodified v0.2 composition fixture.
use super::*;
use std::collections::BTreeSet;

struct StrictReader;

#[async_trait]
impl QueryEntailment for StrictReader {
    fn branch(&self) -> &BranchName {
        panic!("unexpected old branch access")
    }
    fn schema(&self) -> SchemaEpoch {
        panic!("unexpected old schema access")
    }
    fn epoch(&self) -> CommitEpoch {
        panic!("unexpected old epoch access")
    }
    fn rules(&self) -> [u8; 32] {
        panic!("unexpected old rules access")
    }
    fn govern(
        &self,
        _: &FactRecord,
        _: Option<TimestampNs>,
        _: ReasoningBudget,
    ) -> Result<(Vec<ValidInterval>, usize)> {
        panic!("unexpected global fallback")
    }
    async fn scan(
        &self,
        _: &AuthContext,
        _: L1Query,
        _: &dyn QueryEvidence,
        _: ReasoningBudget,
    ) -> Result<ReasonedRows> {
        panic!("unexpected unrestricted scan")
    }
}

#[async_trait]
impl RdfEndpointGrants for StrictReader {
    async fn visible_nodes(&self, _: &[NodeId]) -> Result<BTreeSet<NodeId>> {
        panic!("unsupported projection requested endpoint grants")
    }
}

fn unsupported<T>(value: Result<T>, operation: &'static str) {
    assert!(matches!(value, Err(Error::Unsupported { operation: got }) if operation == got));
    println!("default_RDF operation={operation:?} error=Unsupported");
}

#[test]
fn all_v03_optional_rdf_operations_have_exact_denials() {
    block_on(async {
        let ctx = context();
        let view = &ctx.snapshot;
        let roots = RdfStatedCommit {
            native: StatedCommit {
                epoch: view.commit,
                schema: SchemaEpoch(1),
                changes: vec![],
            },
            members: vec![],
        };
        let manifest = SemanticSnapshot {
            branch: view.branch.clone(),
            schema: roots.native.schema,
            commit: view.commit,
            segment_checkpoint: CommitEpoch(0),
            segments: Arc::from([]),
            lake: None,
        };
        let budget = ReasoningBudget::default();
        let storage: &dyn StorageBackend = &Storage;
        let security = Security::default();
        let policy: &dyn SecurityEvaluator = &security;
        let scheduler: &dyn ReasoningScheduler = &Reasoner;
        let session: &dyn QueryEntailment = &StrictReader;
        unsupported(
            policy.authorize_rdf_scope(&ctx).await,
            "RDF authorization scope",
        );
        unsupported(
            scheduler
                .pin_global_rdf(&manifest, &ctx, roots.clone(), &[], budget)
                .await,
            "global RDF governance",
        );
        unsupported(
            scheduler
                .pin_authorized_roots(&manifest, &ctx, roots, budget)
                .await,
            "pin authorized reasoning roots",
        );
        unsupported(
            session
                .rdf_projection(&ctx, &BTreeSet::new(), &StrictReader, budget)
                .await,
            "authorized RDF projection",
        );
        unsupported(storage.rdf_scope_candidates(&ctx).await, "RDF scoped roots");
        unsupported(
            storage.rdf_graph_edges(view, 1).await,
            "independent RDF adjacency",
        );
        unsupported(
            storage.rdf_node_liveness(view, CommitEpoch(0), &[]).await,
            "scoped node liveness",
        );
        unsupported(storage.rdf_members(view, &[]).await, "RDF member lookup");
        unsupported(
            storage
                .next_rdf_stated_commit(&view.branch, None, view.commit)
                .await,
            "RDF source journal",
        );
        let branch = BranchName {
            tenant: view.branch.tenant,
            name: "no-legacy-write".into(),
        };
        let key = ActionReceiptKey {
            branch: branch.clone(),
            namespace: ctx.namespace,
            principal: ctx.principal,
            action: "import-rdf".into(),
            key: "consumer".into(),
        };
        unsupported(
            storage.lookup_rdf_receipt(&key, [0; 32]).await,
            "RDF assertion receipt",
        );
        let commit = RdfCommit {
            action: ActionCommit {
                key,
                request_hash: [0; 32],
                expected_head: view.commit,
                writes: Default::default(),
                output: Default::default(),
                control: ActionControl::new(Duration::from_secs(1)),
            },
            lease: WriteLease::issued(branch, 0, 1),
            texts: Default::default(),
            fresh_nodes: Default::default(),
            members: vec![],
        };
        unsupported(storage.commit_rdf(commit).await, "atomic RDF members");
    });
}
