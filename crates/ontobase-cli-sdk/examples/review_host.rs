//! A trusted, local reviewer. Never register this executable as an agent tool.
#![forbid(unsafe_code)]

use clap::Parser;
use ontobase_cli_sdk::{Embedded, wire};
use ontobase_kbox::{CandidateEffect, KBox, encode_candidate};
use ontobase_runtime::extraction::source_security;
use ontobase_storage_local::LocalStorage;
use ontobase_traits::*;
use std::{error::Error as StdError, io, path::PathBuf, sync::Arc, time::Duration};

#[derive(Parser)]
struct Options {
    #[arg(long)]
    db: PathBuf,
    #[arg(long)]
    subject: String,
    #[arg(long)]
    target: String,
    #[arg(long)]
    module: PathBuf,
    /// Script the two officer decisions for the deterministic example database.
    #[arg(long)]
    fixture_decisions: bool,
}

fn consent(fixture: bool, question: &str) -> io::Result<()> {
    use std::io::IsTerminal;
    if fixture {
        return Ok(());
    }
    if io::stdin().is_terminal() {
        eprintln!("{question} Type APPROVE to continue.");
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if answer.trim() == "APPROVE" {
            return Ok(());
        }
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "review declined",
    ))
}

// The example officer authorizes only this specific local record, tenant, action,
// and insert. The trusted caller is constructed here and never supplied by an RPC.
struct ReviewPolicy {
    branch: BranchName,
    subject: NodeId,
}

impl ReviewPolicy {
    fn operator(&self, c: &AuthContext) -> bool {
        c.snapshot.branch == self.branch
            && c.namespace.as_ref() == "default"
            && c.principal.as_ref() == "operator"
    }
}

#[async_trait]
impl SecurityEvaluator for ReviewPolicy {
    async fn filter_facts(&self, c: &AuthContext, facts: &[FactHandle]) -> Result<RoaringBitmap> {
        if !self.operator(c) || facts.len() > u32::MAX as usize {
            return Err(Error::PermissionDenied);
        }
        Ok(facts
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.tenant == self.branch.tenant
                    && f.namespace == c.namespace
                    && f.policy_tags.is_subset(&c.policy_tags)
            })
            .map(|(i, _)| i as u32)
            .collect())
    }

    async fn allowed_ordinals(&self, _: &AuthContext, _: SegmentId) -> Result<RoaringBitmap> {
        Ok(RoaringBitmap::new())
    }

    async fn authorize_action_effects(
        &self,
        c: &AuthContext,
        action: &ActionSpec,
        prior: &[FactRecord],
        changes: &[FactChange],
    ) -> Result<()> {
        let draft = EncodedValue::inline_text("draft").ok_or(Error::PermissionDenied)?;
        if self.operator(c)
            && action.name.as_ref() == "review"
            && prior.is_empty()
            && changes.iter().all(|v| {
                v.kind == ChangeKind::Insert
                    && v.fact.subject == self.subject
                    && v.fact.predicate == PredId::new(9)
                    && v.fact.object == draft
                    && v.fact.handle.namespace == c.namespace
                    && v.fact.handle.tenant == self.branch.tenant
            })
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }

    async fn authorize_receipt_read(&self, c: &AuthContext, key: &ActionReceiptKey) -> Result<()> {
        if self.operator(c)
            && key.principal == c.principal
            && key.namespace == c.namespace
            && key.branch == self.branch
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }

    async fn authorize_approval(
        &self,
        officer: &AuthContext,
        c: &AuthContext,
        a: &ActionSpec,
    ) -> Result<()> {
        if self.operator(c)
            && officer.snapshot.branch == self.branch
            && officer.namespace == c.namespace
            && officer.principal.as_ref() == "approval-officer"
            && a.name.as_ref() == "review"
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
}

fn control() -> ActionControl {
    ActionControl::new(Duration::from_secs(30))
}

async fn run(o: Options) -> std::result::Result<(), Box<dyn StdError>> {
    let subject = wire::node(&o.subject)?;
    let target = wire::node(&o.target)?;
    let tenant = TenantId(7);
    let (review_epoch, mut requester) = {
        let db = Embedded::open(&o.db, tenant, "main").await?;
        let host = db.host();
        let ctx = db
            .context("operator", "default", None, Some(TimestampNs(10)))
            .await?;
        let mapping = db
            .model_at(Some(ctx.snapshot.commit))
            .await?
            .extraction
            .ok_or("missing mapping")?;
        let policy = mapping.into();
        consent(
            o.fixture_decisions,
            &format!("Link extracted {} to known {}?", o.subject, o.target),
        )?;
        let epoch = host
            .review_extraction(
                &ctx,
                &policy,
                subject,
                target,
                true,
                "identity-approval",
                control(),
            )
            .await?;
        assert_eq!(
            host.review_extraction(
                &ctx,
                &policy,
                subject,
                target,
                true,
                "identity-approval",
                control()
            )
            .await?,
            epoch
        );
        (epoch, ctx)
    };

    let store = Arc::new(LocalStorage::open(&o.db, [])?);
    let branch = requester.snapshot.branch.clone();
    requester.snapshot.commit = review_epoch;
    let policy = source_security(
        store.clone(),
        store.clone(),
        Arc::new(ReviewPolicy {
            branch: branch.clone(),
            subject,
        }),
    );
    let kbox = KBox::new(store.clone(), store.clone(), policy, Default::default())?;
    kbox.install_module(&std::fs::read(&o.module)?)?;
    let mut input = subject.to_be_bytes().to_vec();
    input.extend(encode_candidate(
        b"approved",
        &[CandidateEffect {
            kind: ChangeKind::Insert,
            subject,
            id: FactId::new(7, 1009)?,
            predicate: PredId::new(9),
            object: EncodedValue::inline_text("draft").ok_or("invalid inline literal")?,
            valid: ValidInterval::new(TimestampNs(10), None)?,
        }],
    )?);
    let req = ActionInvocation::new(
        ActionSpec {
            name: "review".into(),
            risk: ActionRisk::AutoCommit,
        },
        "review-action".into(),
        input.into(),
        TrustTier::ExternalUntrusted,
        [],
    );
    let ActionOutcome::ApprovalPending(ticket) =
        kbox.request_approval(req, &requester, control()).await?
    else {
        return Err("expected external evidence to require approval".into());
    };
    let authority = kbox.approval_authority();
    let mut officer = requester.clone();
    officer.principal = "approval-officer".into();
    let invalid = ApprovalAuthority::default().attest(ticket.id.clone(), officer.clone());
    assert!(matches!(
        kbox.resume_approved(&invalid, &requester, control()).await,
        Err(Error::PermissionDenied)
    ));
    assert_eq!((kbox.guest_calls(), kbox.commit_attempts()), (0, 0));
    assert_eq!(
        store.read_manifest(&branch, None).await?.commit,
        review_epoch
    );
    consent(
        o.fixture_decisions,
        "Approve the review action to set status=draft?",
    )?;
    let decision = authority.attest(ticket.id, officer);
    let first = kbox
        .resume_approved(&decision, &requester, control())
        .await?;
    assert_eq!(first, ActionOutcome::Completed(Arc::from(&b"approved"[..])));
    assert_eq!(
        kbox.resume_approved(&decision, &requester, control())
            .await?,
        first
    );
    assert_eq!((kbox.guest_calls(), kbox.commit_attempts()), (1, 1));
    let final_epoch = store.read_manifest(&branch, None).await?.commit;
    assert_eq!(final_epoch.0, review_epoch.0 + 1);
    println!(
        "{}",
        serde_json::json!({"identity_review_epoch":review_epoch.0,"action_epoch":final_epoch.0,
        "before_approval":{"guest":0,"action_writes":0},"after_replay":{"guest":kbox.guest_calls(),"action_writes":kbox.commit_attempts()}})
    );
    Ok(())
}

fn main() -> std::result::Result<(), Box<dyn StdError>> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(Options::parse()))
}
