use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use uuid::Uuid;

use super::super::*;

#[derive(Default)]
struct Recorded {
    saved: Wishlist,
    imported: Option<Vec<Wishlist>>,
    renamed: String,
    added: Stay,
}

#[derive(Default)]
struct RecordingStore(Mutex<Recorded>);

#[async_trait]
impl Store for RecordingStore {
    async fn list(&self, _: Uuid) -> Result<Vec<Wishlist>, Error> {
        unimplemented!()
    }

    async fn save(&self, _: Uuid, wishlist: Wishlist) -> Result<(Wishlist, bool), Error> {
        self.0.lock().unwrap().saved = wishlist.clone();
        Ok((wishlist, true))
    }

    async fn rename(&self, _: Uuid, _: Uuid, name: &str) -> Result<Wishlist, Error> {
        self.0.lock().unwrap().renamed = name.to_owned();
        Ok(Wishlist::default())
    }

    async fn delete(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        unimplemented!()
    }

    async fn add_stay(&self, _: Uuid, _: Uuid, stay: Stay) -> Result<Wishlist, Error> {
        self.0.lock().unwrap().added = stay;
        Ok(Wishlist::default())
    }

    async fn remove_stay(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), Error> {
        unimplemented!()
    }

    async fn remove_everywhere(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        unimplemented!()
    }

    async fn import(&self, _: Uuid, wishlists: Vec<Wishlist>) -> Result<Vec<Wishlist>, Error> {
        self.0.lock().unwrap().imported = Some(wishlists.clone());
        Ok(wishlists)
    }
}

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
}

fn new_service() -> (WishlistService, Arc<RecordingStore>) {
    let store = Arc::new(RecordingStore::default());
    let mut service = WishlistService::new(store.clone());
    service.now = Arc::new(fixed_now);
    (service, store)
}

#[tokio::test]
async fn names_are_tidied_and_bounded() {
    let fifty = "é".repeat(50);
    let cases = [
        (
            "spaces collapse",
            "  Lake \n\t trips  ".to_owned(),
            Some("Lake trips".to_owned()),
        ),
        (
            "control characters are dropped",
            "Lake\u{0} trips\u{7}".to_owned(),
            Some("Lake trips".to_owned()),
        ),
        ("fifty letters fit", fifty.clone(), Some(fifty)),
        ("fifty one letters are refused", "a".repeat(51), None),
        ("blank is refused", " \n ".to_owned(), None),
    ];
    for (name, given, want) in cases {
        let (service, store) = new_service();
        let outcome = service.rename(Uuid::new_v4(), Uuid::new_v4(), &given).await;
        match &want {
            Some(_) => assert!(outcome.is_ok(), "{name}: {outcome:?}"),
            None => assert!(matches!(outcome, Err(Error::InvalidName)), "{name}"),
        }
        assert_eq!(
            store.0.lock().unwrap().renamed,
            want.unwrap_or_default(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn save_keeps_past_times_and_refuses_future_ones() {
    let (service, store) = new_service();
    let earlier = fixed_now() - TimeDelta::hours(1);
    let later = fixed_now() + TimeDelta::hours(1);
    let (kept, ahead) = (Uuid::new_v4(), Uuid::new_v4());
    let stay = |listing_id, saved_at| SavedStay {
        listing_id,
        saved_at,
    };
    service
        .save(
            Uuid::new_v4(),
            Uuid::new_v4(),
            Draft {
                name: "Lake".to_owned(),
                created_at: Some(later),
                stays: vec![
                    stay(kept, Some(earlier)),
                    stay(ahead, Some(later)),
                    stay(kept, None),
                ],
            },
        )
        .await
        .unwrap();
    let saved = store.0.lock().unwrap().saved.clone();
    assert_eq!(saved.created_at, fixed_now());
    assert_eq!(saved.stays.len(), 2);
    assert_eq!(saved.stays[0].saved_at, earlier);
    assert_eq!(saved.stays[1].saved_at, fixed_now());
}

#[tokio::test]
async fn adding_a_stay_without_a_time_uses_now() {
    let (service, store) = new_service();
    service
        .add_stay(
            Uuid::new_v4(),
            Uuid::new_v4(),
            SavedStay {
                listing_id: Uuid::new_v4(),
                saved_at: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(store.0.lock().unwrap().added.saved_at, fixed_now());
}

#[tokio::test]
async fn import_keeps_the_uploaded_order() {
    let (service, store) = new_service();
    let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
    service
        .import(
            Uuid::new_v4(),
            vec![
                Upload {
                    id: Uuid::new_v4(),
                    name: "a".repeat(80),
                    listing_ids: vec![first, second, first],
                },
                Upload {
                    id: Uuid::new_v4(),
                    name: "Older".to_owned(),
                    listing_ids: Vec::new(),
                },
            ],
        )
        .await
        .unwrap();
    let imported = store.0.lock().unwrap().imported.clone().unwrap();
    let (newest, older) = (&imported[0], &imported[1]);
    assert!(newest.created_at > older.created_at);
    assert_eq!(newest.name.len(), MAX_NAME_RUNES);
    assert_eq!(newest.stays.len(), 2);
    assert_eq!(newest.stays[0].listing_id, first);
    assert!(newest.stays[1].saved_at > newest.stays[0].saved_at);
}

#[tokio::test]
async fn import_refuses_bad_uploads() {
    let upload = |id, name: &str, listing_ids| Upload {
        id,
        name: name.to_owned(),
        listing_ids,
    };
    let repeated = Uuid::new_v4();
    let cases = [
        ("nothing", Vec::new(), "that wishlist is not valid"),
        (
            "missing id",
            vec![upload(Uuid::nil(), "Lake", Vec::new())],
            "that wishlist is not valid",
        ),
        (
            "repeated id",
            vec![
                upload(repeated, "Lake", Vec::new()),
                upload(repeated, "Hill", Vec::new()),
            ],
            "that wishlist is not valid",
        ),
        (
            "blank name",
            vec![upload(Uuid::new_v4(), "", Vec::new())],
            "give your wishlist a name of 50 characters or fewer",
        ),
        (
            "too many lists",
            vec![Upload::default(); MAX_WISHLISTS + 1],
            "you can keep up to 100 wishlists",
        ),
        (
            "too many stays",
            vec![upload(
                Uuid::new_v4(),
                "Lake",
                vec![Uuid::nil(); MAX_STAYS_PER_WISHLIST + 1],
            )],
            "a wishlist can hold up to 500 stays",
        ),
        (
            "empty listing id",
            vec![upload(Uuid::new_v4(), "Lake", vec![Uuid::nil()])],
            "that wishlist is not valid",
        ),
    ];
    for (name, uploads, want) in cases {
        let (service, store) = new_service();
        let error = service
            .import(Uuid::new_v4(), uploads)
            .await
            .expect_err(name);
        assert_eq!(error.to_string(), want, "{name}");
        assert!(store.0.lock().unwrap().imported.is_none(), "{name}");
    }
}
