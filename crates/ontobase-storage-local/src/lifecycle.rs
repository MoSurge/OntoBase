use crate::ontology::PreparedOntology;
use crate::{
    Branch, Clock, LocalStorage, Published, backend, check_head, corrupt, invalid, manifest,
    persist,
};
use ontobase_metamodel::OntologyDefinition;
use ontobase_traits::*;
use std::{
    ops::Bound,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

pub(super) fn decode_name(value: &[u8]) -> Result<(u64, bool)> {
    let (id, suffix) = value
        .split_first_chunk::<8>()
        .ok_or_else(|| corrupt("invalid branch ID"))?;
    let retired = match suffix {
        [] => false,
        [1] => true,
        _ => return Err(corrupt("invalid branch lifecycle marker")),
    };
    Ok((u64::from_be_bytes(*id), retired))
}

impl Branch {
    pub(super) fn ensure_live(&self) -> Result<()> {
        if self.retired.load(Ordering::Acquire) {
            Err(Error::Fenced)
        } else {
            Ok(())
        }
    }
    pub(super) fn version(&self) -> Result<BranchVersion> {
        self.ensure_live()?;
        let head = self.published.load();
        Ok(BranchVersion {
            branch: head.state.branch.clone(),
            generation: self.generation()?,
            head: head.state.commit,
            schema: head.state.schema,
        })
    }
    fn generation(&self) -> Result<u64> {
        Ok(u64::from_be_bytes(crate::record::fixed(&self.scope[2..])?))
    }
    pub(super) fn compare(&self, expected: &BranchVersion) -> Result<()> {
        let current = self.version()?;
        if current.generation != expected.generation || current.branch != expected.branch {
            return Err(Error::Fenced);
        }
        check_head(expected.head, current.head)?;
        if current.schema != expected.schema {
            return Err(invalid("expected_schema", "schema changed"));
        }
        Ok(())
    }
}

impl LocalStorage {
    pub(super) fn active_branch(&self, name: &BranchName) -> Result<Arc<Branch>> {
        let branch = self.branch(name)?;
        branch.ensure_live()?;
        Ok(branch)
    }
    pub(super) fn live_branches(
        &self,
        tenant: TenantId,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BranchVersion>> {
        if !(1..=4096).contains(&limit) {
            return Err(invalid("limit", "expected 1..=4096"));
        }
        let prefix = tenant.0.to_be_bytes().to_vec();
        let start = match after {
            None => Bound::Included(prefix.clone()),
            Some(s) => Bound::Excluded([prefix.as_slice(), s.as_bytes()].concat()),
        };
        let end = tenant.0.checked_add(1).map_or(Bound::Unbounded, |n| {
            Bound::Excluded(n.to_be_bytes().to_vec())
        });
        // A listing has one linearization point with creation and retirement.
        let _guard = self.writer()?;
        let mut result = Vec::new();
        for entry in self.names.range((start, end)) {
            let (key, value) = entry
                .into_inner()
                .map_err(|e| backend("list branches", e))?;
            if decode_name(&value)?.1 {
                continue;
            }
            let name =
                std::str::from_utf8(&key[2..]).map_err(|_| corrupt("invalid branch name"))?;
            result.push(
                self.active_branch(&BranchName {
                    tenant,
                    name: name.into(),
                })?
                .version()?,
            );
            if result.len() == limit {
                break;
            }
        }
        Ok(result)
    }
    pub(super) fn retire(&self, expected: &BranchVersion) -> Result<()> {
        let mut clock = self.writer()?;
        let branch = self.branch(&expected.branch)?;
        branch.compare(expected)?;
        if expected.branch.name.as_ref() == "main" {
            return Err(invalid("branch", "main is protected"));
        }
        let key = [
            expected.branch.tenant.0.to_be_bytes().as_slice(),
            expected.branch.name.as_bytes(),
        ]
        .concat();
        let mut value = expected.generation.to_be_bytes().to_vec();
        value.push(1);
        let mut batch = self.batch();
        batch.insert(&self.names, key, value);
        persist(batch)?;
        branch.retired.store(true, Ordering::Release);
        clock.leases.remove(&branch.scope);
        Ok(())
    }
    pub(super) fn issue_lease(
        &self,
        expected: &BranchVersion,
        ttl: Duration,
    ) -> Result<WriteLease> {
        let mut clock = self.writer()?;
        let branch = self.active_branch(&expected.branch)?;
        branch.compare(expected)?;
        let deadline = Instant::now()
            .checked_add(ttl)
            .filter(|_| !ttl.is_zero())
            .ok_or_else(|| invalid("lease duration", "must have a finite positive duration"))?;
        let old = self
            .fences
            .get(branch.scope)
            .map_err(|e| backend("read fence", e))?
            .map(|v| crate::record::fixed(&v).map(u64::from_be_bytes))
            .transpose()?
            .unwrap_or(0);
        let token = old
            .checked_add(1)
            .ok_or_else(|| invalid("lease", "fencing tokens exhausted"))?;
        let mut batch = self.batch();
        batch.insert(
            &self.fences,
            branch.scope.as_slice(),
            token.to_be_bytes().as_slice(),
        );
        persist(batch)?;
        let lease = WriteLease::issued(expected.branch.clone(), expected.generation, token);
        clock.leases.insert(branch.scope, (lease.clone(), deadline));
        Ok(lease)
    }
    pub(super) fn check_fence(
        &self,
        branch: &Branch,
        clock: &Clock,
        lease: Option<&WriteLease>,
    ) -> Result<()> {
        branch.ensure_live()?;
        if let Some(lease) = lease {
            let (issued, deadline) = clock.leases.get(&branch.scope).ok_or(Error::Fenced)?;
            if !issued.same_grant(lease) {
                return Err(Error::Fenced);
            }
            if *deadline <= Instant::now() {
                return Err(Error::LeaseExpired);
            }
        }
        Ok(())
    }
    pub(super) fn check_schema_change(
        &self,
        head: &SemanticSnapshot,
        schema: SchemaEpoch,
    ) -> Result<()> {
        if head.schema != schema && self.read_entailed_checkpoint(&head.branch, None)?.is_some() {
            return Err(Error::Unsupported {
                operation: "in-place reasoning program migration",
            });
        }
        Ok(())
    }
    pub(super) fn publish_model(
        &self,
        expected: &BranchVersion,
        raw: &[u8],
    ) -> Result<SemanticSnapshot> {
        let definition =
            OntologyDefinition::from_bytes(raw).map_err(|e| invalid("ontology", e.to_string()))?;
        let prepared = PreparedOntology::new(&definition)?;
        let epoch = prepared.epoch;
        let mut clock = self.writer()?;
        let branch = self.active_branch(&expected.branch)?;
        branch.compare(expected)?;
        let base = branch.published.load_full();
        self.check_schema_change(&base.state, epoch)?;
        self.check_managed_migration(&branch, &base.state, &definition.functional_at_time)?;
        let tenant = expected.branch.tenant;
        let mut batch = self.batch();
        prepared.stage(self, tenant, &mut batch)?;
        if epoch == expected.schema {
            return Ok(base.state.clone());
        }
        let commit = CommitEpoch(
            clock
                .epoch
                .checked_add(1)
                .ok_or_else(|| invalid("commit", "epoch exhausted"))?,
        );
        let state = SemanticSnapshot {
            schema: epoch,
            commit,
            ..base.state.clone()
        };
        self.stage_manifest(&mut batch, &branch.scope, &state)?;
        persist(batch)?;
        self.compiled.insert((tenant, epoch), prepared.compiled);
        branch.published.store(Arc::new(Published {
            state: state.clone(),
            overlay: base.overlay.clone(),
        }));
        clock.epoch = commit.0;
        Ok(state)
    }
    pub(super) fn pinned_version(&self, v: &BranchVersion) -> Result<SemanticSnapshot> {
        let (branch, _) = self.pin(&v.branch, v.head)?;
        if branch.generation()? != v.generation {
            return Err(Error::Fenced);
        }
        let snapshot = manifest::at(&self.history, &branch.scope, &v.branch, v.head)?;
        check_head(v.head, snapshot.commit)?;
        if snapshot.schema != v.schema {
            return Err(invalid("schema", "snapshot schema mismatch"));
        }
        Ok(snapshot)
    }
    pub(super) fn warm_snapshot(&self, hint: &WarmupHint) -> Result<()> {
        let snapshot = self.pinned_version(&hint.view)?;
        let mut remaining = hint.max_bytes;
        for &id in snapshot.segments.iter().take(hint.max_segments) {
            if remaining == 0 {
                break;
            }
            remaining -= self.segments.warm(id, remaining)?;
        }
        Ok(())
    }
}
