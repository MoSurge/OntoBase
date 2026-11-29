use crate::{LocalStorage, backend, check_value_size, corrupt, invalid, manifest, persist};
use ontobase_metamodel::{
    CompiledOntology, HierarchyBudget, OntologyDefinition,
    validation::{ValidationBudget, ValidationError, validate_batch},
};
use ontobase_traits::*;
use std::sync::Arc;

impl LocalStorage {
    /// Install a six-part definition and its compatibility TBox in the same durable batch.
    pub fn register_ontology(
        &self,
        tenant: TenantId,
        definition: &OntologyDefinition,
    ) -> Result<()> {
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
        let _guard = self.writer()?;
        let key = manifest::schema_key(tenant, epoch);
        if self
            .schemas
            .contains_key(&key)
            .map_err(|e| backend("read schema", e))?
        {
            return if self.ontology_bytes(tenant, epoch)?.as_deref() == Some(raw.as_slice()) {
                Ok(())
            } else {
                Err(invalid("ontology", "schema epoch already bound"))
            };
        }
        let mut batch = self.batch();
        batch.insert(&self.schemas, key.clone(), tbox);
        batch.insert(&self.models, key, raw);
        persist(batch)?;
        self.compiled.insert((tenant, epoch), Arc::new(compiled));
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
    fn model(&self, tenant: TenantId, epoch: SchemaEpoch) -> Result<Option<Arc<CompiledOntology>>> {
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
        let violations = validate_batch(&model, self, &view, writes, ValidationBudget::default())
            .await
            .map_err(|e| match e {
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
