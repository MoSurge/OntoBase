use ontobase_id::EntityId;
use ontobase_metamodel::{Datatype, OntologyDefinition, Property};
use ontobase_reasoner::program::{Atom, Program, Rule, Term, Triple};
use ontobase_traits::*;
use std::sync::Arc;

pub const NODES: usize = 4;
pub const TIMES: [i64; 2] = [1, 3];
const MARKER: usize = 100;
const NAMESPACE: &str = "analysis";

#[derive(Clone, Copy, Debug)]
pub enum Family {
    Dense,
    MutualOwnership,
}

fn node(i: usize) -> NodeId {
    NodeId::Entity(EntityId::new(0, i as u64 + 1).unwrap())
}

impl Family {
    fn phase(self, node: usize) -> usize {
        match self {
            Self::Dense => 0,
            Self::MutualOwnership => node % 2,
        }
    }
    pub fn head(self, i: usize) -> Triple {
        Triple {
            subject: node(i),
            predicate: PredId::new(20 + self.phase(i) as u32),
            object: EncodedValue::node(node(MARKER)),
        }
    }
    pub fn program(self) -> Program {
        let mut d = OntologyDefinition::new(1, 1);
        for p in 2..=21 {
            d.tbox.predicates.insert(
                p,
                Property {
                    name: format!("p{p}"),
                    datatype: Datatype::Node,
                    domain: None,
                    range: None,
                },
            );
        }
        let phases = 1 + self.phase(1);
        let a = |p, x, y| Atom {
            predicate: PredId::new(p),
            subject: Term::Var(x),
            object: Term::Var(y),
        };
        let mut rules = Vec::new();
        for src in 0..phases as u32 {
            for kind in 0..2 {
                let p = 2 + src * 2 + kind;
                rules.push(Rule {
                    id: format!("root-{p}"),
                    head: a(20 + src, 0, 1),
                    body: vec![a(p, 0, 1)],
                });
            }
            for dest in 0..phases as u32 {
                let edge = 10 + src * 2 + dest;
                rules.push(Rule {
                    id: format!("transfer-{src}-{dest}"),
                    head: a(20 + dest, 1, 2),
                    body: vec![a(20 + src, 0, 2), a(edge, 0, 1)],
                });
            }
        }
        let p = Program::compile(
            &d.compile(Default::default()).unwrap(),
            rules,
            Default::default(),
        )
        .unwrap();
        assert!(p.strata().iter().any(|s| s.recursive));
        match self {
            Self::Dense => p,
            Self::MutualOwnership => p
                .with_rule_weights(
                    [(
                        "root-4".into(),
                        RuleWeight {
                            confidence: Confidence::from_bits(0x3900).unwrap(),
                            cost: 2,
                        },
                    )]
                    .into(),
                )
                .unwrap(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Source {
    Root { node: usize, kind: u32 },
    Edge { from: usize, to: usize },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Value {
    /// Exact numerator in eighths.
    pub q: u8,
    pub policy: u8,
    pub short: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub source: Source,
    pub late: bool,
    pub value: Option<Value>,
}

impl Slot {
    pub fn at(self, time: i64) -> Option<Value> {
        self.value
            .filter(|v| time >= if self.late { 2 } else { 0 } && (!v.short || time < 2))
    }
}

pub fn slots(seed: u64) -> Vec<Slot> {
    let v = |q, policy| {
        Some(Value {
            q,
            policy,
            short: false,
        })
    };
    let mut slots = vec![
        Slot {
            source: Source::Root { node: 0, kind: 0 },
            late: false,
            value: v(4, 0),
        },
        Slot {
            source: Source::Root { node: 0, kind: 1 },
            late: false,
            value: v(7, 1),
        },
        Slot {
            source: Source::Root { node: 1, kind: 0 },
            late: false,
            value: None,
        },
        Slot {
            source: Source::Root { node: 2, kind: 1 },
            late: true,
            value: None,
        },
    ];
    for from in 0..NODES {
        for to in 0..NODES {
            if from != to {
                slots.push(Slot {
                    source: Source::Edge { from, to },
                    late: false,
                    value: v(8, 0),
                });
            }
        }
    }
    slots.push(Slot {
        source: Source::Edge { from: 0, to: 1 },
        late: true,
        value: v(6, 2),
    });
    slots.push(Slot {
        source: Source::Edge { from: 1, to: 0 },
        late: true,
        value: v(5, 1),
    });
    // A second physical interval of the weak root shares its logical SPO.
    slots.push(Slot {
        source: Source::Root { node: 0, kind: 0 },
        late: true,
        value: v(1 + (seed % 3) as u8, 2),
    });
    slots
}

pub fn id(slot: usize) -> FactId {
    FactId::new(0, slot as u64 + 1).unwrap()
}
pub fn tags(mask: u8) -> Arc<PolicyTagSet> {
    Arc::new(
        ["restricted", "partner"]
            .into_iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, s)| Arc::from(s))
            .collect(),
    )
}
pub fn granted(handle: &FactHandle, role: u8) -> bool {
    handle.namespace.as_ref() == NAMESPACE
        && handle.policy_tags.iter().all(|t| match t.as_ref() {
            "restricted" => role & 1 != 0,
            "partner" => role & 2 != 0,
            _ => false,
        })
}
pub fn fact(family: Family, pos: usize, slot: Slot, value: Value) -> FactRecord {
    const HALF_BITS: [u16; 9] = [
        0, 0x3000, 0x3400, 0x3600, 0x3800, 0x3900, 0x3a00, 0x3b00, 0x3c00,
    ];
    let (s, p, o) = match slot.source {
        Source::Root { node, kind } => (node, 2 + 2 * family.phase(node) as u32 + kind, MARKER),
        Source::Edge { from, to } => (
            from,
            10 + (family.phase(from) * 2 + family.phase(to)) as u32,
            to,
        ),
    };
    FactRecord {
        subject: node(s),
        predicate: PredId::new(p),
        object: EncodedValue::node(node(o)),
        handle: FactHandle {
            id: id(pos),
            tenant: TenantId(1),
            namespace: NAMESPACE.into(),
            kind: FactKind::Stated,
            trust: if pos % 3 == 1 {
                TrustTier::ExternalUntrusted
            } else {
                TrustTier::UserDirect
            },
            policy_tags: tags(value.policy),
        },
        valid: ValidInterval::new(
            TimestampNs(if slot.late { 2 } else { 0 }),
            value.short.then_some(TimestampNs(2)),
        )
        .unwrap(),
        confidence: Confidence::from_bits(HALF_BITS[usize::from(value.q)]).unwrap(),
        props_ref: None,
    }
}

pub fn change(family: Family, slots: &mut [Slot], pos: usize, next: Option<Value>) -> FactChange {
    let old = slots[pos].value;
    assert_ne!(old, next, "edit must change real source state");
    slots[pos].value = next;
    let (kind, value) = match next {
        Some(v) => (ChangeKind::Insert, v),
        None => (ChangeKind::Retract, old.unwrap()),
    };
    FactChange {
        kind,
        fact: fact(family, pos, slots[pos], value),
    }
}

pub fn word(state: &mut u64) -> u32 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) >> 32) as u32
}

pub fn next_edit(slots: &[Slot], step: usize, word: u32) -> (usize, Option<Value>) {
    let mut strong = Value {
        q: 7,
        policy: 1,
        short: false,
    };
    match step {
        0 => {
            strong.q = 2;
            return (1, Some(strong));
        }
        1 | 3 | 5 | 7 => return (1, Some(strong)),
        2 => return (1, None),
        4 => {
            strong.policy = 0;
            return (1, Some(strong));
        }
        6 => {
            strong.short = true;
            return (1, Some(strong));
        }
        _ => {}
    }
    let pos = (word as usize >> 6) % slots.len();
    let Some(mut v) = slots[pos].value else {
        return (
            pos,
            Some(Value {
                q: ((word >> 20) % 9) as u8,
                policy: (word >> 26) as u8 & 3,
                short: !slots[pos].late && word & 1 != 0,
            }),
        );
    };
    match word % 6 {
        0 => return (pos, None),
        1 if !slots[pos].late => v.short = !v.short,
        2 | 3 => v.policy ^= 1 << ((word >> 15) & 1),
        _ => v.q = (v.q + 1 + ((word >> 11) % 8) as u8) % 9,
    }
    (pos, Some(v))
}
