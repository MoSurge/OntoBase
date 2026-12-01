use std::sync::Arc;
use std::time::Duration;

use ontobase_id::{EntityId, NodeId};
use ontobase_query::join::Term;
use ontobase_query::planner::{
    Pattern, PlanScope, Planner, PlannerConfig, Route, Slot, Stop, Template,
};
use ontobase_traits::{BranchName, EncodedValue, PredId, SchemaEpoch, TenantId};

fn scope() -> PlanScope {
    PlanScope {
        branch: BranchName {
            tenant: TenantId(12),
            name: Arc::from("main"),
        },
        schema: SchemaEpoch(1),
        rules: [0; 32],
    }
}

fn atom(subject: Slot, object: Slot) -> Pattern {
    Pattern {
        subject,
        predicate: PredId::new(55),
        object,
    }
}
fn node(i: u64) -> EncodedValue {
    EncodedValue::node(NodeId::Entity(EntityId::new(12, i).unwrap()))
}

#[test]
fn parameterized_templates_cache_shape_keep_evidence_and_check_scopes() {
    let planner = Planner::new(PlannerConfig {
        cache_capacity: 2,
        ..Default::default()
    })
    .unwrap();
    let template = Template::new(vec![
        atom(Slot::Var(0), Slot::Var(1)),
        atom(Slot::Param(0), Slot::Var(0)),
    ])
    .unwrap();
    let pinned = scope();
    let cold = planner.prepare(&pinned, &template, &[]).unwrap();
    assert!(!cold.cache_hit);
    assert_eq!(cold.route(), Route::Oltp);
    assert_eq!(cold.stop(), Stop::Deterministic);
    assert_eq!(cold.order(), [1, 0]);
    assert_eq!(cold.enodes(), 0);
    let hot = planner.prepare(&pinned, &template, &[999, 1]).unwrap();
    assert!(hot.cache_hit);
    for n in [1, 200] {
        let bound = hot.bind(&[node(n)]).unwrap();
        assert_eq!((bound[0].id, bound[0].subject), (1, Term::Const(node(n))));
        assert_eq!(bound[1].id, 0);
    }
    assert!(hot.bind(&[]).is_err());
    assert!(hot.bind(&[EncodedValue::int64(1)]).is_err());
    assert_eq!(hot.scope(), &pinned);
    for other in [
        PlanScope {
            schema: SchemaEpoch(2),
            ..pinned.clone()
        },
        PlanScope {
            rules: [1; 32],
            ..pinned.clone()
        },
        PlanScope {
            branch: BranchName {
                tenant: TenantId(13),
                ..pinned.branch.clone()
            },
            ..pinned.clone()
        },
        PlanScope {
            branch: BranchName {
                name: Arc::from("review"),
                ..pinned.branch.clone()
            },
            ..pinned.clone()
        },
    ] {
        assert!(!planner.prepare(&other, &template, &[]).unwrap().cache_hit);
    }
    assert!(!planner.prepare(&pinned, &template, &[]).unwrap().cache_hit);
    assert_eq!(planner.optimizer_submissions(), 0);
}

#[test]
fn bounds_reject_overcommit_and_return_a_complete_bindable_plan() {
    use Slot::Var;
    let template = Template::new(vec![
        atom(Var(0), Var(1)),
        atom(Var(1), Var(2)),
        atom(Var(2), Var(0)),
    ])
    .unwrap();
    assert!(Template::new(vec![]).is_err());
    assert!(Template::new(vec![atom(Var(0), Var(1)); 65]).is_err());
    assert!(Template::new(vec![atom(Slot::Const(EncodedValue::int64(1)), Var(0))]).is_err());
    assert!(
        Planner::new(PlannerConfig {
            max_enodes: 10_001,
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        Planner::new(PlannerConfig {
            timeout: Duration::from_micros(5_001),
            ..Default::default()
        })
        .is_err()
    );
    for (config, stop) in [
        (
            PlannerConfig {
                max_enodes: 5,
                ..Default::default()
            },
            Stop::NodeLimit,
        ),
        (
            PlannerConfig {
                timeout: Duration::ZERO,
                ..Default::default()
            },
            Stop::Deadline,
        ),
    ] {
        let planner = Planner::new(config).unwrap();
        let plan = planner.prepare(&scope(), &template, &[]).unwrap();
        assert_eq!(plan.route(), Route::Olap);
        assert_eq!(plan.stop(), stop);
        assert_eq!(plan.bind(&[]).unwrap().len(), 3);
        assert_eq!(planner.optimizer_submissions(), 0);
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let err = planner
            .prepare_with_cancel(&scope(), &template, &[], Some(&cancelled))
            .unwrap_err();
        assert!(
            matches!(err, ontobase_traits::Error::Backend { source, .. } if source.is::<ontobase_query::planner::PlanningCancelled>())
        );
        assert_eq!(planner.optimizer_submissions(), 0);
        assert!(planner.prepare(&scope(), &template, &[1, 2]).is_err());
    }
}
