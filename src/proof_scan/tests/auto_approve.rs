use chrono::{Days, NaiveDate, Utc};
use uuid::Uuid;

use super::super::*;
use super::store::{ScanFixture, review_item, street};
use crate::proofs;

async fn verify_identity(f: &ScanFixture, host_id: Uuid, review_state: Option<&str>) {
    let verification_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status, review_state)
         VALUES ($1, $2, $3, 'completed', $4)",
    )
    .bind(verification_id)
    .bind(host_id)
    .bind(format!("inq_{verification_id}"))
    .bind(review_state)
    .execute(&f.admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.identity_names (verification_id, account_id, first_name, middle_name, last_name, suffix, verified_at)
         VALUES ($1, $2, 'Jason', '', 'Coawette', '', now())",
    )
    .bind(verification_id)
    .bind(host_id)
    .execute(&f.admin)
    .await
    .unwrap();
}

async fn host_of(f: &ScanFixture, proof_id: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT host_id FROM app.property_proofs WHERE id = $1")
        .bind(proof_id)
        .fetch_one(&f.admin)
        .await
        .unwrap()
}

#[derive(Debug, sqlx::FromRow)]
struct ProofState {
    status: String,
    reviewed_by: Option<Uuid>,
    auto_approved: bool,
    scanned: bool,
}

async fn state(f: &ScanFixture, proof_id: Uuid) -> ProofState {
    sqlx::query_as(
        "SELECT p.status, p.reviewed_by, p.auto_approved_at IS NOT NULL AS auto_approved,
                EXISTS (SELECT 1 FROM app.property_proof_scans s WHERE s.proof_id = p.id) AS scanned
         FROM app.property_proofs p WHERE p.id = $1",
    )
    .bind(proof_id)
    .fetch_one(&f.admin)
    .await
    .unwrap()
}

fn days_ago(days: u64) -> Option<NaiveDate> {
    Utc::now().date_naive().checked_sub_days(Days::new(days))
}

fn clear_match(proof_id: Uuid) -> ScanResult {
    ScanResult {
        proof_id,
        found_name: "Jason Coawette".to_owned(),
        name_verdict: NameVerdict::Match,
        address_matched: true,
        excerpt: "bill text".to_owned(),
        scanned_at: Utc::now(),
        document_date: days_ago(20),
        ..ScanResult::default()
    }
}

#[tokio::test]
async fn a_clear_match_is_approved_automatically_and_can_be_withdrawn() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let admin_id = f.admin_account().await;
    let proof_id = f.submitted_proof(&street("Clear")).await;
    verify_identity(&f, host_of(&f, proof_id).await, None).await;

    assert!(f.store.record(&clear_match(proof_id)).await.unwrap());
    let approved = state(&f, proof_id).await;
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.reviewed_by, None);
    assert!(approved.auto_approved);
    assert!(approved.scanned);

    let reviews = f.reviews();
    let listed = reviews.list_approved(admin_id).await.unwrap();
    let item = review_item(listed, proof_id);
    assert!(item.proof.auto_approved);
    assert_eq!(item.proof.reviewed_by, None);
    reviews
        .revoke(admin_id, proof_id, "Spot check: wrong home.")
        .await
        .unwrap();
    let withdrawn = state(&f, proof_id).await;
    assert_eq!(withdrawn.status, "rejected");
    assert_eq!(withdrawn.reviewed_by, Some(admin_id));
}

struct Case {
    name: &'static str,
    change: fn(&mut ScanResult),
    setup: Option<&'static str>,
    identity: bool,
    review_state: Option<&'static str>,
    auto_approve: bool,
}

#[tokio::test]
async fn only_a_clear_match_is_approved_automatically() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let usual = Case {
        name: "",
        change: |_| {},
        setup: None,
        identity: true,
        review_state: None,
        auto_approve: true,
    };
    let changed = |name, change| Case {
        name,
        change,
        ..usual
    };
    let cases = [
        changed("the name only looks close", |r| {
            r.name_verdict = NameVerdict::LookCloser
        }),
        changed("a different person is named", |r| {
            r.name_verdict = NameVerdict::NoMatch;
            r.found_name = "Water SAMPLE".into();
        }),
        changed("no name was found", |r| {
            r.name_verdict = NameVerdict::NotFound;
            r.found_name.clear();
        }),
        changed("the address is missing", |r| r.address_matched = false),
        changed("the scan failed", |r| {
            r.error = "no text was found in the document".into()
        }),
        changed("the bill has no date", |r| r.document_date = None),
        changed("the bill is more than 90 days old", |r| {
            r.document_date = days_ago(120)
        }),
        Case {
            name: "the host has no verified ID",
            identity: false,
            ..usual
        },
        Case {
            name: "the ID check is waiting for review",
            review_state: Some("pending"),
            ..usual
        },
        Case {
            name: "it is a deed",
            setup: Some("UPDATE app.property_proofs SET document_type = 'deed' WHERE id = $1"),
            ..usual
        },
        Case {
            name: "a company owns the home",
            setup: Some(
                "UPDATE app.property_proofs SET relationship = 'company_owner', owner_name = 'Jason Coawette' WHERE id = $1",
            ),
            ..usual
        },
        Case {
            name: "auto-approve is switched off",
            auto_approve: false,
            ..usual
        },
    ];
    for case in cases {
        let proof_id = f.submitted_proof(&street("Wait")).await;
        if case.identity {
            verify_identity(&f, host_of(&f, proof_id).await, case.review_state).await;
        }
        if let Some(statement) = case.setup {
            sqlx::query(statement)
                .bind(proof_id)
                .execute(&f.admin)
                .await
                .unwrap();
        }
        let mut result = clear_match(proof_id);
        (case.change)(&mut result);

        let approved = PostgresStore::new(f.pool.clone(), case.auto_approve)
            .record(&result)
            .await
            .unwrap();

        assert!(!approved, "{}", case.name);
        let waiting = state(&f, proof_id).await;
        assert_eq!(waiting.status, "submitted", "{}", case.name);
        assert!(!waiting.auto_approved, "{}", case.name);
        assert!(waiting.scanned, "{}", case.name);
    }
}

#[tokio::test]
async fn a_proof_decided_before_its_scan_is_left_alone() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let admin_id = f.admin_account().await;
    let proof_id = f.submitted_proof(&street("Early")).await;
    verify_identity(&f, host_of(&f, proof_id).await, None).await;
    f.reviews()
        .decide(
            admin_id,
            proof_id,
            proofs::REJECT,
            "The document is hard to read or cut off.",
        )
        .await
        .unwrap();

    assert!(!f.store.record(&clear_match(proof_id)).await.unwrap());

    let decided = state(&f, proof_id).await;
    assert_eq!(decided.status, "rejected");
    assert!(!decided.auto_approved);
    assert!(!decided.scanned);
}

#[tokio::test]
async fn the_app_role_cannot_mark_a_proof_approved_automatically() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let proof_id = f.submitted_proof(&street("Forge")).await;

    let forged =
        sqlx::query("UPDATE app.property_proofs SET auto_approved_at = now() WHERE id = $1")
            .bind(proof_id)
            .execute(&f.pool)
            .await;

    assert!(forged.is_err());
}
