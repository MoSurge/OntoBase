use ontobase_cli_sdk::{
    binding::{Binding, Request, W3cRequest, diagnostic},
    mcp::{CallCancel, Caller},
};
use pyo3::{
    exceptions::{PyRuntimeError, PyValueError},
    prelude::*,
};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, RwLock, Weak},
};

#[pyclass(frozen)]
pub struct Cancellation {
    token: CallCancel,
}
#[pymethods]
impl Cancellation {
    #[new]
    fn new() -> Self {
        Self {
            token: Default::default(),
        }
    }
    fn cancel(&self) {
        self.token.cancel();
    }
}
#[pyclass(frozen)]
pub struct Origin {
    caller: Caller,
    owner: Weak<State>,
}
struct State {
    engine: Binding,
    runtime: tokio::runtime::Runtime,
}
#[pyclass(frozen)]
pub struct Database {
    state: RwLock<Option<Arc<State>>>,
}
impl Database {
    fn make_origin(&self, trusted: bool) -> PyResult<Origin> {
        let state = self.state()?;
        Ok(Origin {
            caller: state
                .engine
                .caller(trusted)
                .map_err(|e| PyRuntimeError::new_err(diagnostic(&e).to_string()))?,
            owner: Arc::downgrade(&state),
        })
    }
    fn state(&self) -> PyResult<Arc<State>> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| PyRuntimeError::new_err("OntoBase is closed"))
    }
}
#[pymethods]
impl Database {
    #[new]
    fn new(
        py: Python<'_>,
        path: PathBuf,
        tenant: u16,
        branch: String,
        principal: String,
        namespace: String,
    ) -> PyResult<Self> {
        py.detach(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
            let engine = runtime
                .block_on(Binding::open(&path, tenant, &branch, principal, namespace))
                .map_err(|e| PyRuntimeError::new_err(diagnostic(&e).to_string()))?;
            Ok(Self {
                state: RwLock::new(Some(Arc::new(State { engine, runtime }))),
            })
        })
    }
    fn enable_view_cache(&self, py: Python<'_>) -> PyResult<()> {
        let s = self.state()?;
        py.detach(move || {
            s.runtime
                .block_on(s.engine.enable_view_cache())
                .map_err(|e| PyRuntimeError::new_err(e.to_string()))
        })
    }
    fn external_origin(&self) -> PyResult<Origin> {
        self.make_origin(false)
    }
    fn independent_host_event(&self) -> PyResult<Origin> {
        self.make_origin(true)
    }
    fn install(&self, py: Python<'_>, bytes: Vec<u8>) -> PyResult<String> {
        let s = self.state()?;
        py.detach(move || {
            s.engine
                .install(&bytes)
                .map_err(|e| PyValueError::new_err(diagnostic(&e).to_string()))
        })
    }
    fn execute(
        &self,
        py: Python<'_>,
        message: String,
        origin: &Origin,
        cancel: &Cancellation,
    ) -> PyResult<String> {
        let s = self.state()?;
        if !origin.owner.ptr_eq(&Arc::downgrade(&s)) {
            return Err(PyValueError::new_err("origin belongs to another database"));
        }
        let caller = origin.caller.clone();
        let token = cancel.token.clone();
        py.detach(move || {
            if message.len() > 8 << 20 {
                return Err(PyValueError::new_err("request exceeds 8 MiB"));
            }
            let req: Request =
                serde_json::from_str(&message).map_err(|e| PyValueError::new_err(e.to_string()))?;
            let result = s.runtime.block_on(s.engine.execute(&caller, req, &token));
            Ok(match result {
                Ok(v) => json!({"result":v}),
                Err(v) => json!({"error":v}),
            }
            .to_string())
        })
    }
    fn close(&self, py: Python<'_>) {
        py.detach(|| drop(self.state.write().unwrap_or_else(|e| e.into_inner()).take()))
    }
    #[pyo3(signature = (commit, valid_at, message, document, cancel))]
    fn w3c(
        &self,
        py: Python<'_>,
        commit: u64,
        valid_at: Option<i64>,
        message: String,
        document: &[u8],
        cancel: &Cancellation,
    ) -> PyResult<String> {
        if message.len() > 1 << 20 {
            return Err(PyValueError::new_err("W3C request exceeds byte limit"));
        }
        let s = self.state()?;
        let token = cancel.token.clone();
        py.detach(move || {
            let req: W3cRequest =
                serde_json::from_str(&message).map_err(|e| PyValueError::new_err(e.to_string()))?;
            let result = s.runtime.block_on(
                s.engine
                    .execute_w3c(commit, valid_at, req, document, &token),
            );
            Ok(match result {
                Ok(v) => json!({"result":v}),
                Err(v) => json!({"error":v}),
            }
            .to_string())
        })
    }
}
#[pymodule]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    module.add_class::<Database>()?;
    module.add_class::<Cancellation>()?;
    module.add_class::<Origin>()
}
