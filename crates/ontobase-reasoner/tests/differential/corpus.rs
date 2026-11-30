use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_reasoner::program::{Atom, Program, Rule, Term, Triple};
use ontobase_traits::*;
use std::collections::BTreeMap;

pub const LINK: u8 = 2;
pub const ANCHOR: u8 = 3;
pub const REACH: u8 = 4;
pub const ALERT: u8 = 5;
pub const TIMES: [i64; 5] = [-2, 0, 2, 4, 6];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Dense,
    Ownership,
}

impl Family {
    pub fn program(self) -> Program {
        let mut schema = OntologyDefinition::new(1, 1);
        for p in 1..=ALERT {
            schema.tbox.predicates.insert(
                u32::from(p),
                Property {
                    name: format!("p{p}"),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
        }
        let atom = |p: u8, s, o| Atom {
            predicate: PredId::new(u32::from(p)),
            subject: Term::Var(s),
            object: Term::Var(o),
        };
        let root = match self {
            Self::Dense => LINK,
            Self::Ownership => ANCHOR,
        };
        let rules = vec![
            Rule {
                id: "root".into(),
                head: atom(REACH, 0, 1),
                body: vec![atom(root, 0, 1)],
            },
            Rule {
                id: "step".into(),
                head: atom(REACH, 0, 2),
                body: vec![atom(REACH, 0, 1), atom(LINK, 1, 2)],
            },
            Rule {
                id: "flag".into(),
                head: atom(ALERT, 0, 1),
                body: vec![atom(REACH, 0, 1)],
            },
        ];
        let compiled = Program::compile(
            &schema.compile(Default::default()).unwrap(),
            rules,
            Default::default(),
        )
        .unwrap();
        assert!(compiled.strata().iter().any(|s| s.recursive));
        assert!(compiled.strata().iter().any(|s| !s.recursive));
        compiled
    }
}

fn node(index: u8) -> NodeId {
    NodeId::Entity(EntityId::new(0, u64::from(index) + 1).unwrap())
}

pub fn triple(s: u8, p: u8, o: u8) -> Triple {
    Triple {
        subject: node(s),
        predicate: PredId::new(u32::from(p)),
        object: EncodedValue::node(node(o)),
    }
}

/// Times are indexes into TIMES; None as a stored end is positive infinity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Slot(pub u8, pub u8, pub u8, pub u8);
pub type Rows = BTreeMap<Slot, Option<u8>>;

impl Slot {
    pub fn record(self, end: Option<u8>) -> FactRecord {
        let Self(s, p, o, start) = self;
        let id = u32::from_be_bytes([s, p, o, start]);
        let t = triple(s, p, o);
        FactRecord {
            handle: FactHandle {
                tenant: TenantId(1),
                id: FactId::new(0, id.into()).unwrap(),
                namespace: "fixture".into(),
                kind: FactKind::Stated,
                trust: TrustTier::UserDirect,
                policy_tags: Default::default(),
            },
            subject: t.subject,
            predicate: t.predicate,
            object: t.object,
            valid: ValidInterval::new(
                TimestampNs(TIMES[usize::from(start)]),
                end.map(|i| TimestampNs(TIMES[usize::from(i)])),
            )
            .unwrap(),
            confidence: Confidence::from_bits(0x3c00).unwrap(),
            props_ref: None,
        }
    }
}

pub fn corpus(family: Family, nodes: u8) -> Rows {
    // The first pair is reserved for explicit alternate-root/last-root checks.
    let mut rows = Rows::from([(Slot(0, LINK, 1, 0), None), (Slot(1, LINK, 0, 0), None)]);
    // Bidirectional cliques are linked into one 5..=17-node SCC in [-2,0).
    // Outside that slice each clique has its own independent cycle witnesses.
    for first in (3..nodes).step_by(3) {
        let last = (first + 3).min(nodes);
        for s in first..last {
            for o in first..last {
                if s != o || last - first == 1 {
                    rows.insert(Slot(s, LINK, o, 0), None);
                }
            }
        }
        if family == Family::Ownership {
            rows.insert(Slot(first, ANCHOR, first, 0), None);
        }
        let next = if last == nodes { 3 } else { last };
        rows.insert(Slot(last - 1, LINK, next, 0), Some(1));
    }
    rows
}

/// The prefix, identical for every trace, proves overlapping/adjacent cyclic
/// supports, shortening, and deletion of the alternative and then final root.
/// The remaining words select an edge, physical interval, and edit category.
pub fn edit(family: Family, nodes: u8, step: usize, word: u32, rows: &mut Rows) -> FactChange {
    let root = if family == Family::Dense {
        LINK
    } else {
        ANCHOR
    };
    // Outer option indicates presence, inner option represents an open end.
    let (slot, next) = match step {
        0 => (Slot(2, root, 0, 0), Some(None)),
        1 => (Slot(2, root, 1, 0), Some(None)),
        2 => (Slot(2, root, 0, 0), None),
        3 => (Slot(2, root, 1, 0), None),
        4 => (Slot(0, LINK, 1, 0), Some(Some(3))),
        5 => (Slot(0, LINK, 1, 2), Some(Some(4))),
        6 => (Slot(0, LINK, 1, 4), Some(None)),
        7 => (Slot(0, LINK, 1, 0), Some(Some(1))),
        8 => (Slot(0, LINK, 1, 2), None),
        _ => {
            let s = ((word >> 4) % u32::from(nodes)) as u8;
            let first = s / 3 * 3;
            let width = (nodes - first).min(3);
            let offset = ((word >> 11) % u32::from(width)) as u8;
            let o = if s >= 3 && word & 15 == 7 {
                // Exercise a chord or bridge between adjacent cliques too.
                3 + (s % (nodes - 3))
            } else {
                first + ((s - first + offset) % width)
            };
            let p = if family == Family::Ownership && word.is_multiple_of(4) {
                ANCHOR
            } else {
                LINK
            };
            let start = ((word >> 16) % 4) as u8;
            let slot = Slot(s, p, o, start);
            let end_code = start + 1 + ((word >> 22) % u32::from(5 - start)) as u8;
            let end = (end_code < 5).then_some(end_code);
            let next = match rows.get(&slot) {
                None => Some(end),
                Some(old) if word & 2 != 0 && *old != end => Some(end),
                Some(_) => None,
            };
            (slot, next)
        }
    };
    let old = rows.get(&slot).copied();
    assert_ne!(old, next, "generated a no-op at step {step}");
    match next {
        Some(end) => {
            rows.insert(slot, end);
            FactChange {
                kind: ChangeKind::Insert,
                fact: slot.record(end),
            }
        }
        None => FactChange {
            kind: ChangeKind::Retract,
            fact: slot.record(rows.remove(&slot).unwrap()),
        },
    }
}

/// SplitMix64, with seed diversification fixed in the release test.
pub fn word(state: &mut u64) -> u32 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) >> 32) as u32
}
