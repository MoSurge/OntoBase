use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IdError {
    #[error("local sequence {0} exceeds 40 bits")]
    SequenceOverflow(u64),
    #[error("expected node tag {expected:#04x}, found {actual:#04x}")]
    WrongTag { expected: u8, actual: u8 },
    #[error("unknown node tag {0:#04x}")]
    UnknownTag(u8),
}

const SEQUENCE_MASK: u64 = (1 << 40) - 1;

// All three kinds use the same layout. Keeping the tag in the newtype's
// stored u64 makes an in-memory ID the same width as its disk representation.
macro_rules! routed_id {
    ($(#[$attr:meta])* $name:ident, $tag:literal) => {
        $(#[$attr])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(transparent)]
        pub struct $name(u64);

        impl $name {
            pub const TAG: u8 = $tag;

            pub fn new(route_prefix: u16, sequence: u64) -> Result<Self, IdError> {
                if sequence > SEQUENCE_MASK {
                    return Err(IdError::SequenceOverflow(sequence));
                }
                Ok(Self((u64::from(Self::TAG) << 56) | (u64::from(route_prefix) << 40) | sequence))
            }

            pub const fn route_prefix(self) -> u16 {
                (self.0 >> 40) as u16
            }

            pub const fn sequence(self) -> u64 {
                self.0 & SEQUENCE_MASK
            }

            pub const fn to_be_bytes(self) -> [u8; 8] {
                self.0.to_be_bytes()
            }

            pub fn from_be_bytes(bytes: [u8; 8]) -> Result<Self, IdError> {
                if bytes[0] != Self::TAG {
                    return Err(IdError::WrongTag { expected: Self::TAG, actual: bytes[0] });
                }
                Ok(Self(u64::from_be_bytes(bytes)))
            }
        }
    };
}

routed_id!(
    /// Concept or shape, routed by immutable namespace.
    ConceptId,
    0x01
);
routed_id!(
    /// Named entity, routed by immutable tenant, shard or aggregate root.
    EntityId,
    0x02
);
routed_id!(
    /// First-class assertion, routed by its generating partition.
    FactId,
    0x03
);

/// Any node reference that may occupy an assertion's subject or object slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeId {
    Concept(ConceptId),
    Entity(EntityId),
    Fact(FactId),
}

impl NodeId {
    pub const fn to_be_bytes(self) -> [u8; 8] {
        match self {
            Self::Concept(id) => id.to_be_bytes(),
            Self::Entity(id) => id.to_be_bytes(),
            Self::Fact(id) => id.to_be_bytes(),
        }
    }

    pub fn from_be_bytes(bytes: [u8; 8]) -> Result<Self, IdError> {
        match bytes[0] {
            ConceptId::TAG => ConceptId::from_be_bytes(bytes).map(Self::Concept),
            EntityId::TAG => EntityId::from_be_bytes(bytes).map(Self::Entity),
            FactId::TAG => FactId::from_be_bytes(bytes).map(Self::Fact),
            other => Err(IdError::UnknownTag(other)),
        }
    }
}

/// A predicate occupies exactly four bytes in every key family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct PredId(u32);

impl PredId {
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub const fn to_be_bytes(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    pub const fn from_be_bytes(bytes: [u8; 4]) -> Self {
        Self(u32::from_be_bytes(bytes))
    }
}
