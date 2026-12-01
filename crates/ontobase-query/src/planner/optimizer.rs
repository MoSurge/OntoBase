//! Replacement boundary for egglog. The caller controls the deadline and never
//! joins a compilation on the fast path. One fixed-size rewrite step is the
//! largest amount of in-flight work after expiry.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use egglog::EGraph;
use ontobase_traits::{Error, Result};

use super::{PlannerConfig, Slot, Stop, Template, check_cancel};

// A constructor describes three adjacent mandatory joins in a left-deep
// physical order. The adjacent transpositions generate S3, so no run can add
// more than six constructor e-nodes per window, independently of statistics.
const SCHEMA: &str = "
(datatype JoinOrder (Order3 i64 i64 i64))
(ruleset reorder)
(rewrite (Order3 a b c) (Order3 b a c) :ruleset reorder)
(rewrite (Order3 a b c) (Order3 a c b) :ruleset reorder)";
const WINDOW_NODES: usize = 6;

#[derive(Clone)]
pub(super) struct Best {
    pub order: Vec<u8>,
    pub enodes: usize,
    pub stop: Stop,
}

struct Request {
    template: Template,
    estimates: Vec<u64>,
    deadline: Instant,
    limit: usize,
    cancel: Option<Arc<AtomicBool>>,
    progress: Arc<Mutex<Best>>,
    reply: mpsc::Sender<Result<Best>>,
}

pub(super) struct Optimizer {
    sender: Option<mpsc::SyncSender<Request>>,
    thread: Option<JoinHandle<()>>,
    submissions: AtomicUsize,
}

fn backend(message: impl ToString) -> Error {
    Error::Backend {
        operation: "egglog plan optimizer",
        source: std::io::Error::other(message.to_string()).into(),
    }
}

impl Optimizer {
    pub(super) fn new() -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Request>(1);
        let (ready, booted) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("ontobase-egglog".into())
            .spawn(move || {
                let mut schema = EGraph::default().with_num_threads(1);
                let init = schema
                    .parse_and_run_program(None, SCHEMA)
                    .map(|_| ())
                    .map_err(backend);
                let ok = init.is_ok();
                if ready.send(init).is_err() || !ok {
                    return;
                }
                while let Ok(request) = receiver.recv() {
                    let _ = request.reply.send(search(&schema, &request));
                }
            })
            .map_err(backend)?;
        booted.recv().map_err(backend)??;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
            submissions: AtomicUsize::new(0),
        })
    }

    pub(super) fn submissions(&self) -> usize {
        self.submissions.load(Ordering::Relaxed)
    }

    pub(super) fn compile(
        &self,
        template: &Template,
        estimates: &[u64],
        config: PlannerConfig,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<Best> {
        let deadline = Instant::now() + config.timeout;
        let mut fallback = Best {
            order: (0..template.patterns.len() as u8).collect(),
            enodes: 0,
            stop: Stop::Deadline,
        };
        if config.max_enodes < WINDOW_NODES {
            fallback.stop = Stop::NodeLimit;
            return Ok(fallback);
        }
        if Instant::now() >= deadline {
            return Ok(fallback);
        }
        let progress = Arc::new(Mutex::new(fallback.clone()));
        let (reply, result) = mpsc::channel();
        let request = Request {
            template: template.clone(),
            estimates: estimates.to_vec(),
            deadline,
            limit: config.max_enodes,
            cancel: cancel.cloned(),
            progress: progress.clone(),
            reply,
        };
        let sender = self
            .sender
            .as_ref()
            .ok_or_else(|| backend("worker closed"))?;
        match sender.try_send(request) {
            Ok(()) => {
                self.submissions.fetch_add(1, Ordering::Relaxed);
            }
            Err(mpsc::TrySendError::Full(_)) => {
                fallback.stop = Stop::Busy;
                return Ok(fallback);
            }
            Err(mpsc::TrySendError::Disconnected(_)) => return Err(backend("worker disconnected")),
        }
        match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(best) => best,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(latest) = progress.try_lock() {
                    fallback = latest.clone();
                }
                Ok(fallback)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(backend("worker disconnected")),
        }
    }
}

impl Drop for Optimizer {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn search(schema: &EGraph, request: &Request) -> Result<Best> {
    check_cancel(request.cancel.as_ref())?;
    let mut best = request
        .progress
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if Instant::now() >= request.deadline {
        return Ok(best);
    }
    let costs: Vec<_> = (0..best.order.len())
        .map(|i| {
            let rows = request.estimates.get(i).copied().unwrap_or(1024);
            (1.0 + rows as f64).log2()
        })
        .collect();
    let mut min_cost = cost(&request.template, &best.order, &costs);
    loop {
        let mut improved = false;
        for start in 0..best.order.len() - 2 {
            check_cancel(request.cancel.as_ref())?;
            if Instant::now() >= request.deadline {
                return Ok(best);
            }
            if request.limit - best.enodes < WINDOW_NODES {
                best.stop = Stop::NodeLimit;
                return Ok(best);
            }
            let mut graph = schema.clone();
            let [a, b, c] = [
                best.order[start],
                best.order[start + 1],
                best.order[start + 2],
            ];
            let seed = format!("(Order3 {a} {b} {c})");
            graph.parse_and_run_program(None, &seed).map_err(backend)?;
            let before = best.enodes;
            for _ in 0..3 {
                check_cancel(request.cancel.as_ref())?;
                best.enodes = before + graph.get_size("Order3");
                if Instant::now() >= request.deadline {
                    return Ok(best);
                }
                graph.step_rules("reorder").map_err(backend)?;
                let mut alternative = best.order.clone();
                graph
                    .constructor_enodes("Order3", |node| {
                        for (slot, value) in
                            alternative[start..start + 3].iter_mut().zip(node.children)
                        {
                            // Order3 only permutes the three u8 atom IDs supplied above.
                            *slot = graph.value_to_base::<i64>(*value) as u8;
                        }
                        let estimate = cost(&request.template, &alternative, &costs);
                        if estimate < min_cost || (estimate == min_cost && alternative < best.order)
                        {
                            min_cost = estimate;
                            best.order.clone_from(&alternative);
                            improved = true;
                        }
                    })
                    .map_err(backend)?;
                best.enodes = before + graph.get_size("Order3");
                *request.progress.lock().unwrap_or_else(|e| e.into_inner()) = best.clone();
                if best.enodes - before == WINDOW_NODES {
                    break;
                }
            }
        }
        if !improved || best.order.len() == 3 {
            best.stop = Stop::Saturated;
            return Ok(best);
        }
    }
}

// Score prefix cardinalities in log space. Early selectivity, constants and
// joins sharing bound variables reduce intermediate work. All alternatives
// remain executable independently of the quality of these estimates.
fn cost(template: &Template, order: &[u8], costs: &[f64]) -> f64 {
    let mut bound = [false; 256];
    let mut prefix = 0.0;
    let mut work = 0.0;
    for &id in order {
        let p = template.patterns[usize::from(id)];
        let mut probes = 0;
        for slot in [p.subject, p.object] {
            match slot {
                Slot::Var(i) => {
                    let seen = &mut bound[usize::from(i)];
                    probes += u32::from(*seen);
                    *seen = true;
                }
                _ => probes += 1,
            }
        }
        prefix += costs[usize::from(id)] / f64::from(1 + probes * 4);
        work += prefix;
    }
    work
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::Pattern;
    use ontobase_traits::PredId;
    use std::time::Duration;

    #[test]
    fn extracts_only_real_egraph_alternatives_and_bounds_generated_nodes() {
        let mut schema = EGraph::default().with_num_threads(1);
        schema.parse_and_run_program(None, SCHEMA).unwrap();
        let template = Template::new(
            (0..4)
                .map(|i| Pattern {
                    subject: Slot::Var(2 * i),
                    predicate: PredId::new(i.into()),
                    object: Slot::Var(2 * i + 1),
                })
                .collect(),
        )
        .unwrap();
        let progress = Arc::new(Mutex::new(Best {
            order: vec![0, 1, 2, 3],
            stop: Stop::Deadline,
            enodes: 0,
        }));
        let mut request = Request {
            template,
            estimates: vec![1000, 100, 10, 1],
            deadline: Instant::now() + Duration::from_secs(30),
            limit: WINDOW_NODES,
            cancel: None,
            progress,
            reply: mpsc::channel().0,
        };
        let limited = search(&schema, &request).unwrap();
        assert_eq!(limited.enodes, WINDOW_NODES);
        assert_eq!(limited.order, [2, 1, 0, 3]);
        assert_eq!(limited.stop, Stop::NodeLimit);
        request.limit = 10_000;
        let complete = search(&schema, &request).unwrap();
        assert_eq!(complete.order, [3, 2, 1, 0]);
        assert_eq!(complete.stop, Stop::Saturated);
        assert!(complete.enodes <= request.limit);
        request.cancel = Some(Arc::new(AtomicBool::new(true)));
        assert!(search(&schema, &request).is_err());
    }
}
