//! Predicate and object preimages for subject-unbound L1 rewrites.
use super::Triple;
use ontobase_traits::{EncodedValue, PredId};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(crate) struct PredicateRows<K>(BTreeMap<PredId, BTreeMap<EncodedValue, BTreeSet<K>>>);

impl<K> Default for PredicateRows<K> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<K: Ord> PredicateRows<K> {
    pub(crate) fn insert(&mut self, triple: Triple, key: K) {
        self.0
            .entry(triple.predicate)
            .or_default()
            .entry(triple.object)
            .or_default()
            .insert(key);
    }

    pub(crate) fn remove(&mut self, triple: Triple, key: &K) {
        if let Some(objects) = self.0.get_mut(&triple.predicate) {
            if let Some(rows) = objects.get_mut(&triple.object) {
                rows.remove(key);
                if rows.is_empty() {
                    objects.remove(&triple.object);
                }
            }
            if objects.is_empty() {
                self.0.remove(&triple.predicate);
            }
        }
    }

    pub(crate) fn objects(
        &self,
        predicate: PredId,
    ) -> Option<&BTreeMap<EncodedValue, BTreeSet<K>>> {
        self.0.get(&predicate)
    }
}
