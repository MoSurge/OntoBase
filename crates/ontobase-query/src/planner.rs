//! Prepared inner-join templates. Only query structure is shared across executions.
mod optimizer;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use ontobase_traits::{BranchName, EncodedValue, Error, NodeId, PredId, Result, SchemaEpoch};

use crate::join::{Atom, Term};
use optimizer::Optimizer;

pub const MAX_ATOMS: usize = 64;
pub const MAX_ENODES: usize = 10_000;
pub const MAX_COMPILE_TIME: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlanScope {
    pub branch: BranchName,
    pub schema: SchemaEpoch,
    pub rules: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    Var(u8),
    Param(u8),
    Const(EncodedValue),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pattern {
    pub subject: Slot,
    pub predicate: PredId,
    pub object: Slot,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Template {
    patterns: Arc<[Pattern]>,
    arity: usize,
}

impl Template {
    pub fn new(patterns: Vec<Pattern>) -> Result<Self> {
        if !(1..=MAX_ATOMS).contains(&patterns.len()) {
            return Err(invalid("patterns", "expected 1 to 64 inner-join atoms"));
        }
        let mut arity = 0;
        for p in &patterns {
            if let Slot::Const(value) = p.subject {
                check_subject(value)?;
            }
            for slot in [p.subject, p.object] {
                if let Slot::Param(index) = slot {
                    arity = arity.max(usize::from(index) + 1);
                }
            }
        }
        Ok(Self {
            patterns: patterns.into(),
            arity,
        })
    }

    pub fn patterns(&self) -> &[Pattern] {
        &self.patterns
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Oltp,
    Olap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Deterministic,
    Saturated,
    NodeLimit,
    Deadline,
    Busy,
}

#[derive(Debug, thiserror::Error)]
#[error("query preparation cancelled")]
pub struct PlanningCancelled;

fn check_cancel(cancel: Option<&Arc<AtomicBool>>) -> Result<()> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(Error::Backend {
            operation: "prepare query",
            source: Box::new(PlanningCancelled),
        });
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PreparedPlan {
    plan: Arc<Plan>,
    pub cache_hit: bool,
}

#[derive(Debug)]
struct Plan {
    scope: PlanScope,
    template: Template,
    order: Box<[u8]>,
    stop: Stop,
    enodes: usize,
}

impl PreparedPlan {
    pub fn scope(&self) -> &PlanScope {
        &self.plan.scope
    }
    pub fn order(&self) -> &[u8] {
        &self.plan.order
    }
    pub fn route(&self) -> Route {
        if self.plan.stop == Stop::Deterministic {
            Route::Oltp
        } else {
            Route::Olap
        }
    }
    pub fn stop(&self) -> Stop {
        self.plan.stop
    }
    /// Number of constructor e-nodes generated in completed optimizer iterations.
    pub fn enodes(&self) -> usize {
        self.plan.enodes
    }

    /// Bind without retaining parameter values. The atom ID continues to identify
    /// the original evidence slot even when the physical join order changes.
    pub fn bind(&self, parameters: &[EncodedValue]) -> Result<Vec<Atom>> {
        if parameters.len() != self.plan.template.arity {
            return Err(invalid(
                "parameters",
                "parameter count does not match template",
            ));
        }
        let bind = |slot| match slot {
            Slot::Const(value) => Term::Const(value),
            Slot::Param(i) => Term::Const(parameters[usize::from(i)]),
            Slot::Var(i) => Term::Var(i),
        };
        self.order()
            .iter()
            .map(|&id| {
                let p = self.plan.template.patterns[usize::from(id)];
                let subject = bind(p.subject);
                if let Term::Const(value) = subject {
                    check_subject(value)?;
                }
                Ok(Atom {
                    id,
                    subject,
                    predicate: p.predicate,
                    object: bind(p.object),
                })
            })
            .collect()
    }
}

fn check_subject(value: EncodedValue) -> Result<()> {
    if value
        .as_bytes()
        .try_into()
        .ok()
        .and_then(|bytes| NodeId::from_be_bytes(bytes).ok())
        .is_none()
    {
        return Err(invalid("subject", "expected a node reference"));
    }
    Ok(())
}

fn invalid(field: &'static str, reason: &'static str) -> Error {
    Error::InvalidInput {
        field,
        reason: reason.into(),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PlannerConfig {
    pub cache_capacity: usize,
    pub max_enodes: usize,
    pub timeout: Duration,
}

impl Default for PlannerConfig {
    fn default() -> Self {
        Self {
            cache_capacity: 512,
            max_enodes: MAX_ENODES,
            timeout: MAX_COMPILE_TIME,
        }
    }
}

type Key = (PlanScope, Template);

#[derive(Default)]
struct Cache {
    plans: HashMap<PlanScope, HashMap<Template, Arc<Plan>>>,
    fifo: VecDeque<Key>,
}

impl Cache {
    fn get(&self, scope: &PlanScope, template: &Template) -> Option<PreparedPlan> {
        self.plans
            .get(scope)?
            .get(template)
            .map(|plan| PreparedPlan {
                plan: plan.clone(),
                cache_hit: true,
            })
    }

    fn insert(&mut self, plan: &Arc<Plan>, capacity: usize) {
        if capacity == 0 {
            return;
        }
        if self.fifo.len() == capacity
            && let Some((scope, template)) = self.fifo.pop_front()
            && let Some(templates) = self.plans.get_mut(&scope)
        {
            templates.remove(&template);
            if templates.is_empty() {
                self.plans.remove(&scope);
            }
        }
        self.fifo
            .push_back((plan.scope.clone(), plan.template.clone()));
        self.plans
            .entry(plan.scope.clone())
            .or_default()
            .insert(plan.template.clone(), plan.clone());
    }
}

pub struct Planner {
    config: PlannerConfig,
    fast: RwLock<Cache>,
    optimizer: Optimizer,
}

impl Planner {
    pub fn new(config: PlannerConfig) -> Result<Self> {
        if config.max_enodes > MAX_ENODES || config.timeout > MAX_COMPILE_TIME {
            return Err(invalid("planner budget", "exceeds 10,000 e-nodes or 5 ms"));
        }
        Ok(Self {
            config,
            fast: RwLock::default(),
            optimizer: Optimizer::new()?,
        })
    }

    /// Optional per-atom estimates must be safe to disclose to this caller.
    /// Costs never prune answers and OLAP orders are never shared across callers.
    pub fn prepare(
        &self,
        scope: &PlanScope,
        template: &Template,
        estimates: &[u64],
    ) -> Result<PreparedPlan> {
        self.prepare_with_cancel(scope, template, estimates, None)
    }

    /// When supplied, a set flag interrupts the current compilation. An expired
    /// or cancelled queued request is discarded before instantiating an e-graph.
    pub fn prepare_with_cancel(
        &self,
        scope: &PlanScope,
        template: &Template,
        estimates: &[u64],
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<PreparedPlan> {
        check_cancel(cancel)?;
        let len = template.patterns.len();
        if !estimates.is_empty() && estimates.len() != len {
            return Err(invalid(
                "cardinality estimates",
                "expected zero estimates or one per atom",
            ));
        }
        if len <= 2 {
            if let Some(hit) = self
                .fast
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(scope, template)
            {
                return Ok(hit);
            }
            let mut order: Vec<_> = (0..len as u8).collect();
            // Already-bound endpoints first, then textual order. Preserve repeated
            // atoms: each has its own evidence column and contributes multiplicity.
            order.sort_by_key(|&i| {
                let p = template.patterns[usize::from(i)];
                u8::from(matches!(p.subject, Slot::Var(_)))
                    + u8::from(matches!(p.object, Slot::Var(_)))
            });
            let plan = Arc::new(Plan {
                scope: scope.clone(),
                template: template.clone(),
                order: order.into(),
                stop: Stop::Deterministic,
                enodes: 0,
            });
            let mut cache = self.fast.write().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = cache.get(scope, template) {
                return Ok(hit);
            }
            cache.insert(&plan, self.config.cache_capacity);
            return Ok(PreparedPlan {
                plan,
                cache_hit: false,
            });
        }
        let best = self
            .optimizer
            .compile(template, estimates, self.config, cancel)?;
        check_cancel(cancel)?;
        Ok(PreparedPlan {
            plan: Arc::new(Plan {
                scope: scope.clone(),
                template: template.clone(),
                order: best.order.into(),
                stop: best.stop,
                enodes: best.enodes,
            }),
            cache_hit: false,
        })
    }

    /// Requests accepted by the dedicated optimizer, including requests that exhausted a budget.
    pub fn optimizer_submissions(&self) -> usize {
        self.optimizer.submissions()
    }
}
