//! Named-field and dynamic dispatch signatures used by an external composer.
#![forbid(unsafe_code)]

use ontobase_runtime::{OntoBase, OntoBaseBuilder};
use ontobase_traits::*;
use std::sync::Arc;

type Compose = fn(
    Arc<dyn StorageBackend>,
    Arc<dyn CatalogControlPlane>,
    Arc<dyn ReasoningScheduler>,
    Arc<dyn SecurityEvaluator>,
    Arc<dyn ActionRuntime>,
    Arc<dyn FederationProvider>,
) -> OntoBase;

#[test]
fn build_and_inject_six_thread_safe_plugins() {
    fn thread_safe<T: Send + Sync>() {}
    thread_safe::<OntoBaseBuilder>();
    thread_safe::<OntoBase>();
    let _: Compose = |storage, catalog, reasoner, security, action_runtime, federation| {
        OntoBaseBuilder {
            storage,
            catalog,
            reasoner,
            security,
            action_runtime,
            federation,
        }
        .build()
    };
    println!("builder_required_named_fields=6 builder_and_instance_Send_Sync=2");
}
