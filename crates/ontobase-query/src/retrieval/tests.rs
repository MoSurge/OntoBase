use super::*;
use ontobase_id::EntityId;
use std::collections::BTreeSet;

fn id(i: usize) -> NodeId {
    NodeId::Entity(EntityId::new(1, i as u64).unwrap())
}
fn graph(n: usize, pairs: &[(usize, usize)], seed: &[(usize, f64)]) -> RetrievalGraph {
    let ctx = AuthContext {
        snapshot: SnapshotView {
            branch: BranchName {
                tenant: TenantId(1),
                name: "main".into(),
            },
            commit: CommitEpoch(8),
            valid_at: Some(TimestampNs(20)),
        },
        principal: "reader".into(),
        namespace: "science".into(),
        policy_tags: Default::default(),
    };
    let nodes = (0..n)
        .map(|i| Node {
            id: id(i),
            line: format!("{{\"node\":\"{i:03}\",\"passage\":\"研究 📚\"}}\n"),
        })
        .collect();
    let pool: Arc<dyn MemoryPool> = Arc::new(
        datafusion_execution::memory_pool::FairSpillPool::new(64 << 20),
    );
    let resident = crate::join::JoinContext::new(Default::default(), &pool)
        .unwrap()
        .reserve(0)
        .unwrap();
    let mut adjacency = vec![vec![]; n];
    let mut edges = Vec::new();
    for (i, &(a, b)) in pairs.iter().enumerate() {
        adjacency[a].push((b, i));
        if a != b {
            adjacency[b].push((a, i));
        }
        edges.push(Edge {
            ends: [a, b],
            line: format!(
                "{{\"edge\":[\"{a:03}\",\"{b:03}\"],\"proof\":\"{}\"}}\n",
                "x".repeat(i % 4)
            ),
        });
    }
    RetrievalGraph {
        ctx,
        nodes,
        edges,
        adjacency,
        seeds: seed.iter().map(|&(i, w)| (id(i), w)).collect(),
        trust: TrustTier::ExternalUntrusted,
        budget: Default::default(),
        identity: Arc::new(()),
        pool,
        _resident: resident,
    }
}
fn dense_reference(g: &RetrievalGraph, damping: f64) -> Vec<f64> {
    let n = g.nodes.len();
    let mut matrix = vec![vec![0.0; n]; n];
    for e in &g.edges {
        let [a, b] = e.ends;
        matrix[a][b] += 1.0;
        if a != b {
            matrix[b][a] += 1.0;
        }
    }
    let sum: f64 = g.seeds.values().sum();
    let seed: Vec<_> = g
        .nodes
        .iter()
        .map(|n| g.seeds.get(&n.id).copied().unwrap_or_default() / sum)
        .collect();
    for row in &mut matrix {
        let degree: f64 = row.iter().sum();
        if degree == 0.0 {
            row.clone_from(&seed);
        } else {
            for q in row {
                *q /= degree;
            }
        }
    }
    let mut v = vec![1.0 / n as f64; n];
    for _ in 0..600 {
        v = (0..n)
            .map(|j| {
                (1.0 - damping) * seed[j]
                    + damping * (0..n).map(|i| v[i] * matrix[i][j]).sum::<f64>()
            })
            .collect();
    }
    v
}
#[test]
fn personalized_distribution_matches_independent_dense_power_iteration() {
    let g = graph(
        7,
        &[(0, 1), (1, 2), (2, 3), (1, 4), (3, 1), (0, 1), (3, 3)],
        &[(0, 0.3), (3, 1.0), (6, 0.17)],
    );
    for damping in [0.0, 0.5, 0.85] {
        let got = g
            .ppr(PprOptions {
                damping,
                max_iterations: 512,
                ..Default::default()
            })
            .unwrap();
        let reference = dense_reference(&g, damping);
        let l1: f64 = reference
            .iter()
            .zip(&got.mass)
            .map(|(a, b)| (a - b).abs())
            .sum();
        println!("PPR dense independent power iteration: damping={damping} L1={l1:.12}");
        assert!(l1 <= 1e-6);
        assert!((got.mass.iter().sum::<f64>() - 1.0).abs() < 1e-12);
    }
    assert!(
        g.ppr(PprOptions {
            max_iterations: 1,
            ..Default::default()
        })
        .is_err()
    );
}

/// Enumerate all subsets of *edges*, including cyclic and disconnected sets.
/// Build their independent output-length and connectivity oracle.
fn solutions(g: &RetrievalGraph, ranking: &PprRanking) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    let header = serde_json::json!({"root":number(id(0)), "at":20, "tokenizer":TOKENIZER})
        .to_string()
        + "\n";
    for mask in 0..1usize << g.edges.len() {
        let mut component = BTreeSet::from([0usize]);
        let mut nodes = component.clone();
        let mut edges = Vec::new();
        for (e, edge) in g.edges.iter().enumerate() {
            if mask & (1 << e) != 0 {
                nodes.extend(edge.ends);
                edges.push(edge);
            }
        }
        loop {
            let before = component.len();
            for e in &edges {
                if e.ends.iter().any(|n| component.contains(n)) {
                    component.extend(e.ends);
                }
            }
            if before == component.len() {
                break;
            }
        }
        if component != nodes {
            continue;
        }
        let mut text = header.clone();
        for &n in &nodes {
            text.push_str(&g.nodes[n].line);
        }
        for e in edges {
            text.push_str(&e.line);
        }
        let prize = nodes
            .iter()
            .map(|&i| (ranking.mass[i] * pcst::PRIZE_SCALE as f64).round() as u64)
            .sum();
        out.push((text.len(), prize));
    }
    out
}
#[test]
fn rooted_token_budget_matches_independent_edge_powerset() {
    let g = graph(
        6,
        &[
            (0, 1),
            (1, 3),
            (3, 4),
            (0, 2),
            (2, 4),
            (1, 2),
            (1, 4),
            (1, 3),
        ],
        &[(0, 0.3), (3, 3.0), (5, 1.0)],
    );
    let ranking = g.ppr(Default::default()).unwrap();
    let optima = solutions(&g, &ranking);
    let budgets: BTreeSet<_> = optima
        .iter()
        .flat_map(|(b, _)| [b - 1, *b, *b + 1])
        .collect();
    for &b in &budgets {
        let got = g.pcst(id(0), &ranking, b).unwrap();
        assert_eq!(got.text.len(), got.tokens);
        assert!(got.tokens <= b);
        assert!(got.nodes.iter().all(|&n| n != id(5)));
        let oracle = optima
            .iter()
            .filter(|(c, _)| *c <= b)
            .max_by_key(|(c, p)| (*p, std::cmp::Reverse(*c)));
        if let Some(&(c, p)) = oracle {
            assert_eq!(got.status, PcstStatus::Optimal);
            assert_eq!((got.tokens, got.prize), (c, p));
            assert_eq!(got.valid, Some(ValidInterval::at(TimestampNs(20))));
        } else {
            assert_eq!(got.status, PcstStatus::RootOverBudget);
        }
    }
    assert_eq!(
        g.pcst(id(89), &ranking, 500).unwrap().status,
        PcstStatus::NoLegalConnected
    );
    assert!(
        graph(2, &[(0, 1)], &[(0, 1.0)])
            .pcst(id(0), &ranking, 500)
            .is_err()
    );
    println!(
        "PCST exhaustive edge subsets={} byte budgets={} exact mismatches=0",
        1usize << g.edges.len(),
        budgets.len()
    );
}
#[test]
fn large_steiner_tree_obeys_certified_star_bound() {
    let g = graph(
        101,
        &(1..101).map(|i| (0, i)).collect::<Vec<_>>(),
        &[(0, 1.0)],
    );
    let ranks = g.ppr(Default::default()).unwrap();
    let header = serde_json::json!({"root":number(id(0)), "at":20, "tokenizer":TOKENIZER})
        .to_string()
        + "\n";
    let cheapest = g.nodes[1].line.len() + g.edges[0].line.len();
    let budget = header.len() + g.nodes[0].line.len() + 20 * cheapest;
    let got = g.pcst(id(0), &ranks, budget).unwrap();
    let upper = (ranks.mass[0] * pcst::PRIZE_SCALE as f64).round() as u64
        + 20 * (ranks.mass[1] * pcst::PRIZE_SCALE as f64).round() as u64;
    assert_eq!(got.status, PcstStatus::Feasible);
    assert_eq!(got.prize, upper);
    assert_eq!(got.nodes.len(), 21);
    assert!(got.tokens <= budget);
    println!(
        "PCST large graph nodes=101 root plus 20 affordable leaves, prize={} certified upper={} final_tokens={} B={}",
        got.prize, upper, got.tokens, budget
    );
}

#[test]
fn large_tree_quality_against_independent_rooted_knapsack() {
    // Sixteen branches have three consecutive Steiner edges apiece. High
    // prizes sit at varying depths; a terminal cannot be selected on its own.
    let mut pairs = Vec::new();
    let mut seeds = vec![(0, 1.0)];
    for i in 0..16 {
        let first = 3 * i + 1;
        pairs.extend([(0, first), (first, first + 1), (first + 1, first + 2)]);
        seeds.push((first + i % 3, (1 + i % 7) as f64));
    }
    let g = graph(49, &pairs, &seeds);
    let ranks = g.ppr(Default::default()).unwrap();
    let header = serde_json::json!({"root":number(id(0)), "at":20, "tokenizer":TOKENIZER})
        .to_string()
        + "\n";
    let root_cost = header.len() + g.nodes[0].line.len();
    let prize = |i: usize| (ranks.mass[i] * pcst::PRIZE_SCALE as f64).round() as u64;
    for budget in [450, 850, 1300, 2000] {
        let remaining = budget - root_cost;
        let mut values = vec![prize(0); remaining + 1];
        for i in 0..16 {
            let previous = values.clone();
            let mut cost = 0;
            let mut gain = 0;
            for depth in 0..3 {
                let e = 3 * i + depth;
                cost += g.edges[e].line.len() + g.nodes[e + 1].line.len();
                gain += prize(e + 1);
                for b in cost..=remaining {
                    values[b] = values[b].max(previous[b - cost] + gain);
                }
            }
        }
        let best = values[remaining];
        let got = g.pcst(id(0), &ranks, budget).unwrap();
        assert_eq!(got.status, PcstStatus::Feasible);
        assert!(got.tokens <= budget && got.prize <= best);
        let quality = got.prize as f64 / best as f64;
        println!(
            "PCST 49-node planted Steiner branches B={budget} tokens={} prize={} independent optimum={best} quality={quality:.6}",
            got.tokens, got.prize
        );
        assert!(quality >= 0.90);
    }
}
