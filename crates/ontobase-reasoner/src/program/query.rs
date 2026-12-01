use super::{Program, Triple};
use futures_util::StreamExt;
use ontobase_metamodel::OntologyDefinition;
use ontobase_traits::{
    AuthContext, CatalogControlPlane, CommittedFact, Error, FactKind, FactStream, PosRange, PredId,
    Result, RoaringBitmap, SecurityEvaluator, SpoRange, StorageBackend, ValidInterval,
    authorized_intervals,
};
use std::{
    ops::Bound::Unbounded,
    time::{Duration, Instant},
};

pub use ontobase_traits::L1Query;

#[derive(Debug, Clone, Copy)]
pub struct L1QueryBudget {
    /// Physical index probes, scanned rows, and generated logical matches.
    pub max_work: usize,
    pub max_results: usize,
    /// Memory available for the catalog document, a row-local rewrite and results.
    pub max_bytes: usize,
    /// Checked while scanning, while expanding each candidate, and after plugin I/O.
    pub timeout: Duration,
}

impl Default for L1QueryBudget {
    fn default() -> Self {
        Self {
            max_work: 1_000_000,
            max_results: 100_000,
            max_bytes: 64 << 20,
            timeout: Duration::from_secs(30),
        }
    }
}

/// An authorized business interval of a virtual L1 witness, with its original
/// commit, confidence, namespace, policy tags and taint.
#[derive(Debug, Clone)]
pub struct L1Match {
    pub logical: Triple,
    pub source: CommittedFact,
}

struct Scan<'a> {
    program: &'a Program,
    query: L1Query,
    ctx: &'a AuthContext,
    security: &'a dyn SecurityEvaluator,
    budget: L1QueryBudget,
    started: Instant,
    // Keep the original interval private for the governance slot lookup.
    results: Vec<(L1Match, ValidInterval)>,
}

impl Scan<'_> {
    fn charge(&mut self, n: usize) -> Result<()> {
        if self.started.elapsed() >= self.budget.timeout {
            return Err(Error::Timeout {
                operation: "L1 query",
                timeout: self.budget.timeout,
            });
        }
        self.budget.max_work =
            self.budget
                .max_work
                .checked_sub(n)
                .ok_or_else(|| Error::InvalidInput {
                    field: "L1 scan budget",
                    reason: "work limit exceeded".into(),
                })?;
        Ok(())
    }
    fn reserve(&mut self, size: usize) -> Result<()> {
        self.budget.max_bytes =
            self.budget
                .max_bytes
                .checked_sub(size)
                .ok_or_else(|| Error::InvalidInput {
                    field: "L1 scan budget",
                    reason: "memory limit exceeded".into(),
                })?;
        Ok(())
    }

    async fn read(&mut self, mut stream: FactStream, selected: &RoaringBitmap) -> Result<()> {
        let mut batch = Vec::with_capacity(128);
        while let Some(row) = stream.next().await {
            let row = row?;
            self.charge(1)?;
            if row.fact.handle.tenant != self.ctx.snapshot.branch.tenant {
                return Err(Error::PermissionDenied);
            }
            if row.fact.handle.kind == FactKind::Stated
                && selected.contains(row.fact.predicate.get())
            {
                batch.push(row);
                if batch.len() == 128 {
                    self.project(&batch).await?;
                    batch.clear();
                }
            }
        }
        self.project(&batch).await
    }

    async fn project(&mut self, rows: &[CommittedFact]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let handles: Vec<_> = rows.iter().map(|f| f.fact.handle.clone()).collect();
        let grants = authorized_intervals(self.security, self.ctx, &handles).await?;
        for (row, grants) in rows.iter().zip(grants) {
            if grants.is_empty() {
                continue;
            }
            let physical = Triple {
                subject: row.fact.subject,
                predicate: row.fact.predicate,
                object: row.fact.object,
            };
            if let Some(object) = self.query.object
                && let Some(matches) =
                    self.program
                        .l1
                        .type_match(physical, self.query.predicate, object)
            {
                self.charge(1)?;
                if matches {
                    self.record(Triple { object, ..physical }, row, &grants)?;
                }
                continue;
            }
            let free = self.budget.max_bytes;
            let projected = self.program.try_rewrite(&physical, || {
                self.charge(1)?;
                self.reserve(2 * size_of::<Triple>())
            })?;
            // Keep the transient set reserved while retaining result rows.
            let temporary = free - self.budget.max_bytes;
            for logical in projected {
                self.record(logical, row, &grants)?;
            }
            self.budget.max_bytes += temporary;
        }
        Ok(())
    }

    fn record(
        &mut self,
        logical: Triple,
        row: &CommittedFact,
        grants: &[ValidInterval],
    ) -> Result<()> {
        if logical.predicate == self.query.predicate
            && self.query.subject.is_none_or(|s| logical.subject == s)
            && self.query.object.is_none_or(|o| logical.object == o)
        {
            self.charge(grants.len().saturating_sub(1))?;
            for grant in grants {
                let Some(valid) = row.fact.valid.intersection(*grant) else {
                    continue;
                };
                if self.results.len() == self.budget.max_results {
                    return Err(Error::InvalidInput {
                        field: "L1 scan budget",
                        reason: "result limit exceeded".into(),
                    });
                }
                self.reserve(2 * size_of::<(L1Match, ValidInterval)>())?;
                let mut source = row.clone();
                source.fact.valid = valid;
                self.results
                    .push((L1Match { logical, source }, row.fact.valid));
            }
        }
        Ok(())
    }
}

impl Program {
    /// Execute an L1 pattern against its pinned Stated snapshot. Alternate
    /// proofs remain separate results; a single row yields each match once.
    /// For effective validity under governance, use [`crate::ReasoningSession::query_l1`].
    pub async fn query_l1(
        &self,
        storage: &dyn StorageBackend,
        catalog: &dyn CatalogControlPlane,
        security: &dyn SecurityEvaluator,
        ctx: &AuthContext,
        query: L1Query,
        budget: L1QueryBudget,
    ) -> Result<Vec<L1Match>> {
        Ok(self
            .query_l1_slots(storage, catalog, security, ctx, query, budget)
            .await?
            .into_iter()
            .map(|(witness, _)| witness)
            .collect())
    }
    pub(crate) async fn query_l1_slots(
        &self,
        storage: &dyn StorageBackend,
        catalog: &dyn CatalogControlPlane,
        security: &dyn SecurityEvaluator,
        ctx: &AuthContext,
        query: L1Query,
        budget: L1QueryBudget,
    ) -> Result<Vec<(L1Match, ValidInterval)>> {
        let started = Instant::now();
        let snapshot = &ctx.snapshot;
        let manifest = catalog
            .read_manifest(&snapshot.branch, Some(snapshot.commit))
            .await?;
        if manifest.branch != snapshot.branch
            || manifest.commit > snapshot.commit
            || manifest.schema != self.schema
        {
            return Err(Error::InvalidInput {
                field: "L1 schema",
                reason: "manifest does not match the compiled schema".into(),
            });
        }
        // A global requested epoch can fall between two source commits on
        // this branch. All plugins must see the actual pinned transaction.
        let mut pinned = ctx.clone();
        pinned.snapshot.commit = manifest.commit;
        let snapshot = &pinned.snapshot;
        if snapshot.valid_at.is_none() {
            security
                .historical_grants(&pinned, &[])
                .await?
                .into_rows(0)?;
        }
        let bytes = catalog
            .read_ontology(snapshot.branch.tenant, manifest.schema)
            .await?;
        if started.elapsed() >= budget.timeout {
            return Err(Error::Timeout {
                operation: "L1 query",
                timeout: budget.timeout,
            });
        }
        if bytes
            .as_ref()
            .is_some_and(|raw| raw.len() > budget.max_bytes)
        {
            return Err(Error::InvalidInput {
                field: "L1 scan budget",
                reason: "ontology exceeds memory limit".into(),
            });
        }
        let matches_schema = match bytes {
            None => self.default_ontology,
            Some(bytes) if blake3::hash(&bytes) == self.ontology_hash => true,
            // A catalog may preserve insignificant whitespace in the JSON
            // document. Compare the same canonical form used at compilation.
            Some(bytes) => OntologyDefinition::from_bytes(&bytes)
                .and_then(|model| model.to_bytes())
                .is_ok_and(|canonical| blake3::hash(&canonical) == self.ontology_hash),
        };
        if !matches_schema {
            return Err(Error::InvalidInput {
                field: "L1 schema",
                reason: "ontology revision does not match the pinned tenant".into(),
            });
        }
        storage.check_stated_snapshot(snapshot).await?;
        let identity = RoaringBitmap::from_iter([query.predicate.get()]);
        let sources = self
            .l1
            .registered_sources(query.predicate)
            .unwrap_or(&identity);
        let mut fallback = RoaringBitmap::new();
        let mut scan = Scan {
            program: self,
            ctx: &pinned,
            security,
            query,
            budget,
            started,
            results: Vec::new(),
        };
        for source in sources {
            scan.charge(1)?;
            let predicate = PredId::new(source);
            let range = PosRange {
                kind: FactKind::Stated,
                predicate,
                start: Unbounded,
                end: Unbounded,
            };
            match storage.scan_pos(range, snapshot.clone()).await {
                Ok(stream) => {
                    scan.read(stream, &RoaringBitmap::from_iter([source]))
                        .await?
                }
                Err(Error::PosIndexDisabled { predicate: p }) if p == predicate => {
                    fallback.insert(source);
                }
                Err(e) => return Err(e),
            }
        }
        if !fallback.is_empty() {
            scan.charge(1)?;
            let stream = storage
                .scan_spo(
                    SpoRange {
                        start: Unbounded,
                        end: Unbounded,
                    },
                    snapshot.clone(),
                )
                .await?;
            scan.read(stream, &fallback).await?;
        }
        scan.charge(0)?;
        Ok(scan.results)
    }
}
