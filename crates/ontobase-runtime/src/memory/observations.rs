//! Candidate observations are ordinary Stated facts. This diagnostic compares
//! their recorded values without changing an authority slot or quarantining it.
use crate::OntoBase;
use ontobase_metamodel::OntologyDefinition;
use ontobase_traits::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    ops::Bound,
    time::Duration,
};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct ObservationWitness {
    pub predicate: PredId,
    pub value: EncodedValue,
    pub evidence: FactId,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct ObservationConflict {
    pub subject: NodeId,
    pub managed_predicate: PredId,
    pub left: ObservationWitness,
    pub right: ObservationWitness,
    pub valid: ReasoningSpan,
}

const MAX_WORK: usize = 65_536;

fn charge(epoch: CommitEpoch, work: &mut usize, amount: usize) -> Result<()> {
    *work = work.saturating_add(amount);
    if *work > MAX_WORK {
        return Err(Error::ReasoningBudget {
            epoch,
            stratum: None,
            rule: None,
            resource: "memory conflict candidates and slices",
            used: *work,
            limit: MAX_WORK,
        });
    }
    Ok(())
}

impl OntoBase {
    /// Full-history or point projection of the memory-specific part of
    /// `_sys_conflicts`. Evidence and interval endpoints are caller-authorized.
    pub async fn observation_conflicts(
        &self,
        ctx: &AuthContext,
    ) -> Result<Vec<ObservationConflict>> {
        let manifest = self
            .catalog()
            .read_manifest(&ctx.snapshot.branch, Some(ctx.snapshot.commit))
            .await?;
        let Some(bytes) = self
            .catalog()
            .read_ontology(ctx.snapshot.branch.tenant, manifest.schema)
            .await?
        else {
            return Ok(vec![]);
        };
        let model = OntologyDefinition::from_bytes(&bytes)
            .map_err(|e| super::invalid("observation schema", e))?;
        self.observation_conflicts_for(ctx, &model.observation_of)
            .await
    }

    pub(crate) async fn observation_conflicts_for(
        &self,
        ctx: &AuthContext,
        mapping: &BTreeMap<u32, u32>,
    ) -> Result<Vec<ObservationConflict>> {
        if mapping.is_empty() {
            return Ok(vec![]);
        }
        let epoch = ctx.snapshot.commit;
        let control = ActionControl::new(Duration::from_secs(10));
        self.storage()
            .check_stated_snapshot_readonly(&ctx.snapshot)
            .await?;
        let roles = mapping
            .iter()
            .flat_map(|(o, m)| [*o, *m])
            .collect::<BTreeSet<_>>();
        let mut work = 0;
        let mut streams = Vec::new();
        for &role in &roles {
            charge(epoch, &mut work, 1)?;
            let range = PosRange {
                kind: FactKind::Stated,
                predicate: PredId::new(role),
                start: Bound::Unbounded,
                end: Bound::Unbounded,
            };
            match self.storage().scan_pos(range, ctx.snapshot.clone()).await {
                Ok(stream) => streams.push(stream),
                Err(Error::PosIndexDisabled { .. }) => {
                    streams.clear();
                    streams.push(
                        self.storage()
                            .scan_spo(
                                SpoRange {
                                    start: Bound::Unbounded,
                                    end: Bound::Unbounded,
                                },
                                ctx.snapshot.clone(),
                            )
                            .await?,
                    );
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        let mut facts = vec![];
        for mut stream in streams {
            while let Some(row) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
                control.check()?;
                charge(epoch, &mut work, 1)?;
                let fact = row?.fact;
                if fact.handle.kind == FactKind::Stated && roles.contains(&fact.predicate.get()) {
                    facts.push(fact);
                }
            }
        }
        let handles = facts.iter().map(|r| r.handle.clone()).collect::<Vec<_>>();
        let mut history = ctx.clone();
        history.snapshot.valid_at = None;
        let point = if ctx.snapshot.valid_at.is_some() {
            Some(authorized_intervals(self.security(), ctx, &handles).await?)
        } else {
            None
        };
        let grants = match authorized_intervals(self.security(), &history, &handles).await {
            Ok(grants) => grants,
            Err(Error::Unsupported { .. }) if point.is_some() => point.clone().unwrap_or_default(),
            Err(e) => return Err(e),
        };
        let mut groups =
            BTreeMap::<(NodeId, PredId), Vec<(ObservationWitness, Vec<ValidInterval>)>>::new();
        for (i, (row, grants)) in facts.into_iter().zip(grants).enumerate() {
            if point.as_ref().is_some_and(|p| p[i].is_empty()) {
                continue;
            }
            let ranges = ValidInterval::intersect_unions(&[row.valid], &grants)
                .into_iter()
                .filter(|r| ctx.snapshot.valid_at.is_none_or(|t| r.contains(t)))
                .collect::<Vec<_>>();
            if ranges.is_empty() {
                continue;
            }
            let p = row.predicate.get();
            let managed = PredId::new(*mapping.get(&p).unwrap_or(&p));
            let witness = ObservationWitness {
                predicate: row.predicate,
                value: row.object,
                evidence: row.handle.id,
            };
            groups
                .entry((row.subject, managed))
                .or_default()
                .push((witness, ranges));
        }
        let mut output = BTreeSet::new();
        for ((subject, managed_predicate), members) in groups {
            for (i, (left, a)) in members.iter().enumerate() {
                control.check()?;
                for (right, b) in &members[i + 1..] {
                    charge(epoch, &mut work, 1)?;
                    if left.value == right.value
                        || (left.predicate == managed_predicate
                            && right.predicate == managed_predicate)
                    {
                        continue;
                    }
                    charge(epoch, &mut work, a.len().saturating_add(b.len()))?;
                    let (left, right) = if left < right {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    for valid in ValidInterval::intersect_unions(a, b) {
                        output.insert(ObservationConflict {
                            subject,
                            managed_predicate,
                            left: left.clone(),
                            right: right.clone(),
                            valid: valid.into(),
                        });
                    }
                }
            }
        }
        Ok(output.into_iter().collect())
    }
}
