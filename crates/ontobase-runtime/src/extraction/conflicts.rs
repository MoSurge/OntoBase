//! Public _sys_conflicts projection for extraction review. The legacy
//! exhaustive reasoner diagnostic kind remains source-compatible.
use super::*;
#[derive(Debug, Clone)]
pub enum SystemConflict {
    Reasoned(ConflictRecord),
    ManagedObservation(crate::memory::ObservationConflict),
    Extraction {
        diagnostic: NodeId,
        target: NodeId,
        evidence: FactId,
    },
}
impl OntoBase {
    pub async fn system_conflicts(&self, ctx: &AuthContext) -> Result<Vec<SystemConflict>> {
        let mut out = self
            .conflicts(ctx)
            .await?
            .into_iter()
            .map(SystemConflict::Reasoned)
            .collect::<Vec<_>>();
        let state = self
            .catalog()
            .read_manifest(&ctx.snapshot.branch, Some(ctx.snapshot.commit))
            .await?;
        let Some(bytes) = self
            .catalog()
            .read_ontology(ctx.snapshot.branch.tenant, state.schema)
            .await?
        else {
            return Ok(out);
        };
        let m = OntologyDefinition::from_bytes(&bytes).map_err(|e| invalid("schema", e))?;
        out.extend(
            self.observation_conflicts_for(ctx, &m.observation_of)
                .await?
                .into_iter()
                .map(SystemConflict::ManagedObservation),
        );
        let Some(mapping) = m.extraction else {
            return Ok(out);
        };
        let range = PosRange {
            kind: FactKind::Stated,
            predicate: PredId::new(mapping.conflict),
            start: Bound::Unbounded,
            end: Bound::Unbounded,
        };
        let ctl = ActionControl::new(Duration::from_secs(10));
        let statements = match self.storage().scan_pos(range, ctx.snapshot.clone()).await {
            Ok(stream) => rows(stream, &ctl).await?,
            Err(Error::PosIndexDisabled { .. }) => {
                rows(
                    self.storage()
                        .scan_spo(
                            SpoRange {
                                start: Bound::Unbounded,
                                end: Bound::Unbounded,
                            },
                            ctx.snapshot.clone(),
                        )
                        .await?,
                    &ctl,
                )
                .await?
            }
            Err(e) => return Err(e),
        };
        for row in statements
            .into_iter()
            .filter(|r| r.handle.kind == FactKind::Stated && r.predicate.get() == mapping.conflict)
        {
            if !self
                .security()
                .filter_facts(ctx, std::slice::from_ref(&row.handle))
                .await?
                .contains(0)
            {
                continue;
            }
            let Ok(Value::Node(target)) = row.object.decode(None) else {
                continue;
            };
            let candidates = self.alias_facts(ctx, target).await?;
            if !candidates
                .iter()
                .any(|r| r.fact.predicate.get() == mapping.identity)
            {
                continue;
            }
            let origin = self
                .storage()
                .extraction_sources(&ctx.snapshot, &[row.handle.id])
                .await?;
            if origin.first().is_some_and(|sources| !sources.is_empty()) {
                out.push(SystemConflict::Extraction {
                    diagnostic: row.subject,
                    target,
                    evidence: row.handle.id,
                });
            }
        }
        Ok(out)
    }
}
