use crate::{FactHandle, FactRecord, TrustTier};

/// A member's original assertion and one authorized equality path from the
/// requested identity to that member, evaluated at the caller's valid time.
/// A direct assertion has an empty path. Taint includes every edge on the path.
#[derive(Clone, Debug)]
pub struct AliasFact {
    pub fact: FactRecord,
    pub path: Vec<FactHandle>,
    pub trust: TrustTier,
}
