use super::*;
use futures_util::StreamExt;
use std::ops::Bound::{Included, Unbounded};

pub(super) struct Inputs<'a> {
    storage: &'a dyn StorageBackend,
    ctx: &'a AuthContext,
    security: &'a dyn SecurityEvaluator,
    at: TimestampNs,
    base: Rows,
    edits: BTreeMap<Source, FactChange>,
    probes: BTreeMap<Demand, BTreeSet<Triple>>,
}
impl<'a> Inputs<'a> {
    pub(super) fn new(
        storage: &'a dyn StorageBackend,
        ctx: &'a AuthContext,
        security: &'a dyn SecurityEvaluator,
        at: TimestampNs,
    ) -> Self {
        Self {
            storage,
            ctx,
            security,
            at,
            base: Rows::new(),
            edits: BTreeMap::new(),
            probes: BTreeMap::new(),
        }
    }
    fn active(&self, row: &FactRecord) -> bool {
        row.valid.start() <= self.at && row.valid.end().is_none_or(|end| self.at < end)
    }
    async fn readable(&self, row: &FactRecord) -> Result<bool> {
        if row.handle.kind != FactKind::Stated
            || row.handle.tenant != self.ctx.snapshot.branch.tenant
        {
            return Err(Error::PermissionDenied);
        }
        let allowed = self
            .security
            .filter_facts(self.ctx, std::slice::from_ref(&row.handle))
            .await?;
        if allowed.max().is_some_and(|index| index != 0) {
            return Err(Error::PermissionDenied);
        }
        Ok(allowed.contains(0))
    }
    async fn grant(&self, row: &FactRecord) -> Result<()> {
        if self.readable(row).await? {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
    pub(super) async fn prepare(
        &mut self,
        delta: &OverlayDelta,
        limits: &mut Limits,
    ) -> Result<()> {
        // Check the persisted slot as well as the proposed handle. Otherwise
        // replacing a private assertion under a public fabricated handle could
        // turn its presence into a caller-visible difference.
        let mut prior = Rows::new();
        let mut loaded = BTreeSet::new();
        for edit in &delta.changes {
            limits.charge(1, 2 * size_of::<FactChange>() + 192)?;
            self.grant(&edit.fact).await?;
            let key = Source::from(&edit.fact);
            let t = triple(&edit.fact);
            if loaded.insert(t) {
                let mut view = self.ctx.snapshot.clone();
                view.valid_at = None;
                let range = SpoKey {
                    kind: FactKind::Stated,
                    subject: t.subject,
                    predicate: t.predicate,
                    object: t.object,
                };
                let mut rows = self
                    .storage
                    .scan_spo(
                        SpoRange {
                            start: Included(range.clone()),
                            end: Included(range),
                        },
                        view,
                    )
                    .await?;
                while let Some(row) = rows.next().await {
                    limits.charge(1, size_of::<FactRecord>() + 128)?;
                    let row = row?;
                    self.check(&row)?;
                    if triple(&row.fact) != t {
                        return Err(invalid("SPO returned a row outside its bound"));
                    }
                    if self.active(&row.fact) && self.readable(&row.fact).await? {
                        self.base.insert(Source::from(&row.fact), row.fact.clone());
                    }
                    prior.insert(Source::from(&row.fact), row.fact);
                }
            }
            if let Some(old) = prior.get(&key) {
                self.grant(old).await?;
            }
            if edit.kind == ChangeKind::Retract
                && prior.get(&key).map(|r| r.handle.id) != Some(edit.fact.handle.id)
            {
                // A hidden or absent original is indistinguishable to the editor.
                return Err(Error::PermissionDenied);
            }
            match edit.kind {
                ChangeKind::Insert => {
                    prior.insert(key, edit.fact.clone());
                }
                ChangeKind::Retract => {
                    prior.remove(&key);
                }
            }
            self.edits.insert(key, edit.clone());
        }
        Ok(())
    }
    fn check(&self, row: &CommittedFact) -> Result<()> {
        if row.fact.handle.tenant != self.ctx.snapshot.branch.tenant
            || row.fact.handle.kind != FactKind::Stated
            || row.committed_at > self.ctx.snapshot.commit
        {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
    pub(super) fn edited(&self) -> impl Iterator<Item = Triple> + '_ {
        self.edits.values().map(|e| triple(&e.fact))
    }

    pub(super) async fn probe(
        &mut self,
        d: Demand,
        limits: &mut Limits,
    ) -> Result<&BTreeSet<Triple>> {
        if !self.probes.contains_key(&d) {
            limits.charge(1, 160)?;
            let view = self.ctx.snapshot.clone();
            let mut rows = match (d.subject, d.object) {
                (Some(term), object) => {
                    let subject =
                        node(term).ok_or_else(|| invalid("literal in subject position"))?;
                    let first = ConceptId::new(0, 0).map_err(|_| invalid("minimum concept"))?;
                    let key = |object| {
                        Included(SpoKey {
                            kind: FactKind::Stated,
                            subject,
                            predicate: d.predicate,
                            object,
                        })
                    };
                    self.storage.scan_spo(SpoRange{start:key(object.unwrap_or_else(||EncodedValue::node(NodeId::Concept(first)))),end:key(object.unwrap_or_else(||EncodedValue::dict_ref(u64::MAX)))},view).await?
                }
                (None, Some(object)) => {
                    self.storage
                        .scan_osp(
                            OspRange {
                                kind: FactKind::Stated,
                                object,
                                start: Unbounded,
                                end: Unbounded,
                            },
                            view,
                        )
                        .await?
                }
                (None, None) => {
                    return Err(Error::Unsupported {
                        operation: "unbound Magic Sets component",
                    });
                }
            };
            let mut candidates = BTreeSet::new();
            while let Some(row) = rows.next().await {
                limits.charge(1, 0)?;
                let row = row?;
                self.check(&row)?;
                // Hidden values and equality endpoints must not become demand
                // bindings or influence either world's conflict decisions.
                if self.active(&row.fact)
                    && d.matches(triple(&row.fact))
                    && self.readable(&row.fact).await?
                {
                    limits.charge(1, size_of::<FactRecord>() + 192)?;
                    candidates.insert(triple(&row.fact));
                    self.base.insert(Source::from(&row.fact), row.fact);
                }
            }
            for edit in self.edits.values() {
                limits.charge(1, 0)?;
                if edit.kind == ChangeKind::Insert
                    && self.active(&edit.fact)
                    && d.matches(triple(&edit.fact))
                {
                    candidates.insert(triple(&edit.fact));
                }
            }
            self.probes.insert(d, candidates);
        }
        self.probes
            .get(&d)
            .ok_or_else(|| invalid("missing completed demand"))
    }
    pub(super) fn worlds(self, limits: &mut Limits) -> Result<(Rows, Rows)> {
        limits.charge(
            self.base.len(),
            self.base
                .len()
                .saturating_mul(size_of::<FactRecord>() + 192),
        )?;
        let mut after = self.base.clone();
        for (key, e) in self.edits {
            if e.kind == ChangeKind::Insert
                && e.fact.valid.start() <= self.at
                && e.fact.valid.end().is_none_or(|end| self.at < end)
            {
                after.insert(key, e.fact);
            } else {
                after.remove(&key);
            }
        }
        Ok((self.base, after))
    }
}
