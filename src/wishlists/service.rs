use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use uuid::Uuid;

use super::{
    Draft, Error, MAX_NAME_RUNES, MAX_STAYS_PER_WISHLIST, MAX_WISHLISTS, SavedStay, Shelf, Stay,
    Store, Upload, Wishlist,
};

pub struct WishlistService {
    store: Arc<dyn Store>,
    pub(super) now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl WishlistService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            store,
            now: Arc::new(Utc::now),
        }
    }

    fn current_time(&self) -> DateTime<Utc> {
        to_stored_precision((self.now)())
    }
}

#[async_trait]
impl Shelf for WishlistService {
    async fn list(&self, owner_id: Uuid) -> Result<Vec<Wishlist>, Error> {
        self.store.list(owner_id).await
    }

    async fn save(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        draft: Draft,
    ) -> Result<(Wishlist, bool), Error> {
        if wishlist_id.is_nil() {
            return Err(Error::InvalidWishlist);
        }
        let name = valid_name(clean_name(&draft.name))?;
        if draft.stays.len() > MAX_STAYS_PER_WISHLIST {
            return Err(Error::WishlistFull);
        }
        let now = self.current_time();
        let count = draft.stays.len();
        let mut stays = Vec::with_capacity(count);
        let mut seen = HashSet::with_capacity(count);
        for (index, saved) in draft.stays.iter().enumerate() {
            if saved.listing_id.is_nil() {
                return Err(Error::InvalidWishlist);
            }
            if !seen.insert(saved.listing_id) {
                continue;
            }
            let in_list_order = steps_before(now, count - 1 - index);
            stays.push(Stay {
                listing_id: saved.listing_id,
                saved_at: past_time_or(saved.saved_at, in_list_order, now),
                available: false,
            });
        }
        let wishlist = Wishlist {
            id: wishlist_id,
            name,
            created_at: past_time_or(draft.created_at, now, now),
            stays,
        };
        self.store.save(owner_id, wishlist).await
    }

    async fn rename(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        name: &str,
    ) -> Result<Wishlist, Error> {
        let cleaned = valid_name(clean_name(name))?;
        self.store.rename(owner_id, wishlist_id, &cleaned).await
    }

    async fn delete(&self, owner_id: Uuid, wishlist_id: Uuid) -> Result<(), Error> {
        self.store.delete(owner_id, wishlist_id).await
    }

    async fn add_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        saved: SavedStay,
    ) -> Result<Wishlist, Error> {
        let now = self.current_time();
        let stay = Stay {
            listing_id: saved.listing_id,
            saved_at: past_time_or(saved.saved_at, now, now),
            available: false,
        };
        self.store.add_stay(owner_id, wishlist_id, stay).await
    }

    async fn remove_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(), Error> {
        self.store
            .remove_stay(owner_id, wishlist_id, listing_id)
            .await
    }

    async fn remove_everywhere(&self, owner_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        self.store.remove_everywhere(owner_id, listing_id).await
    }

    async fn import(&self, owner_id: Uuid, uploads: Vec<Upload>) -> Result<Vec<Wishlist>, Error> {
        if uploads.is_empty() {
            return Err(Error::InvalidWishlist);
        }
        if uploads.len() > MAX_WISHLISTS {
            return Err(Error::TooManyWishlists);
        }
        let now = self.current_time();
        let mut wishlists = Vec::with_capacity(uploads.len());
        let mut seen = HashSet::with_capacity(uploads.len());
        for (position, upload) in uploads.iter().enumerate() {
            if upload.id.is_nil() || !seen.insert(upload.id) {
                return Err(Error::InvalidWishlist);
            }
            let name = valid_name(shorten_name(clean_name(&upload.name)))?;
            let stays = uploaded_stays(&upload.listing_ids, now)?;
            wishlists.push(Wishlist {
                id: upload.id,
                name,
                created_at: steps_before(now, position),
                stays,
            });
        }
        self.store.import(owner_id, wishlists).await
    }
}

fn uploaded_stays(listing_ids: &[Uuid], now: DateTime<Utc>) -> Result<Vec<Stay>, Error> {
    if listing_ids.len() > MAX_STAYS_PER_WISHLIST {
        return Err(Error::WishlistFull);
    }
    let mut stays = Vec::with_capacity(listing_ids.len());
    let mut seen = HashSet::with_capacity(listing_ids.len());
    for (index, listing_id) in listing_ids.iter().copied().enumerate() {
        if listing_id.is_nil() {
            return Err(Error::InvalidWishlist);
        }
        if !seen.insert(listing_id) {
            continue;
        }
        stays.push(Stay {
            listing_id,
            saved_at: steps_before(now, listing_ids.len() - 1 - index),
            available: false,
        });
    }
    Ok(stays)
}

fn steps_before(now: DateTime<Utc>, steps: usize) -> DateTime<Utc> {
    now - TimeDelta::microseconds(steps as i64)
}

fn to_stored_precision(time: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(time.timestamp_micros()).unwrap_or(time)
}

fn is_unset(time: DateTime<Utc>) -> bool {
    NaiveDate::from_ymd_opt(1, 1, 1)
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .is_some_and(|zero| time.naive_utc() == zero)
}

fn past_time_or(
    claimed: Option<DateTime<Utc>>,
    fallback: DateTime<Utc>,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    match claimed {
        Some(claimed) if !is_unset(claimed) => {
            if claimed > now {
                now
            } else {
                to_stored_precision(claimed)
            }
        }
        _ => fallback,
    }
}

fn clean_name(name: &str) -> String {
    let visible: String = name
        .chars()
        .filter(|letter| !letter.is_control() || letter.is_whitespace())
        .collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shorten_name(name: String) -> String {
    if name.chars().count() <= MAX_NAME_RUNES {
        return name;
    }
    let shortened: String = name.chars().take(MAX_NAME_RUNES).collect();
    shortened.trim().to_owned()
}

fn valid_name(name: String) -> Result<String, Error> {
    if name.is_empty() || name.chars().count() > MAX_NAME_RUNES {
        return Err(Error::InvalidName);
    }
    Ok(name)
}
