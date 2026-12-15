//! The enclosing Q1/Q5 suite still runs all original assertions.
use ontobase_cli_sdk::{Embedded, interop::sparql_bounded_with_view};
use ontobase_query::CacheMode;
use ontobase_traits::*;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

pub(super) async fn prepare(
    db: &Embedded,
    ctx: &AuthContext,
    view: GovernanceView,
    b: ReasoningBudget,
) {
    let Ok(round) = std::env::var("ONTOBASE_S16_ROUND") else {
        return;
    };
    let h = db.host();
    let version = Arc::new(AtomicU64::new(42));
    let slot = usize::from(!ctx.policy_tags.is_empty());
    h.enable_view_cache(slot, ctx, CacheMode::Projection, version.clone())
        .unwrap();
    let q = "ASK { ?s ?p ?o }";
    let probe =
        |at: &AuthContext, budget| sparql_bounded_with_view(db, at.clone(), q, budget, view);
    if round == "cold" {
        return;
    }
    if view == GovernanceView::Global {
        let model = db.model_at(Some(ctx.snapshot.commit)).await.unwrap();
        if !model.rbox.functional.is_empty() || !model.tbox.disjoint_classes.is_empty() {
            let (a, b) = futures_util::future::join(probe(ctx, b), probe(ctx, b)).await;
            assert_eq!(a.unwrap(), b.unwrap());
            assert_eq!(h.view_cache_stats(slot), (0, 0));
            return;
        }
    }
    if round == "concurrent" {
        let (x, y) = futures_util::future::join(probe(ctx, b), probe(ctx, b)).await;
        assert_eq!(x.unwrap(), y.unwrap());
        if ctx.snapshot.valid_at.is_some() {
            assert!(h.view_cache_stats(slot).0 >= 1);
        }
        return;
    }
    let control = probe(ctx, b).await.unwrap();
    if view == GovernanceView::AuthorizedDomain {
        db.session_with_view(ctx.clone(), view).await.unwrap();
    }
    let before = h.view_cache_stats(slot);
    match round.as_str() {
        "warm" => {
            assert_eq!(probe(ctx, b).await.unwrap(), control);
            if ctx.snapshot.valid_at.is_some() {
                assert!(h.view_cache_stats(slot).0 > before.0);
            }
        }
        "evict" => {
            for t in 313..318 {
                let mut c = ctx.clone();
                c.snapshot.valid_at = Some(TimestampNs(t));
                probe(&c, b).await.unwrap();
            }
            assert!(h.view_cache_stats(slot).1 >= before.1 + 5);
            assert_eq!(probe(ctx, b).await.unwrap(), control);
            if ctx.snapshot.valid_at.is_some() {
                assert_eq!(before.0, h.view_cache_stats(slot).0);
            }
        }
        "budget" => {
            let tiny = ReasoningBudget {
                max_candidates: 0,
                max_bytes: 0,
                ..b
            };
            assert!(probe(ctx, tiny).await.is_err());
            assert_eq!(before, h.view_cache_stats(slot));
            assert_eq!(probe(ctx, b).await.unwrap(), control);
        }
        "rotate" => {
            version.fetch_add(1, Ordering::AcqRel);
            assert_eq!(control, probe(ctx, b).await.unwrap());
            assert_eq!(before, h.view_cache_stats(slot));
            h.enable_view_cache(slot, ctx, CacheMode::Projection, version)
                .unwrap();
        }
        _ => panic!("unknown S16 round"),
    }
}
