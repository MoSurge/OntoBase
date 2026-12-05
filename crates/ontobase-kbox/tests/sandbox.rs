mod support;

use futures_executor::block_on;
use futures_util::TryStreamExt;
use ontobase_kbox::{CandidateEffect, KBox, KBoxLimits, SandboxFault, encode_candidate};
use ontobase_metamodel::Risk;
use ontobase_traits::*;
use std::{
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use support::*;

fn fault(error: Error) -> SandboxFault {
    match error {
        Error::Backend { source, .. } => *source.downcast::<SandboxFault>().unwrap(),
        other => panic!("expected sandbox fault, got {other}"),
    }
}

#[test]
fn ticket_recovery_requires_the_configured_host_current_rights_and_pinned_version() {
    let f = Fixture::new(
        Default::default(),
        &[("change", Some(ECHO), Risk::AutoCommit, false)],
        TrustTier::SystemVerified,
    );
    let control = || ActionControl::new(Duration::from_secs(5));
    let req = |key: &str| {
        let echo = request(
            "change",
            key,
            b"received",
            &[effect(91, 2, EncodedValue::int64(7))],
        );
        ActionInvocation::new(
            ActionSpec {
                name: "change".into(),
                risk: ActionRisk::AutoCommit,
            },
            key.into(),
            echo.into_input(),
            TrustTier::ExternalUntrusted,
            [],
        )
    };
    block_on(async {
        let mut officer = f.ctx.clone();
        officer.principal = "approval-officer".into();
        let authority = f.kbox.approval_authority();
        let ActionOutcome::ApprovalPending(ticket) = f
            .kbox
            .request_approval(req("case"), &f.ctx, control())
            .await
            .unwrap()
        else {
            panic!("expected negotiated ticket")
        };
        let ActionOutcome::ApprovalPending(stale) = f
            .kbox
            .request_approval(req("other"), &f.ctx, control())
            .await
            .unwrap()
        else {
            panic!("expected second ticket")
        };
        assert_eq!(ticket.impact, ApprovalImpact::NotSimulated);
        let forged = ApprovalAuthority::default().attest(ticket.id.clone(), officer.clone());
        let self_signed = authority.attest(ticket.id.clone(), f.ctx.clone());
        let authorized = authority.attest(ticket.id.clone(), officer.clone());
        let mut other = f.ctx.clone();
        other.principal = "another-operator".into();
        for (decision, actor) in [
            (&forged, &f.ctx),
            (&self_signed, &f.ctx),
            (&authorized, &other),
        ] {
            assert!(matches!(
                f.kbox.resume_approved(decision, actor, control()).await,
                Err(Error::PermissionDenied)
            ));
        }
        f.policy
            .deny_writes
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(matches!(
            f.kbox.resume_approved(&authorized, &f.ctx, control()).await,
            Err(Error::PermissionDenied)
        ));
        f.policy
            .deny_writes
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!((f.kbox.guest_calls(), f.kbox.commit_attempts()), (0, 0));
        let first = f
            .kbox
            .resume_approved(&authorized, &f.ctx, control())
            .await
            .unwrap();
        assert_eq!(first, ActionOutcome::Completed(Arc::from(&b"received"[..])));
        f.policy
            .deny_receipts
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(matches!(
            f.kbox.resume_approved(&authorized, &f.ctx, control()).await,
            Err(Error::PermissionDenied)
        ));
        f.policy
            .deny_receipts
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(
            f.kbox
                .resume_approved(&authorized, &f.ctx, control())
                .await
                .unwrap(),
            first
        );
        assert!(matches!(
            f.kbox
                .resume_approved(&authority.attest(stale.id, officer), &f.ctx, control())
                .await,
            Err(Error::Conflict { .. })
        ));
        assert_eq!((f.kbox.guest_calls(), f.kbox.commit_attempts()), (1, 1));
    });
}

#[test]
fn no_host_imports_and_initially_empty_memory_stays_fixed_during_start() {
    // (memory 0), plus a start function that requests one ordinary page.
    let grow = [
        0, 97, 115, 109, 1, 0, 0, 0, 1, 9, 2, 96, 1, 127, 1, 126, 96, 0, 0, 3, 3, 2, 0, 1, 5, 3, 1,
        0, 0, 7, 24, 2, 6, 109, 101, 109, 111, 114, 121, 2, 0, 11, 111, 110, 116, 111, 95, 97, 99,
        116, 105, 111, 110, 0, 0, 8, 1, 1, 10, 14, 2, 4, 0, 66, 0, 11, 7, 0, 65, 1, 64, 0, 26, 11,
    ];
    let f = Fixture::new(
        Default::default(),
        &[("zero", Some(&grow), Risk::ReadOnly, false)],
        TrustTier::UserDirect,
    );
    let head = f.head();
    assert_eq!(
        fault(block_on(f.kbox.invoke(request("zero", "z", b"", &[]), &f.ctx)).unwrap_err()),
        SandboxFault::Memory
    );
    let imported =
        b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0\x02\x09\x01\x03env\x01q\0\0\x05\x03\x01\0\x01";
    assert_eq!(
        fault(f.kbox.install_module(imported).unwrap_err()),
        SandboxFault::Abi
    );
    assert_eq!(f.kbox.commit_attempts(), 0);
    assert_eq!(f.head(), head);
}

#[test]
fn deterministic_receipt_and_error_classes_across_processes() {
    // Modules use unreachable, a fuel-bounded loop, a one-page grow, direct
    // recursion, and an oversized output length. All are pure integer guests.
    let trap = wasm(&[0], 1, None);
    let fuel = wasm(&[0x03, 0x40, 0x0c, 0, 0x0b, 0x42, 0], 1, None);
    let memory = wasm(&[0x41, 1, 0x40, 0, 0x1a, 0x42, 0], 1, None);
    let table = wasm(&[0x42, 0], 1, Some(3));
    let stack = wasm(&[0x20, 0, 0x10, 0], 1, None);
    let output = wasm(&[0x42, 0x81, 0x80, 0x04], 1, None);
    let modes = [
        ("trap", trap.as_slice(), SandboxFault::Trap),
        ("fuel", fuel.as_slice(), SandboxFault::Fuel),
        ("memory", memory.as_slice(), SandboxFault::Memory),
        ("table", table.as_slice(), SandboxFault::Table),
        ("stack", stack.as_slice(), SandboxFault::Stack),
        ("output", output.as_slice(), SandboxFault::Output),
    ];
    let mut actions = vec![("echo", Some(ECHO), Risk::AutoCommit, false)];
    actions.extend(
        modes
            .iter()
            .map(|(name, m, _)| (*name, Some(*m), Risk::ReadOnly, false)),
    );
    let f = Fixture::new(
        KBoxLimits {
            table_elements: 1,
            stack_bytes: 16 * 1024,
            fuel: 100_000,
            output_bytes: 32 * 1024,
            ..Default::default()
        },
        &actions,
        TrustTier::SystemVerified,
    );
    let mut digest = blake3::Hasher::new();
    let head = f.head();
    let mut ctx = f.ctx.clone();
    let repeated = effect(17, 2, EncodedValue::int64(37));
    let expected =
        encode_candidate(b"fixed-order-result", std::slice::from_ref(&repeated)).unwrap();
    for i in 0..100 {
        let key = i.to_string(); // force real execution instead of receipt lookup
        let result = block_on(f.kbox.invoke(
            request(
                "echo",
                &key,
                b"fixed-order-result",
                std::slice::from_ref(&repeated),
            ),
            &ctx,
        ))
        .unwrap();
        let ActionOutcome::Completed(bytes) = result else {
            panic!("expected receipt")
        };
        assert_eq!(&*bytes, b"fixed-order-result");
        ctx.snapshot.commit = f.head();
        let row_key = SpoKey {
            kind: FactKind::Stated,
            subject: repeated.subject,
            predicate: repeated.predicate,
            object: repeated.object,
        };
        let range = SpoRange {
            start: std::ops::Bound::Included(row_key.clone()),
            end: std::ops::Bound::Included(row_key),
        };
        let rows: Vec<_> = block_on(async {
            f.db.scan_spo(range, ctx.snapshot.clone())
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap()
        });
        assert_eq!(rows.len(), 1);
        let actual = &rows[0].fact;
        let actual_bytes = encode_candidate(
            &bytes,
            &[CandidateEffect {
                kind: ChangeKind::Insert,
                id: actual.handle.id,
                subject: actual.subject,
                predicate: actual.predicate,
                object: actual.object,
                valid: actual.valid,
            }],
        )
        .unwrap();
        assert_eq!(actual_bytes, expected);
        digest.update(&actual_bytes);
        for &(name, _, expected) in &modes {
            let before = f.kbox.commit_attempts();
            let error = block_on(
                f.kbox
                    .invoke(request(name, &key, b"fixed-order-result", &[]), &f.ctx),
            )
            .unwrap_err();
            let actual = fault(error);
            assert_eq!(actual, expected, "{name}");
            assert_eq!(f.kbox.commit_attempts(), before);
            digest.update(format!("{actual:?}").as_bytes());
        }
    }
    assert_eq!(f.head().0, head.0 + 100);
    let record = format!(
        "KBOX_REPLAY runs=100 nonempty_effect_bytes={} classes=6 hash={}",
        expected.len(),
        digest.finalize().to_hex()
    );
    println!("{record}");
    if std::env::var_os("ONTOBASE_KBOX_REPLAY_CHILD").is_some() {
        return;
    }
    let replay = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "deterministic_receipt_and_error_classes_across_processes",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("ONTOBASE_KBOX_REPLAY_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        replay.status.success(),
        "{}",
        String::from_utf8_lossy(&replay.stderr)
    );
    assert!(String::from_utf8(replay.stdout).unwrap().contains(&record));
    println!("fresh_process_replays=100 success_bytes_and_6_error_classes_identical=true");
}

#[test]
fn pinned_risk_shape_taint_and_candidate_writes_are_host_authorized() {
    let actions = [
        ("edit", Some(ECHO), Risk::AutoCommit, false),
        ("readonly", Some(ECHO), Risk::ReadOnly, false),
        ("precondition", Some(ECHO), Risk::AutoCommit, true),
        ("legacy", None, Risk::AutoCommit, false),
        ("review", Some(ECHO), Risk::HitlApprovalRequired, false),
    ];
    let f = Fixture::new(Default::default(), &actions, TrustTier::UserDirect);
    let old = f.head();
    let e = effect(2, 2, EncodedValue::int64(6));
    let key = "approved";
    let change = request("edit", key, b"stored", std::slice::from_ref(&e));
    let before = block_on(f.kbox.invoke(request("review", "r", b"", &[]), &f.ctx)).unwrap();
    assert_eq!(before, ActionOutcome::ApprovalRequired);
    assert!(matches!(
        block_on(
            f.kbox
                .invoke(request("precondition", "p", b"", &[]), &f.ctx)
        ),
        Err(Error::ConstraintViolations { .. })
    ));
    assert_eq!(
        fault(block_on(f.kbox.invoke(request("legacy", "l", b"", &[]), &f.ctx)).unwrap_err()),
        SandboxFault::Module
    );
    assert_eq!(f.kbox.guest_calls(), 0);
    let forbidden = effect(3, 3, EncodedValue::int64(1));
    for req in [
        request("readonly", "ro", b"", std::slice::from_ref(&e)),
        request("edit", "deny", b"", &[forbidden]),
    ] {
        assert!(matches!(
            block_on(f.kbox.invoke(req, &f.ctx)),
            Err(Error::PermissionDenied)
        ));
    }
    assert_eq!(f.kbox.commit_attempts(), 0);
    let mut denied = f.ctx.clone();
    denied.principal = "reader".into();
    let calls = f.kbox.guest_calls();
    let tainted_request = ActionInvocation::new(
        change.action().clone(),
        "private-policy".into(),
        Arc::from(change.input()),
        TrustTier::UserDirect,
        [TrustTier::ExternalUntrusted],
    );
    assert!(matches!(
        block_on(f.kbox.invoke(tainted_request, &denied)),
        Err(Error::PermissionDenied)
    ));
    assert!(matches!(
        block_on(
            f.kbox
                .invoke(request("review", "private-risk", b"", &[]), &denied)
        ),
        Err(Error::PermissionDenied)
    ));
    assert_eq!((f.kbox.guest_calls(), f.kbox.commit_attempts()), (calls, 0));
    assert!(matches!(
        block_on(f.kbox.invoke(change.clone(), &denied)),
        Err(Error::PermissionDenied)
    ));
    assert_eq!(f.head(), old);
    let receipt = block_on(f.kbox.invoke(change.clone(), &f.ctx)).unwrap();
    assert_eq!(
        receipt,
        ActionOutcome::Completed(b"stored".as_slice().into())
    );
    let committed = f.head();
    assert_eq!(old.0 + 1, committed.0);
    assert_eq!(
        block_on(f.kbox.invoke(change.clone(), &f.ctx)).unwrap(),
        receipt
    );
    let mut fresh = f.ctx.clone();
    fresh.snapshot.commit = committed;
    assert_eq!(block_on(f.kbox.invoke(change, &fresh)).unwrap(), receipt);
    assert!(matches!(
        block_on(f.kbox.invoke(request("edit", key, b"other", &[]), &fresh)),
        Err(Error::IdempotencyConflict)
    ));
    assert!(matches!(
        block_on(f.kbox.invoke(request("edit", "stale", b"", &[]), &f.ctx)),
        Err(Error::Conflict { .. })
    ));
    let extra = effect(9, 2, EncodedValue::int64(7));
    assert_eq!(
        fault(
            block_on(
                f.kbox
                    .invoke(request("edit", "shape", b"", &[extra]), &fresh)
            )
            .unwrap_err()
        ),
        SandboxFault::Constraint
    );
    assert_eq!(f.head(), committed);
    // Supply a syntactically public-looking retraction for an existing
    // protected row. Authorization receives the stored labels on the old row.
    let mut hidden = effect(10, 2, EncodedValue::int64(8));
    hidden.subject = node(2);
    let mut secret = fact(hidden.clone(), TrustTier::UserDirect);
    secret.fact.handle.policy_tags = Arc::new(["secret".into()].into());
    fresh.snapshot.commit = block_on(f.db.apply_batch(
        WriteBatch {
            changes: vec![secret],
            ..Default::default()
        },
        WriteOptions {
            branch: fresh.snapshot.branch.clone(),
            expected_head: Some(committed),
        },
    ))
    .unwrap();
    hidden.kind = ChangeKind::Retract;
    let attempts = f.kbox.commit_attempts();
    assert!(matches!(
        block_on(
            f.kbox
                .invoke(request("edit", "private", b"", &[hidden]), &fresh)
        ),
        Err(Error::PermissionDenied)
    ));
    assert_eq!(f.kbox.commit_attempts(), attempts);
    assert_eq!(f.head(), fresh.snapshot.commit);
    let tainted = Fixture::new(Default::default(), &actions, TrustTier::ExternalUntrusted);
    assert_eq!(
        block_on(
            tainted
                .kbox
                .invoke(request("edit", "type-taint", b"", &[e]), &tainted.ctx)
        )
        .unwrap(),
        ActionOutcome::ApprovalRequired
    );
    assert_eq!(
        (tainted.kbox.guest_calls(), tainted.kbox.commit_attempts()),
        (0, 0)
    );
    println!(
        "catalog_risk=true precondition_shapes=true protected_effects=true cas=true shacl=true stable_replay=true tainted_guest=0 tainted_writes=0"
    );
}

#[test]
fn hidden_rows_can_only_veto_action_preconditions() {
    let f = Fixture::new(
        Default::default(),
        &[("guard", Some(ECHO), Risk::AutoCommit, true)],
        TrustTier::UserDirect,
    );
    let mut ctx = f.ctx.clone();
    let append = |row: FactChange, ctx: &mut AuthContext| {
        ctx.snapshot.commit = block_on(f.db.apply_batch(
            WriteBatch {
                changes: vec![row],
                ..Default::default()
            },
            WriteOptions {
                branch: ctx.snapshot.branch.clone(),
                expected_head: Some(ctx.snapshot.commit),
            },
        ))
        .unwrap();
    };
    let mut secret = fact(
        effect(20, 3, EncodedValue::int64(17)),
        TrustTier::ExternalUntrusted,
    );
    secret.fact.handle.policy_tags = Arc::new(["hidden".into()].into());
    append(secret, &mut ctx);
    // Only one hidden witness. The required minCount cannot use it.
    let req = request("guard", "guarded", b"", &[]);
    assert!(matches!(
        block_on(f.kbox.invoke(req.clone(), &ctx)),
        Err(Error::ConstraintViolations { .. })
    ));
    append(
        fact(
            effect(21, 3, EncodedValue::int64(22)),
            TrustTier::UserDirect,
        ),
        &mut ctx,
    );
    // Visible graph has one value and now meets both minCount and maxCount.
    // The full graph vetoes the candidate without disclosing either value.
    assert!(matches!(
        block_on(f.kbox.invoke(req.clone(), &ctx)),
        Err(Error::PermissionDenied)
    ));
    assert_eq!((f.kbox.guest_calls(), f.kbox.commit_attempts()), (0, 0));
    assert_eq!(f.head(), ctx.snapshot.commit);
    let mut remove = effect(20, 3, EncodedValue::int64(17));
    remove.kind = ChangeKind::Retract;
    append(fact(remove, TrustTier::ExternalUntrusted), &mut ctx);
    assert!(matches!(
        block_on(f.kbox.invoke(req, &ctx)),
        Ok(ActionOutcome::Completed(_))
    ));
    println!(
        "hidden_positive_authorizations=0 hidden_max_count_vetoes=1 veto_guest=0 veto_writes=0 restored=true"
    );
}

#[test]
fn cancellation_and_deadlines_interrupt_running_guests_and_pending_host_reads() {
    let looping = wasm(&[0x03, 0x40, 0x0c, 0, 0x0b, 0x42, 0], 1, None);
    let limits = KBoxLimits {
        fuel: u64::MAX,
        timeout: Duration::from_millis(300),
        ..Default::default()
    };
    let f = Fixture::new(
        limits,
        &[("loop", Some(&looping), Risk::AutoCommit, false)],
        TrustTier::UserDirect,
    );
    let head = f.head();
    let control = ActionControl::new(Duration::from_secs(5));
    thread::scope(|scope| {
        let cancel = control.clone();
        let host = f.kbox.clone();
        scope.spawn(move || {
            let start = Instant::now();
            while host.guest_calls() == 0 {
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::yield_now();
            }
            cancel.cancel();
        });
        assert!(matches!(
            block_on(f.kbox.invoke_controlled(
                request("loop", "cancel", b"", &[]),
                &f.ctx,
                control
            )),
            Err(Error::Cancelled { .. })
        ));
    });
    assert!(matches!(
        block_on(f.kbox.invoke_controlled(
            request("loop", "timeout", b"", &[]),
            &f.ctx,
            ActionControl::new(Duration::from_secs(60))
        )),
        Err(Error::Timeout { .. })
    ));
    struct Pending;
    #[async_trait]
    impl SecurityEvaluator for Pending {
        async fn authorize_action_effects(
            &self,
            _: &AuthContext,
            _: &ActionSpec,
            _: &[FactRecord],
            _: &[FactChange],
        ) -> Result<()> {
            std::future::pending().await
        }
        async fn filter_facts(&self, _: &AuthContext, _: &[FactHandle]) -> Result<RoaringBitmap> {
            unreachable!()
        }
        async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
            unreachable!()
        }
    }
    let pending = KBox::new(f.db.clone(), f.db.clone(), Arc::new(Pending), limits).unwrap();
    let tick = Instant::now();
    assert!(matches!(
        block_on(pending.invoke(request("loop", "pending", b"", &[]), &f.ctx)),
        Err(Error::Timeout { .. })
    ));
    assert!(tick.elapsed() < Duration::from_secs(3));
    assert_eq!(
        (
            pending.guest_calls(),
            pending.commit_attempts(),
            f.kbox.commit_attempts()
        ),
        (0, 0, 0)
    );
    assert_eq!(f.head(), head);
    println!(
        "running_guest_cancelled=true running_guest_timed_out=true pending_host_timed_out=true partial_commits=0"
    );
}
