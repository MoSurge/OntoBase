//! A serialized inference worker and an independent deadline service per session.
//! A pending watermark wait never occupies the inference worker or its caller's executor.
use std::{
    future::poll_fn,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    task::{Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use ontobase_traits::{CommitEpoch, Error, Result};

fn unavailable(reason: &str) -> Error {
    Error::Backend {
        operation: "reasoning worker",
        source: std::io::Error::other(reason.to_owned()).into(),
    }
}

#[derive(Default)]
struct Slot<T> {
    result: Option<Result<T>>,
    waker: Option<Waker>,
}

struct Reply<T>(Arc<Mutex<Slot<T>>>);

impl<T> Reply<T> {
    fn complete(&self, result: Result<T>) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.result = Some(result);
        let waker = slot.waker.take();
        drop(slot);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

struct Sender<T>(Option<Reply<T>>);
impl<T> Sender<T> {
    fn send(mut self, result: Result<T>) {
        if let Some(reply) = self.0.take() {
            reply.complete(result);
        }
    }
}
impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        if let Some(reply) = self.0.take() {
            reply.complete(Err(unavailable("session closed")));
        }
    }
}

async fn request<T>(dispatch: impl FnOnce(Sender<T>) -> Result<()>) -> Result<T> {
    let slot = Arc::new(Mutex::new(Slot {
        result: None,
        waker: None,
    }));
    dispatch(Sender(Some(Reply(slot.clone()))))?;
    poll_fn(|cx| {
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(result) = slot.result.take() {
            Poll::Ready(result)
        } else {
            slot.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    })
    .await
}

type Job<S> = Box<dyn FnOnce(&mut S) + Send>;
pub(crate) struct Worker<S> {
    sender: Option<mpsc::SyncSender<Job<S>>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl<S: Send + 'static> Worker<S> {
    pub fn new(mut state: S) -> Result<Self> {
        let (sender, jobs) = mpsc::sync_channel::<Job<S>>(64);
        let thread = thread::Builder::new()
            .name("ontobase-reasoner".into())
            .spawn(move || {
                for job in jobs {
                    job(&mut state);
                }
            })
            .map_err(|e| unavailable(&e.to_string()))?;
        Ok(Self {
            sender: Some(sender),
            thread: Some(thread),
        })
    }

    pub async fn call<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut S) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let sender = self
            .sender
            .as_ref()
            .ok_or_else(|| unavailable("session closed"))?;
        request(|reply| {
            sender
                .try_send(Box::new(move |s| reply.send(job(s))))
                .map_err(|e| unavailable(&e.to_string()))
        })
        .await
    }
}

impl<S> Drop for Worker<S> {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.thread.take()
            && worker.thread().id() != thread::current().id()
        {
            let _ = worker.join();
        }
    }
}

struct Watch {
    epoch: Option<CommitEpoch>,
    cancelled: Option<Arc<AtomicBool>>,
    deadline: Instant,
    timeout: Duration,
    reply: Sender<CommitEpoch>,
}
enum Event {
    Wait(Watch),
    Prune,
    Publish(CommitEpoch, CommitEpoch),
}

#[derive(Clone)]
pub(crate) struct Watermarks(mpsc::SyncSender<Event>);
impl Watermarks {
    pub fn new(initial: Option<(CommitEpoch, CommitEpoch)>) -> Result<Self> {
        let (sender, events) = mpsc::sync_channel(128);
        thread::Builder::new()
            .name("ontobase-entailed".into())
            .spawn(move || watch_epochs(events, initial))
            .map_err(|e| unavailable(&e.to_string()))?;
        Ok(Self(sender))
    }
    pub fn published(&self, first: CommitEpoch, latest: CommitEpoch) {
        let _ = self.0.send(Event::Publish(first, latest));
    }
    /// Interrupt remote reads as well as CPU work. Dropping the caller's future
    /// immediately drops its overlay and wakes the deadline thread to remove the watch.
    pub async fn deadline(&self, timeout: Duration) -> Result<CommitEpoch> {
        struct Cancel<'a> {
            events: &'a mpsc::SyncSender<Event>,
            flag: Arc<AtomicBool>,
        }
        impl Drop for Cancel<'_> {
            fn drop(&mut self) {
                self.flag.store(true, Ordering::Release);
                let _ = self.events.try_send(Event::Prune);
            }
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| unavailable("deadline overflow"))?;
        let cancel = Cancel {
            events: &self.0,
            flag: Arc::new(AtomicBool::new(false)),
        };
        request(|reply| {
            self.0
                .try_send(Event::Wait(Watch {
                    epoch: None,
                    cancelled: Some(cancel.flag.clone()),
                    deadline,
                    timeout,
                    reply,
                }))
                .map_err(|e| unavailable(&e.to_string()))
        })
        .await
    }
    pub async fn wait(&self, epoch: CommitEpoch, timeout: Duration) -> Result<CommitEpoch> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| unavailable("wait deadline overflow"))?;
        request(|reply| {
            self.0
                .try_send(Event::Wait(Watch {
                    epoch: Some(epoch),
                    cancelled: None,
                    deadline,
                    timeout,
                    reply,
                }))
                .map_err(|e| unavailable(&e.to_string()))
        })
        .await
    }
}

fn watch_epochs(events: mpsc::Receiver<Event>, mut range: Option<(CommitEpoch, CommitEpoch)>) {
    let mut waiting: Vec<Watch> = Vec::new();
    loop {
        let now = Instant::now();
        let mut i = 0;
        while i < waiting.len() {
            let w = &waiting[i];
            if w.cancelled
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                waiting.swap_remove(i);
                continue;
            }
            let result = match (range, w.epoch) {
                (Some((first, last)), Some(epoch)) if epoch < first => {
                    Some(Err(Error::NotEntailed {
                        requested: epoch,
                        available: Some(last),
                    }))
                }
                (Some((_, last)), Some(epoch)) if epoch <= last => Some(Ok(last)),
                _ if now >= w.deadline => Some(Err(Error::Timeout {
                    operation: if w.epoch.is_some() {
                        "wait_entailed"
                    } else {
                        "what_if"
                    },
                    timeout: w.timeout,
                })),
                _ => None,
            };
            if let Some(result) = result {
                waiting.swap_remove(i).reply.send(result);
            } else {
                i += 1;
            }
        }
        let event = if let Some(next) = waiting.iter().map(|w| w.deadline).min() {
            match events.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(e) => Some(e),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        } else {
            events.recv().ok()
        };
        match event {
            Some(Event::Prune) => {}
            Some(Event::Wait(w)) if waiting.len() >= 128 => {
                w.reply.send(Err(unavailable("too many watermark waiters")))
            }
            Some(Event::Wait(w)) => waiting.push(w),
            Some(Event::Publish(first, last)) => range = Some((first, last)),
            None => return,
        }
    }
}
