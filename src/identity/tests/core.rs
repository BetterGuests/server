use std::sync::Arc;

use axum::http::HeaderMap;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::super::query::encode;
use super::super::*;

#[test]
fn only_an_admin_approval_reaches_verified() {
    for &from in State::ALL {
        for &action in Action::ALL {
            if transition(from, action).is_ok_and(|next| next == State::Verified) {
                assert!(
                    from == State::ManualReview
                        && matches!(action, Action::Approve | Action::AutoApprove),
                    "{action} from {from} reached verified"
                );
            }
        }
    }
}

#[test]
fn processing_failure_never_approves() {
    let next = transition(State::Processing, Action::ProcessError).expect("process error");
    assert_eq!(next, State::ManualReview);
}

#[test]
fn invalid_transitions_are_refused() {
    for (from, action) in [
        (State::NotStarted, Action::Approve),
        (State::AwaitingDocument, Action::Submit),
        (State::Processing, Action::Cancel),
        (State::Verified, Action::Upload),
        (State::Expired, Action::Start),
        (State::Revoked, Action::Approve),
    ] {
        assert!(
            matches!(transition(from, action), Err(Error::InvalidTransition(_))),
            "{action} from {from}"
        );
    }
}

#[test]
fn handoff_token_is_single_use_expiring_and_account_bound() {
    let (token, hash) = new_handoff_token().expect("token");
    assert!(token.len() >= 43);
    assert!(
        !hash
            .windows(token.len().min(hash.len()))
            .any(|window| window == token.as_bytes())
    );
    let (owner, stranger) = (Uuid::new_v4(), Uuid::new_v4());
    let now = Utc::now();
    let lifetime = TimeDelta::from_std(HANDOFF_LIFETIME).expect("lifetime");
    let mut handoff = Handoff {
        session_id: Uuid::new_v4(),
        account_id: owner,
        hash,
        expires_at: now + lifetime,
        used_at: None,
    };

    handoff.redeemable(&token, owner, now).expect("owner");
    assert!(matches!(
        handoff.redeemable(&token, stranger, now),
        Err(Error::HandoffAccount)
    ));
    assert!(matches!(
        handoff.redeemable(&format!("{token}x"), owner, now),
        Err(Error::HandoffInvalid)
    ));
    assert!(matches!(
        handoff.redeemable(&token, owner, now + lifetime),
        Err(Error::HandoffInvalid)
    ));
    handoff.used_at = Some(now);
    assert!(matches!(
        handoff.redeemable(&token, owner, now),
        Err(Error::HandoffInvalid)
    ));
}

#[tokio::test]
async fn service_signatures() {
    let secret = b"0123456789abcdef0123456789abcdef";
    let account = Uuid::new_v4();
    let body = br#"{"document_type":"passport"}"#;
    let now = Utc::now();
    let clock = Arc::new(std::sync::Mutex::new(now));
    let read = clock.clone();
    let verifier = Verifier::new(secret)
        .expect("verifier")
        .with_clock(move || *read.lock().expect("clock"));
    let path = "/internal/v1/sessions";
    let signed = || {
        let mut headers = HeaderMap::new();
        sign(&mut headers, "POST", path, secret, account, body, now).expect("sign");
        headers
    };

    let good = signed();
    let verified = verifier.verify("POST", path, &good, body).await;
    assert_eq!(verified.expect("valid request"), account);
    assert!(matches!(
        verifier.verify("POST", path, &good, body).await,
        Err(Error::BadSignature)
    ));
    assert!(
        verifier
            .verify("POST", path, &signed(), br#"{"document_type":"license"}"#)
            .await
            .is_err(),
        "a changed body must be refused"
    );
    let mut swapped = signed();
    swapped.insert(
        HEADER_ACCOUNT,
        Uuid::new_v4().to_string().parse().expect("header"),
    );
    assert!(verifier.verify("POST", path, &swapped, body).await.is_err());
    let base = "/internal/v1/sessions/x/documents/back?document_type=drivers_license";
    let mut upload = HeaderMap::new();
    sign(
        &mut upload,
        "PUT",
        &format!("{base}&issuing_region=TX"),
        secret,
        account,
        &[],
        now,
    )
    .expect("sign");
    assert!(
        verifier
            .verify("PUT", &format!("{base}&issuing_region=CA"), &upload, &[])
            .await
            .is_err(),
        "a changed query must be refused"
    );
    let stale = signed();
    *clock.lock().expect("clock") = now + TimeDelta::minutes(3);
    assert!(verifier.verify("POST", path, &stale, body).await.is_err());
    assert!(matches!(
        Verifier::new(b"short"),
        Err(Error::WeakServiceSecret)
    ));
}

#[tokio::test]
async fn requests_signed_by_the_previous_server_still_verify() {
    let secret = b"fixed-vector-secret-0123456789abcdef";
    let account = Uuid::parse_str("6f0f4b1e-2c3d-4a5b-8c9d-0e1f2a3b4c5d").expect("account");
    let signed_at = DateTime::from_timestamp(1_798_000_000, 0).expect("time");
    let session = "/internal/v1/sessions/11111111-2222-3333-4444-555555555555";
    let upload = format!(
        "{session}/documents/back?{}",
        encode(&[
            ("issuing_region", "TX"),
            ("document_type", "drivers_license")
        ])
    );
    let submit = format!(
        "{session}/submit?{}",
        encode(&[
            ("issuing_region", "AZ"),
            ("barcode", "skip"),
            ("account_first", "Ana Mar\u{ed}a ~_-.*"),
            ("account_last", "O'Neil+Lee & Co/=?#%;"),
        ])
    );
    assert_eq!(
        submit,
        format!(
            "{session}/submit?account_first=Ana+Mar%C3%ADa+~_-.%2A&account_last=O%27Neil%2BLee+%26+Co%2F%3D%3F%23%25%3B&barcode=skip&issuing_region=AZ"
        )
    );
    let photo: &[u8] = &[0xFF, 0xD8, 0xFF, 0x00, 0x01];
    for (method, target, body, nonce, signature) in [
        (
            "GET",
            "/internal/v1/status",
            &[][..],
            "54fd57eb-9485-4054-b691-5976ef92e041",
            "da8f0e3dbe9cb32ddb4f39eee8daffdd54b72fa44f44ba86fb547aa58840459e",
        ),
        (
            "PUT",
            upload.as_str(),
            photo,
            "9adc1fe1-dd0e-47e5-afba-2c5631d0a691",
            "dc84297c5e172b2d9ba76959c8c2f151c387347fb8f692f569d19134647cc33f",
        ),
        (
            "POST",
            submit.as_str(),
            &[][..],
            "ae33534e-c2ee-43f2-9362-1ff63c4a216e",
            "a51c9c0e04c2f91a52afda4624d1b230f5dba6dd8a1486b47321559e011e9fa7",
        ),
    ] {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (HEADER_TIMESTAMP, "1798000000".to_owned()),
            (HEADER_ACCOUNT, account.to_string()),
            (HEADER_NONCE, nonce.to_owned()),
            (HEADER_SIGNATURE, signature.to_owned()),
        ] {
            headers.insert(name, value.parse().expect("header"));
        }
        let verifier = Verifier::new(secret)
            .expect("verifier")
            .with_clock(move || signed_at);
        let verified = verifier.verify(method, target, &headers, body).await;
        assert_eq!(verified.expect(target), account);
    }
}
