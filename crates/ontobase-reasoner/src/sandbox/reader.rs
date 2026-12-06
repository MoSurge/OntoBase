use super::*;
use futures_util::StreamExt;
use std::ops::Bound::{Included, Unbounded};

pub(super) struct Inputs<'a> {
    storage: &'a dyn StorageBackend,
    ctx: &'a AuthContext,
    security: &'a dyn SecurityEvaluator,
    at: TimestampNs,
    base: Rows,
    edits: BTreeMap<(Triple, i64), FactChange>,
    native: BTreeMap<(Triple, i64), Source>,
    terms: BTreeMap<Source, Bytes>,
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
            native: BTreeMap::new(),
            terms: BTreeMap::new(),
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
    async fn member_terms(&self, row: &FactRecord) -> Result<Option<Bytes>> {
        let mut view = self.ctx.snapshot.clone();
        view.valid_at = None;
        match self.storage.rdf_members(&view, &[row.handle.id]).await {
            Ok(members) => match members.as_slice() {
                [Some(m)]
                    if m.change.kind == ChangeKind::Insert
                        && Source::from(&m.change.fact) == Source::from(row)
                        && m.change.fact.handle == row.handle =>
                {
                    Ok(Some(m.terms.clone()))
                }
                [None] => Ok(None),
                _ => Err(invalid("RDF lookup disagrees with the scanned source")),
            },
            Err(Error::Unsupported {
                operation: "RDF member lookup",
            }) => Ok(None),
            Err(error) => Err(error),
        }
    }
    fn retain(&mut self, row: FactRecord, terms: Option<Bytes>, limits: &mut Limits) -> Result<()> {
        let source = Source::from(&row);
        if let Some(terms) = terms {
            limits.charge(1, terms.len())?;
            self.terms.insert(source, terms);
        } else {
            self.native.insert((source.triple, source.start), source);
        }
        self.base.insert(source, row);
        Ok(())
    }
    pub(super) async fn prepare(
        &mut self,
        delta: &OverlayDelta,
        limits: &mut Limits,
    ) -> Result<()> {
        // Check the persisted slot as well as the proposed handle. Otherwise
        // replacing a private assertion under a public fabricated handle could
        // turn its presence into a caller-visible difference.
        let mut prior = BTreeMap::new();
        let mut loaded = BTreeSet::new();
        for edit in &delta.changes {
            limits.charge(1, 2 * size_of::<FactChange>() + 192)?;
            self.grant(&edit.fact).await?;
            let t = triple(&edit.fact);
            let key = (t, edit.fact.valid.start().0);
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
                    let terms = self.member_terms(&row.fact).await?;
                    if terms.is_none() {
                        prior.insert((t, row.fact.valid.start().0), row.fact.clone());
                    }
                    if self.active(&row.fact) && self.readable(&row.fact).await? {
                        self.retain(row.fact, terms, limits)?;
                    }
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
                    let terms = self.member_terms(&row.fact).await?;
                    self.retain(row.fact, terms, limits)?;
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
    pub(super) fn worlds(
        self,
        limits: &mut Limits,
    ) -> Result<(Rows, Rows, BTreeMap<Source, Bytes>)> {
        limits.charge(
            self.base.len(),
            self.base
                .len()
                .saturating_mul(size_of::<FactRecord>() + 192),
        )?;
        let mut after = self.base.clone();
        for (key, e) in self.edits {
            if let Some(old) = self.native.get(&key) {
                after.remove(old);
            }
            if e.kind == ChangeKind::Insert
                && e.fact.valid.start() <= self.at
                && e.fact.valid.end().is_none_or(|end| self.at < end)
            {
                let source = Source::from(&e.fact);
                if self.terms.contains_key(&source) {
                    return Err(Error::PermissionDenied);
                }
                after.insert(source, e.fact);
            }
        }
        Ok((self.base, after, self.terms))
    }
}
