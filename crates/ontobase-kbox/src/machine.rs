use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, RwLock, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use futures_util::task::AtomicWaker;
use ontobase_traits::{ActionControl, Bytes, Error, Result};
use wasmtime::{Config, Engine, Instance, Module, ResourceLimiter, Store, Trap, UpdateDeadline};

use crate::{KBoxLimits, SandboxFault};

struct Limits {
    memory: usize,
    table: usize,
}
impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        _: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory || maximum.is_some_and(|m| desired > m) {
            return Err(SandboxFault::Memory.into());
        }
        Ok(true)
    }
    fn table_growing(
        &mut self,
        _: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.table || maximum.is_some_and(|m| desired > m) {
            return Err(SandboxFault::Table.into());
        }
        Ok(true)
    }
    fn memories(&self) -> usize {
        1
    }
    fn tables(&self) -> usize {
        1
    }
    fn instances(&self) -> usize {
        1
    }
}

pub(crate) struct Machine {
    engine: Engine,
    modules: RwLock<BTreeMap<[u8; 32], Module>>,
    limits: KBoxLimits,
    pub calls: AtomicU64,
    // Dropping the final sender wakes and terminates the engine's epoch clock.
    _clock: mpsc::Sender<()>,
    pending: Arc<Mutex<Vec<Weak<Deadline>>>>,
}
struct Deadline {
    control: ActionControl,
    waker: AtomicWaker,
}

impl Machine {
    pub fn new(limits: KBoxLimits) -> Result<Self> {
        if !(16 * 1024..=512 * 1024).contains(&limits.stack_bytes)
            || limits.input_bytes > i32::MAX as usize
            || limits.memory_bytes < 65_536
        {
            return Err(Error::InvalidInput {
                field: "sandbox limits",
                reason: "invalid stack, input or linear memory bound".into(),
            });
        }
        let mut config = Config::new();
        config
            .consume_fuel(true)
            .epoch_interruption(true)
            .wasm_relaxed_simd(false)
            .wasm_simd(false)
            .wasm_multi_memory(false)
            .wasm_memory64(false)
            .memory_init_cow(false)
            .max_wasm_stack(limits.stack_bytes)
            .cranelift_nan_canonicalization(true);
        let engine = Engine::new(&config).map_err(|_| SandboxFault::Engine)?;
        let clock_engine = engine.clone();
        let (send, recv) = mpsc::channel();
        let pending = Arc::new(Mutex::new(Vec::<Weak<Deadline>>::new()));
        let timers = pending.clone();
        std::thread::Builder::new()
            .name("ontobase-kbox-epoch".into())
            .spawn(move || {
                while matches!(
                    recv.recv_timeout(Duration::from_millis(2)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    clock_engine.increment_epoch();
                    let mut expired = Vec::new();
                    if let Ok(mut waiters) = timers.lock() {
                        waiters.retain(|weak| {
                            let Some(waiter) = weak.upgrade() else {
                                return false;
                            };
                            if waiter.control.check().is_err() {
                                expired.push(waiter);
                                false
                            } else {
                                true
                            }
                        });
                    }
                    for waiter in expired {
                        waiter.waker.wake();
                    }
                }
            })
            .map_err(|source| Error::Backend {
                operation: "action epoch clock",
                source: Box::new(source),
            })?;
        Ok(Self {
            engine,
            modules: RwLock::new(BTreeMap::new()),
            limits,
            calls: AtomicU64::new(0),
            _clock: send,
            pending,
        })
    }

    /// Drop a pending read or policy Future when its request expires. Only the
    /// preparation phase races this deadline. The storage commit must report
    /// its own atomic outcome once it has been admitted.
    pub async fn until_ready<T>(
        &self,
        control: &ActionControl,
        future: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let timer = Arc::new(Deadline {
            control: control.clone(),
            waker: AtomicWaker::new(),
        });
        self.pending
            .lock()
            .map_err(|_| SandboxFault::Engine)?
            .push(Arc::downgrade(&timer));
        let mut future = std::pin::pin!(future);
        std::future::poll_fn(|cx| {
            timer.waker.register(cx.waker());
            control.check()?;
            let polled = future.as_mut().poll(cx);
            control.check()?;
            polled
        })
        .await
    }

    /// Trusted deployment path. Requests only look up catalog-pinned digests;
    /// they can never submit modules, native code or serialized compiler artifacts.
    pub fn install(&self, bytes: &[u8]) -> Result<[u8; 32]> {
        if bytes.len() > self.limits.module_bytes {
            return Err(SandboxFault::Module.into());
        }
        let digest = *blake3::hash(bytes).as_bytes();
        {
            let modules = self.modules.read().map_err(|_| SandboxFault::Engine)?;
            if modules.contains_key(&digest) {
                return Ok(digest);
            }
            if modules.len() >= self.limits.modules {
                return Err(SandboxFault::Module.into());
            }
        }
        // Compilation is deployment work. Do not hold the executable registry
        // lock while compiling and block unrelated deadline-bound actions.
        let module = Module::from_binary(&self.engine, bytes).map_err(|_| SandboxFault::Module)?;
        let resources = module.resources_required();
        if module.imports().next().is_some()
            || resources.num_memories != 1
            || resources.num_tables > 1
        {
            return Err(SandboxFault::Abi.into());
        }
        let mut modules = self.modules.write().map_err(|_| SandboxFault::Engine)?;
        if !modules.contains_key(&digest) && modules.len() >= self.limits.modules {
            return Err(SandboxFault::Module.into());
        }
        modules.entry(digest).or_insert(module);
        Ok(digest)
    }

    pub fn execute(
        &self,
        digest: [u8; 32],
        input: &[u8],
        control: &ActionControl,
    ) -> Result<Bytes> {
        control.check()?;
        if input.len() > self.limits.input_bytes {
            return Err(SandboxFault::Input.into());
        }
        let module = self
            .modules
            .read()
            .map_err(|_| SandboxFault::Engine)?
            .get(&digest)
            .cloned()
            .ok_or(SandboxFault::Module)?;
        // Fix each resource at its declared initial size, including an initial
        // zero and start functions. A guest cannot branch on OS-dependent grow.
        let required = module.resources_required();
        let declared = required
            .max_initial_memory_size
            .unwrap_or(0)
            .saturating_mul(65_536);
        let memory = usize::try_from(declared).map_err(|_| SandboxFault::Memory)?;
        if memory > self.limits.memory_bytes {
            return Err(SandboxFault::Memory.into());
        }
        let table = usize::try_from(required.max_initial_table_size.unwrap_or(0))
            .map_err(|_| SandboxFault::Table)?;
        if table > self.limits.table_elements {
            return Err(SandboxFault::Table.into());
        }
        let mut store = Store::new(&self.engine, Limits { memory, table });
        store.limiter(|s| s);
        store
            .set_fuel(self.limits.fuel)
            .map_err(|_| SandboxFault::Engine)?;
        store.set_epoch_deadline(1);
        let interrupt = control.clone();
        store.epoch_deadline_callback(move |_| {
            interrupt.check().map_err(wasmtime::Error::new)?;
            Ok(UpdateDeadline::Continue(1))
        });
        // A module can execute its start function during instantiation.
        self.calls.fetch_add(1, Ordering::Relaxed);
        let instance = Instance::new(&mut store, &module, &[]).map_err(classify)?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or(SandboxFault::Abi)?;
        memory
            .write(&mut store, 0, input)
            .map_err(|_| SandboxFault::Memory)?;
        let func = instance
            .get_typed_func::<i32, i64>(&mut store, "onto_action")
            .map_err(|_| SandboxFault::Abi)?;
        let packed = func
            .call(&mut store, input.len() as i32)
            .map_err(classify)? as u64;
        control.check()?;
        let offset = (packed >> 32) as usize;
        let length = packed as u32 as usize;
        if length > self.limits.output_bytes {
            return Err(SandboxFault::Output.into());
        }
        let end = offset.checked_add(length).ok_or(SandboxFault::Abi)?;
        let output = memory
            .data(&store)
            .get(offset..end)
            .ok_or(SandboxFault::Abi)?;
        Ok(Bytes::copy_from_slice(output))
    }
}

fn classify(error: wasmtime::Error) -> Error {
    if error.is::<Error>() {
        return error
            .downcast::<Error>()
            .unwrap_or_else(|_| SandboxFault::Trap.into());
    }
    if let Some(fault) = error.downcast_ref::<SandboxFault>() {
        return (*fault).into();
    }
    match error.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => SandboxFault::Fuel,
        Some(Trap::StackOverflow) => SandboxFault::Stack,
        Some(Trap::MemoryOutOfBounds) => SandboxFault::Memory,
        Some(Trap::TableOutOfBounds) => SandboxFault::Table,
        _ => SandboxFault::Trap,
    }
    .into()
}
