use super::{Program, Triple};
use futures_util::StreamExt;
use ontobase_metamodel::OntologyDefinition;
use ontobase_traits::{
    AuthContext, CatalogControlPlane, CommittedFact, EncodedValue, Error, FactKind, FactStream,
    NodeId, PosRange, PredId, Result, RoaringBitmap, SecurityEvaluator, SpoRange, StorageBackend,
};
use std::{
    ops::Bound::Unbounded,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy)]
pub struct L1Query {
    pub subject: Option<NodeId>,
    pub predicate: PredId,
    pub object: Option<EncodedValue>,
}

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

/// One authorized witness for a virtual L1 match, including its original
/// business interval, commit, confidence, namespace, policy tags and taint.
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
    results: Vec<L1Match>,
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
        let allowed = self.security.filter_facts(self.ctx, &handles).await?;
        for i in allowed {
            let row = rows.get(i as usize).ok_or(Error::PermissionDenied)?;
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
                    self.record(Triple { object, ..physical }, row)?;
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
                self.record(logical, row)?;
            }
            self.budget.max_bytes += temporary;
        }
        Ok(())
    }

    fn record(&mut self, logical: Triple, row: &CommittedFact) -> Result<()> {
        if logical.predicate == self.query.predicate
            && self.query.subject.is_none_or(|s| logical.subject == s)
            && self.query.object.is_none_or(|o| logical.object == o)
        {
            if self.results.len() == self.budget.max_results {
                return Err(Error::InvalidInput {
                    field: "L1 scan budget",
                    reason: "result limit exceeded".into(),
                });
            }
            self.reserve(2 * size_of::<L1Match>())?;
            self.results.push(L1Match {
                logical,
                source: row.clone(),
            });
        }
        Ok(())
    }
}

impl Program {
    /// Execute an L1 pattern against its pinned Stated snapshot. Alternate
    /// proofs remain separate results; a single row yields each match once.
    pub async fn query_l1(
        &self,
        storage: &dyn StorageBackend,
        catalog: &dyn CatalogControlPlane,
        security: &dyn SecurityEvaluator,
        ctx: &AuthContext,
        query: L1Query,
        budget: L1QueryBudget,
    ) -> Result<Vec<L1Match>> {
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
