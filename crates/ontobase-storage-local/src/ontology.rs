use crate::{LocalStorage, backend, check_value_size, corrupt, invalid, manifest, persist};
use ontobase_metamodel::{
    CompiledOntology, HierarchyBudget, OntologyDefinition,
    validation::{ValidationBudget, ValidationError, validate_batch_with_texts},
};
use ontobase_traits::*;
use std::sync::Arc;

pub(super) struct PreparedOntology {
    pub epoch: SchemaEpoch,
    raw: Vec<u8>,
    tbox: Vec<u8>,
    pub compiled: Arc<CompiledOntology>,
}
impl PreparedOntology {
    pub fn new(definition: &OntologyDefinition) -> Result<Self> {
        let epoch = SchemaEpoch(definition.epoch);
        if epoch.0 == 0 {
            return Err(invalid("schema", "epoch zero is the empty schema"));
        }
        let compiled = definition
            .compile(HierarchyBudget::default())
            .map_err(|e| invalid("ontology", e.to_string()))?;
        let raw = definition
            .to_bytes()
            .map_err(|e| invalid("ontology", e.to_string()))?;
        let tbox = definition
            .immutable_tbox()
            .map_err(|e| invalid("ontology", e.to_string()))?;
        let tbox = manifest::encode_schema(&tbox)?;
        check_value_size("ontology", raw.len())?;
        check_value_size("schema", tbox.len())?;
        Ok(Self {
            epoch,
            raw,
            tbox,
            compiled: Arc::new(compiled),
        })
    }
    /// Caller holds the writer. The same tenant/epoch can only bind one model.
    pub fn stage(
        &self,
        store: &LocalStorage,
        tenant: TenantId,
        batch: &mut crate::Batch,
    ) -> Result<bool> {
        let key = manifest::schema_key(tenant, self.epoch);
        if store
            .schemas
            .contains_key(&key)
            .map_err(|e| backend("read schema", e))?
        {
            if store.ontology_bytes(tenant, self.epoch)?.as_deref() != Some(self.raw.as_slice()) {
                return Err(invalid("ontology", "schema epoch already bound"));
            }
            return Ok(false);
        }
        batch.insert(&store.schemas, key.clone(), self.tbox.as_slice());
        batch.insert(&store.models, key, self.raw.as_slice());
        Ok(true)
    }
}

impl LocalStorage {
    /// Install a six-part definition and its compatibility TBox in the same durable batch.
    pub fn register_ontology(
        &self,
        tenant: TenantId,
        definition: &OntologyDefinition,
    ) -> Result<()> {
        let prepared = PreparedOntology::new(definition)?;
        let _guard = self.writer()?;
        let mut batch = self.batch();
        if prepared.stage(self, tenant, &mut batch)? {
            persist(batch)?;
            self.compiled
                .insert((tenant, prepared.epoch), prepared.compiled);
        }
        Ok(())
    }

    pub(crate) fn ontology_bytes(
        &self,
        tenant: TenantId,
        epoch: SchemaEpoch,
    ) -> Result<Option<Bytes>> {
        self.models
            .get(manifest::schema_key(tenant, epoch))
            .map(|v| v.map(Bytes::from_owner))
            .map_err(|e| backend("read ontology", e))
    }
    pub(crate) fn model(
        &self,
        tenant: TenantId,
        epoch: SchemaEpoch,
    ) -> Result<Option<Arc<CompiledOntology>>> {
        if epoch.0 == 0 {
            return Ok(None);
        }
        if let Some(hit) = self.compiled.get(&(tenant, epoch)) {
            return Ok(Some(hit.value().clone()));
        }
        let Some(raw) = self.ontology_bytes(tenant, epoch)? else {
            return Ok(None);
        };
        let definition =
            OntologyDefinition::from_bytes(&raw).map_err(|e| corrupt(e.to_string()))?;
        if definition.epoch != epoch.0 {
            return Err(corrupt("ontology epoch differs from manifest"));
        }
        let model = definition
            .compile(HierarchyBudget::default())
            .map_err(|e| corrupt(e.to_string()))?;
        Ok(Some(
            self.compiled
                .get_or_insert((tenant, epoch), Arc::new(model))
                .value()
                .clone(),
        ))
    }
    pub(crate) async fn validate_candidate(
        &self,
        state: &SemanticSnapshot,
        writes: &WriteBatch,
        texts: Option<&std::collections::BTreeMap<u64, String>>,
        rdf: bool,
    ) -> Result<()> {
        if writes.changes.is_empty() {
            return Ok(());
        }
        if writes
            .changes
            .iter()
            .any(|change| change.fact.handle.tenant != state.branch.tenant)
        {
            return Err(Error::PermissionDenied);
        }
        let Some(model) = self.model(state.branch.tenant, state.schema)? else {
            return Ok(());
        };
        let view = SnapshotView {
            branch: state.branch.clone(),
            commit: state.commit,
            valid_at: None,
        };
        let validation = if rdf {
            ontobase_metamodel::validation::validate_rdf_members(
                &model,
                self,
                &view,
                writes,
                ValidationBudget::default(),
                texts,
            )
            .await
        } else {
            validate_batch_with_texts(
                &model,
                self,
                &view,
                writes,
                ValidationBudget::default(),
                texts,
            )
            .await
        };
        let violations = validation.map_err(|e| match e {
            ValidationError::Storage(error) => error,
            error => backend("validate candidate graph", error),
        })?;
        if violations.is_empty() {
            Ok(())
        } else {
            Err(Error::ConstraintViolations { violations })
        }
    }
}
