//! Typed read options and exact proof projections.
use crate::semiring::{Dyadic, Scores};
pub use ontobase_traits::{
    Evidence, ExplainOptions, PolicyAtom, PolicyMonomial, ProbabilityScope, ProofNode, ScoreOrder,
};

pub type RankedProof = ontobase_traits::RankedProof<Scores>;
pub type Explanation = ontobase_traits::Explanation<Scores, Dyadic>;
pub type WeightedProbability = ontobase_traits::WeightedProbability<Dyadic>;

pub(crate) fn plugin_result(result: Explanation) -> ontobase_traits::Explanation {
    use ontobase_traits::{ExactScores, RankedProof, WeightedProbability};
    let exact = |s: Scores| ExactScores {
        viterbi: s.viterbi.to_exact(),
        godel: s.godel.to_exact(),
        tropical: s.tropical.to_exact(),
    };
    ontobase_traits::Explanation {
        scores: exact(result.scores),
        score_counts: result
            .score_counts
            .into_iter()
            .map(|(s, n)| (exact(s), n))
            .collect(),
        proofs: result
            .proofs
            .into_iter()
            .map(|p| RankedProof {
                tree: p.tree,
                leaves: p.leaves,
                scores: exact(p.scores),
                trust: p.trust,
            })
            .collect(),
        monomials: result.monomials,
        monomial_counts: result.monomial_counts,
        complete: result.complete,
        probability: result.probability.map(|p| WeightedProbability {
            value: p.value.to_exact(),
            scope: p.scope,
        }),
    }
}
