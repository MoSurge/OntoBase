//! Verify the portable v1 inference checkpoint against its ordered source
//! transactions and deterministic allocator. The tables carry the original
//! row bytes so authorization evidence and withdrawn alternatives survive.
use super::{image::*, *};
use ontobase_segment::witness::{read_fact, write_fact};
type Rows<'a> = BTreeMap<(u8, &'a [u8]), &'a [u8]>;
type Triple = (NodeId, PredId, EncodedValue);
type Projections = BTreeMap<CommitEpoch, BTreeMap<FactId, Triple>>;
#[derive(Default)]
struct NetProjection {
    previous: Option<CommitEpoch>,
    active: BTreeMap<(FactId, TimestampNs), FactRecord>,
}
impl NetProjection {
    fn advance(
        &mut self,
        tenant: TenantId,
        epoch: CommitEpoch,
        changes: Vec<FactChange>,
    ) -> Result<Digest> {
        let mut before = Vec::new();
        let mut after = Vec::new();
        for change in changes {
            let f = change.fact;
            let key = (f.handle.id, f.valid.start());
            let prior = self.active.remove(&key);
            match change.kind {
                ChangeKind::Insert => {
                    // The physical index keeps one row per (id,start,epoch).
                    // A shortened interval overwrites its own retraction in
                    // that index. Reconstruct it from the previous snapshot.
                    if let Some(old) = prior {
                        before.push(old);
                    }
                    self.active.insert(key, f.clone());
                    after.push(f);
                }
                ChangeKind::Retract => {
                    let old =
                        prior.ok_or_else(|| corrupt("inferred retraction without live premise"))?;
                    let mut previous = Vec::new();
                    let mut removed = Vec::new();
                    write_fact(&mut previous, tenant, &old, ChangeKind::Retract)?;
                    write_fact(&mut removed, tenant, &f, ChangeKind::Retract)?;
                    if previous != removed {
                        return Err(corrupt("invalid inferred retraction"));
                    }
                    before.push(f);
                }
            }
        }
        let order = |f: &FactRecord| {
            (
                f.subject,
                f.predicate,
                f.object,
                f.valid.start(),
                f.valid.end(),
            )
        };
        before.sort_unstable_by_key(order);
        after.sort_unstable_by_key(order);
        let mut h = blake3::Hasher::new();
        h.update(&[u8::from(self.previous.is_some())]);
        if let Some(e) = self.previous {
            h.update(&e.0.to_be_bytes());
        }
        let mut buffer = Vec::new();
        for (kind, rows) in [(ChangeKind::Retract, before), (ChangeKind::Insert, after)] {
            for f in rows {
                buffer.clear();
                write_fact(&mut buffer, tenant, &f, kind)?;
                h.update(&buffer);
            }
        }
        self.previous = Some(epoch);
        Ok(*h.finalize().as_bytes())
    }
}

struct Replay {
    digest: Digest,
    allocated: u64,
    explicit: BTreeSet<FactId>,
    identities: BTreeMap<FactId, Triple>,
}
impl Replay {
    fn source(&mut self, source: &RdfStatedCommit) {
        let mut h = blake3::Hasher::new();
        source.visit_recovery(&self.digest, |b| {
            h.update(b);
        });
        self.digest = *h.finalize().as_bytes();
        self.explicit.extend(
            source
                .native
                .changes
                .iter()
                .chain(source.members.iter().map(|m| &m.change))
                .map(|c| c.fact.handle.id),
        );
    }
    fn allocate(&mut self, tenant: TenantId, id: FactId, triple: Triple) -> Result<()> {
        if let Some(old) = self.identities.get(&id) {
            return if old == &triple {
                Ok(())
            } else {
                Err(corrupt("inferred identity reused for a different key"))
            };
        }
        loop {
            let sequence = ((1u64 << 40) - 1)
                .checked_sub(self.allocated)
                .ok_or_else(|| corrupt("inferred identity space exhausted"))?;
            let expected =
                FactId::new(tenant.0, sequence).map_err(|_| corrupt("bad inferred identity"))?;
            self.allocated += 1;
            if self.explicit.contains(&expected) {
                continue;
            }
            if id != expected {
                return Err(corrupt("inferred allocator/row identity mismatch"));
            }
            break;
        }
        let mut h = blake3::Hasher::new();
        visit_inferred_allocation_v1(&self.digest, triple.0, triple.1, triple.2, id, |part| {
            h.update(part);
        });
        self.digest = *h.finalize().as_bytes();
        self.identities.insert(id, triple);
        Ok(())
    }
}

fn read_id(b: &[u8]) -> Result<FactId> {
    FactId::from_be_bytes(crate::record::fixed(b)?).map_err(|_| corrupt("invalid proof FactId"))
}
#[derive(Default)]
struct Premises {
    first: BTreeMap<FactId, CommitEpoch>,
    subjects: BTreeMap<(FactId, NodeId), CommitEpoch>,
}
impl Premises {
    fn insert(&mut self, id: FactId, subject: NodeId, e: CommitEpoch) {
        for first in [
            self.first.entry(id).or_insert(e),
            self.subjects.entry((id, subject)).or_insert(e),
        ] {
            *first = (*first).min(e);
        }
    }
}
fn verify_sources(rows: &Rows<'_>, facts: &Premises, epochs: &BTreeSet<CommitEpoch>) -> Result<()> {
    let mut expected = BTreeSet::new();
    let mut reverse = BTreeSet::new();
    for (&(tag, k), &v) in rows {
        match tag {
            ORIGINS => {
                if !matches!(k.len(), 32 | 64) {
                    return Err(corrupt("invalid scoped proof identity"));
                }
                let derived = read_id(&k[..8])?;
                let epoch = CommitEpoch(int(&k[8..16])?);
                let passage = NodeId::from_be_bytes(crate::record::fixed(&k[16..24])?)
                    .map_err(|_| corrupt("invalid passage"))?;
                let body = read_id(&k[24..32])?;
                let (guards, tail) = v.as_chunks::<8>();
                if !epochs.contains(&epoch)
                    || !tail.is_empty()
                    || guards.len() > 1024
                    || (k.len() == 64 && digest(v) != k[32..])
                    || facts.first.get(&derived).is_none_or(|e| *e > epoch)
                    || facts
                        .subjects
                        .get(&(body, passage))
                        .is_none_or(|e| *e > epoch)
                {
                    return Err(corrupt("missing or invalid derivation premise"));
                }
                for guard in guards
                    .iter()
                    .map(|g| read_id(g))
                    .chain(std::iter::once(Ok(body)))
                {
                    let id = guard?;
                    if facts.first.get(&id).is_none_or(|e| *e > epoch) {
                        return Err(corrupt("missing decision evidence"));
                    }
                    if k.len() == 64 {
                        expected.insert((id, epoch, derived));
                    }
                }
            }
            MEMORY_DEPENDENTS => {
                if k.len() != 24 || !v.is_empty() {
                    return Err(corrupt("invalid reverse proof relationship"));
                }
                reverse.insert((
                    read_id(&k[..8])?,
                    CommitEpoch(int(&k[8..16])?),
                    read_id(&k[16..24])?,
                ));
            }
            _ => {}
        }
    }
    if expected != reverse {
        return Err(corrupt("missing or unbound reverse proof relationship"));
    }
    Ok(())
}

pub(super) fn verify(
    rows: &Rows<'_>,
    epochs: &BTreeSet<CommitEpoch>,
    branch: &BranchName,
    rules: Digest,
) -> Result<()> {
    let mut checks = BTreeMap::new();
    let mut inserts = Projections::new();
    let mut net = BTreeMap::<CommitEpoch, Vec<FactChange>>::new();
    let mut projection = NetProjection::default();
    let mut facts = Premises::default();
    for (&(tag, k), &v) in rows {
        if tag != INFERENCE {
            continue;
        }
        match k {
            [b'C', rest @ ..] => {
                let e = CommitEpoch(int(rest)?);
                let cp = v.get(73..).ok_or_else(|| corrupt("truncated checkpoint"))?;
                if cp.len() != 49 || cp[0] != 1 {
                    return Err(Error::Unsupported {
                        operation: "verify portable reasoning recovery version",
                    });
                }
                checks.insert(e, (cp, &v[41..73]));
            }
            [b'I', tail @ ..] if tail.len() == 24 => {
                let e = CommitEpoch(!int(&tail[16..])?);
                let f = read_fact(&mut Cursor(v), branch.tenant)?;
                if f.kind == ChangeKind::Insert {
                    let f = &f.fact;
                    let triple = (f.subject, f.predicate, f.object);
                    let id = f.handle.id;
                    let previous = inserts.entry(e).or_default().insert(id, triple);
                    if previous.is_some_and(|v| v != triple) {
                        return Err(corrupt("ambiguous projected fact identity"));
                    }
                    facts.insert(id, f.subject, e);
                }
                net.entry(e).or_default().push(f);
            }
            _ => {}
        }
    }
    let base = checks.keys().next().copied();
    let last = checks.keys().next_back().copied();
    let mut replay = Replay {
        digest: rules,
        allocated: 0,
        explicit: BTreeSet::new(),
        identities: BTreeMap::new(),
    };
    for &e in epochs {
        let k = e.0.to_be_bytes();
        let history = rows
            .get(&(HISTORY, k.as_slice()))
            .ok_or_else(|| corrupt("missing snapshot for recovery"))?;
        let state = crate::manifest::decode(branch, e, history)?;
        let journal = rows
            .get(&(JOURNAL, k.as_slice()))
            .ok_or_else(|| corrupt("missing recovery journal"))?;
        let mut r = Cursor(journal);
        r.take(1)?;
        let mut changes = Vec::new();
        while !r.0.is_empty() {
            let c = read_fact(&mut r, branch.tenant)?;
            if c.fact.handle.kind == FactKind::Stated {
                if c.kind == ChangeKind::Insert {
                    facts.insert(c.fact.handle.id, c.fact.subject, e);
                }
                changes.push(c);
            }
        }
        let members = rows
            .get(&(RDF_JOURNAL, k.as_slice()))
            .map(|v| crate::rdf::decode_journal(branch.tenant, v))
            .transpose()?
            .unwrap_or_default();
        for member in &members {
            if member.change.kind == ChangeKind::Insert {
                let f = &member.change.fact;
                facts.insert(f.handle.id, f.subject, e);
            }
        }
        if last.is_none_or(|last| e > last) {
            continue;
        }
        replay.source(&RdfStatedCommit {
            native: StatedCommit {
                epoch: e,
                schema: state.schema,
                changes,
            },
            members,
        });
        if let Some(allocations) = inserts.get(&e) {
            // New IDs decrease with each allocation. Repeated slices of the
            // same proof reuse its allocated ID.
            for (&id, &triple) in allocations.iter().rev() {
                replay.allocate(branch.tenant, id, triple)?;
            }
        }
        if let Some(&(cp, delta_digest)) = checks.get(&e) {
            if projection.advance(branch.tenant, e, net.remove(&e).unwrap_or_default())?
                != delta_digest
            {
                return Err(corrupt(
                    "engine checkpoint disagrees with inferred interval delta",
                ));
            }
            if base != Some(CommitEpoch(int(&cp[1..9])?))
                || replay.allocated != int(&cp[9..17])?
                || replay.digest != cp[17..]
            {
                return Err(corrupt(
                    "reasoning checkpoint disagrees with source journal or inferred identities",
                ));
            }
        } else if base.is_some_and(|start| e >= start) {
            return Err(corrupt("missing intermediate reasoning checkpoint"));
        }
    }
    verify_sources(rows, &facts, epochs)
}
