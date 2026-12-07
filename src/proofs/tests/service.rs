use std::sync::Arc;

use uuid::Uuid;

use super::super::service::key_prefix;
use super::super::*;
use super::stubs::{ObjectsStub, StoreStub};

const MAX_DOCUMENT_BYTES: i64 = 15 << 20;

fn owned_by(owner: Uuid) -> StoreStub {
    StoreStub {
        owner,
        ..StoreStub::default()
    }
}

fn service(store: &Arc<StoreStub>, objects: &Arc<ObjectsStub>) -> ProofService {
    ProofService::new(store.clone(), Some(objects.clone()))
}

fn failure<T>(outcome: &Result<T, Error>) -> String {
    outcome
        .as_ref()
        .err()
        .map(Error::to_string)
        .unwrap_or_default()
}

#[tokio::test]
async fn upload_requests_are_checked() {
    let (host_id, listing_id) = (Uuid::new_v4(), Uuid::new_v4());
    let rejected = "document must be a PDF or image up to 15 MB";
    let cases = [
        (
            "pdf is accepted",
            owned_by(host_id),
            "application/pdf",
            1000,
            "",
        ),
        (
            "image is accepted",
            owned_by(host_id),
            "image/jpeg",
            1000,
            "",
        ),
        (
            "executables are refused",
            owned_by(host_id),
            "application/x-msdownload",
            1000,
            rejected,
        ),
        (
            "svg is refused",
            owned_by(host_id),
            "image/svg+xml",
            1000,
            rejected,
        ),
        (
            "empty file is refused",
            owned_by(host_id),
            "application/pdf",
            0,
            rejected,
        ),
        (
            "oversized file is refused",
            owned_by(host_id),
            "application/pdf",
            MAX_DOCUMENT_BYTES + 1,
            rejected,
        ),
        (
            "another host's listing is refused",
            owned_by(Uuid::new_v4()),
            "application/pdf",
            1000,
            "only the host can submit proof for this listing",
        ),
        (
            "missing listing is reported",
            StoreStub {
                missing_listing: true,
                ..StoreStub::default()
            },
            "application/pdf",
            1000,
            "listing not found",
        ),
    ];
    for (name, store, content_type, size, want) in cases {
        let outcome = service(&Arc::new(store), &Arc::default())
            .request_upload(host_id, listing_id, content_type, size)
            .await;
        assert_eq!(failure(&outcome), want, "{name}");
        if let Ok(ticket) = outcome {
            assert!(
                ticket
                    .object_key
                    .starts_with(&format!("property-proofs/{listing_id}/")),
                "{name}"
            );
            assert_eq!(ticket.expires_in, 300, "{name}");
            assert_eq!(ticket.max_bytes, MAX_DOCUMENT_BYTES, "{name}");
        }
    }
    let disabled = ProofService::new(Arc::new(owned_by(host_id)), None)
        .request_upload(host_id, listing_id, "application/pdf", 1000)
        .await;
    assert!(matches!(disabled, Err(Error::UploadsDisabled)));
}

#[tokio::test]
async fn submissions_are_checked_before_saving() {
    let (host_id, listing_id) = (Uuid::new_v4(), Uuid::new_v4());
    let valid = format!("{}{}.pdf", key_prefix(listing_id), Uuid::new_v4());
    let other_listing = format!("{}{}.pdf", key_prefix(Uuid::new_v4()), Uuid::new_v4());
    let traversal = format!("{}../{}.pdf", key_prefix(listing_id), Uuid::new_v4());
    let uploaded = || ObjectsStub::holding(500, "application/pdf");
    let nothing = ObjectsStub {
        missing: true,
        ..ObjectsStub::default()
    };
    let pending = StoreStub {
        save_pending: true,
        ..owned_by(host_id)
    };
    let rejected = "document must be a PDF or image up to 15 MB";
    let cases = [
        (
            "valid upload is saved",
            owned_by(host_id),
            uploaded(),
            DEED,
            &valid,
            "",
            1,
            1,
        ),
        (
            "unknown document type",
            owned_by(host_id),
            ObjectsStub::default(),
            "passport",
            &valid,
            "unknown document type",
            0,
            0,
        ),
        (
            "key from another listing",
            owned_by(host_id),
            ObjectsStub::default(),
            DEED,
            &other_listing,
            "invalid document key",
            0,
            0,
        ),
        (
            "path traversal in key",
            owned_by(host_id),
            ObjectsStub::default(),
            DEED,
            &traversal,
            "invalid document key",
            0,
            0,
        ),
        (
            "not the host",
            owned_by(Uuid::new_v4()),
            ObjectsStub::default(),
            DEED,
            &valid,
            "only the host can submit proof for this listing",
            0,
            0,
        ),
        (
            "nothing was uploaded",
            owned_by(host_id),
            nothing,
            DEED,
            &valid,
            "document has not been uploaded",
            0,
            0,
        ),
        (
            "wrong content type is deleted",
            owned_by(host_id),
            ObjectsStub::holding(500, "text/html"),
            DEED,
            &valid,
            rejected,
            0,
            1,
        ),
        (
            "oversized upload is deleted",
            owned_by(host_id),
            ObjectsStub::holding(MAX_DOCUMENT_BYTES + 1, "application/pdf"),
            DEED,
            &valid,
            rejected,
            0,
            1,
        ),
        (
            "pending proof surfaces as conflict",
            pending,
            uploaded(),
            DEED,
            &valid,
            "a proof is already waiting for review",
            1,
            1,
        ),
    ];
    for (name, store, objects, document_type, key, want, saved, removed) in cases {
        let (store, objects) = (Arc::new(store), Arc::new(objects));
        let outcome = service(&store, &objects)
            .submit(host_id, listing_id, document_type, key)
            .await;
        assert_eq!(failure(&outcome), want, "{name}");
        assert_eq!(store.saved.lock().unwrap().len(), saved, "{name}");
        assert_eq!(objects.removed.lock().unwrap().len(), removed, "{name}");
        if let Ok(proof) = outcome {
            assert_eq!(proof.status, SUBMITTED, "{name}");
            assert_eq!(proof.size_bytes, 500, "{name}");
            assert_ne!(&proof.object_key, key, "{name}");
            assert_eq!(
                *objects.copies.lock().unwrap(),
                [(key.to_string(), proof.object_key.clone())],
                "{name}"
            );
            assert_eq!(
                *objects.removed.lock().unwrap(),
                [key.to_string()],
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn decisions_are_checked() {
    let (admin_id, proof_id) = (Uuid::new_v4(), Uuid::new_v4());
    let long = "a".repeat(501);
    let reason_required = "a rejection needs a reason of 500 characters or fewer";
    let cases = [
        (
            "admin approves and any reason is dropped",
            true,
            APPROVE,
            "ignored",
            "",
            APPROVED,
            "",
        ),
        (
            "admin rejects with a reason",
            true,
            REJECT,
            "  Name does not match  ",
            "",
            REJECTED,
            "Name does not match",
        ),
        (
            "rejection without a reason",
            true,
            REJECT,
            "   ",
            reason_required,
            "",
            "",
        ),
        (
            "rejection reason too long",
            true,
            REJECT,
            long.as_str(),
            reason_required,
            "",
            "",
        ),
        (
            "unknown decision",
            true,
            "maybe",
            "",
            "decision must be approve or reject",
            "",
            "",
        ),
        (
            "non admin is refused before anything else",
            false,
            APPROVE,
            "",
            "admin access required",
            "",
            "",
        ),
    ];
    for (name, admin, decision, reason, want, status, stored) in cases {
        let store = Arc::new(StoreStub {
            admin,
            ..StoreStub::default()
        });
        let outcome = service(&store, &Arc::default())
            .decide(admin_id, proof_id, decision, reason)
            .await;
        assert_eq!(failure(&outcome), want, "{name}");
        let decided = store.decided.lock().unwrap();
        assert_eq!(
            (decided.0.as_str(), decided.1.as_str()),
            (status, stored),
            "{name}"
        );
    }
}

fn item(host_id: Uuid, object_key: &str, cover_key: &str) -> ReviewItem {
    ReviewItem {
        proof: Proof {
            host_id,
            object_key: object_key.to_owned(),
            ..Proof::default()
        },
        cover_key: cover_key.to_owned(),
        ..ReviewItem::default()
    }
}

fn reviewing(admin: bool, items: Vec<ReviewItem>) -> ProofService {
    let store = Arc::new(StoreStub {
        admin,
        items,
        ..StoreStub::default()
    });
    service(&store, &Arc::default())
}

#[tokio::test]
async fn listing_requires_admin_and_signs_links() {
    let admin_id = Uuid::new_v4();
    let items = vec![item(Uuid::new_v4(), "property-proofs/a/b.pdf", "")];

    let refused = reviewing(false, items.clone())
        .list_submitted(admin_id)
        .await;
    let listed = reviewing(true, items)
        .list_submitted(admin_id)
        .await
        .unwrap();

    assert!(matches!(refused, Err(Error::NotAdmin)));
    assert!(
        listed[0]
            .document_url
            .contains("download/property-proofs/a/b.pdf")
    );
}

#[tokio::test]
async fn review_items_carry_a_signed_cover_photo_only_when_the_listing_has_one() {
    let items = vec![
        item(
            Uuid::new_v4(),
            "property-proofs/a/b.pdf",
            "listings/a/cover.webp",
        ),
        item(Uuid::new_v4(), "property-proofs/c/d.pdf", ""),
    ];

    let listed = reviewing(true, items)
        .list_approved(Uuid::new_v4())
        .await
        .unwrap();

    assert!(
        listed[0]
            .cover_url
            .contains("download/listings/a/cover.webp")
    );
    assert_eq!(listed[1].cover_url, "");
}

#[tokio::test]
async fn review_items_flag_listings_the_reviewing_admin_hosts() {
    let admin_id = Uuid::new_v4();
    let items = vec![
        item(admin_id, "property-proofs/a/b.pdf", ""),
        item(Uuid::new_v4(), "property-proofs/c/d.pdf", ""),
    ];

    let listed = reviewing(true, items)
        .list_submitted(admin_id)
        .await
        .unwrap();

    assert!(listed[0].own_listing);
    assert!(!listed[1].own_listing);
}
