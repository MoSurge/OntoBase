//! Field-name matcher used by the experiment, frozen before first blind evaluation.
//! The only inputs are the question string and authorized, observed predicate names.
use ontobase_query::retrieval::{DirectedPredicate, EvidenceGoal, RetrievalPlanV2};
use ontobase_traits::PredId;
use std::cmp::Reverse;

fn terms(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .filter(|s| {
            !matches!(
                s.as_str(),
                "a" | "an"
                    | "as"
                    | "at"
                    | "by"
                    | "for"
                    | "from"
                    | "has"
                    | "in"
                    | "is"
                    | "of"
                    | "on"
                    | "the"
                    | "to"
                    | "use"
                    | "uses"
                    | "used"
                    | "what"
                    | "which"
            )
        })
        .collect()
}

pub fn plan<'a>(text: &str, fields: impl Iterator<Item = (&'a str, PredId)>) -> RetrievalPlanV2 {
    let q = terms(text);
    let mut spans = Vec::new();
    for (label, pred) in fields {
        let names = terms(label);
        if names.is_empty() {
            continue;
        }
        // Ordered, non-overlapping concepts. Permit a modifier inside a compound.
        for (start, word) in q.iter().enumerate() {
            if word != &names[0] {
                continue;
            }
            let mut cursor = start + 1;
            let found = names[1..].iter().all(|next| {
                if let Some(offset) = q[cursor..].iter().take(2).position(|s| s == next) {
                    cursor += offset + 1;
                    true
                } else {
                    false
                }
            });
            if found {
                spans.push((Reverse(names.len()), cursor - start, start, label, pred));
            }
        }
    }
    spans.sort_unstable();
    let mut used = vec![false; q.len()];
    let mut chosen = Vec::new();
    for (_, size, pos, _, pred) in spans {
        if used[pos..pos + size].iter().all(|v| !v) {
            used[pos..pos + size].fill(true);
            chosen.push((Reverse(pos), pred));
        }
    }
    // In English attribute-of-subject questions the outermost field comes first.
    chosen.sort_unstable();
    let mut config = RetrievalPlanV2::default();
    if !chosen.is_empty() && chosen.len() <= config.max_depth {
        let steps = chosen
            .into_iter()
            .map(|(_, p)| DirectedPredicate::Forward(p))
            .collect();
        config.goals.push(EvidenceGoal {
            steps,
            terminal_type: None,
        });
    }
    config
}
