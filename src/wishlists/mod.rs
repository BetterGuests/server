mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::web;

pub use http::{
    add_wishlist_stay, delete_wishlist, import_wishlists, list_wishlists, remove_stay_everywhere,
    remove_wishlist_stay, rename_wishlist, save_wishlist,
};
pub use service::WishlistService;
pub use store::PostgresWishlistStore;

pub const MAX_NAME_RUNES: usize = 50;
pub const MAX_WISHLISTS: usize = 100;
pub const MAX_STAYS_PER_WISHLIST: usize = 500;
const MAX_REQUEST_BODY_BYTES: usize = 3 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("that wishlist is not valid")]
    InvalidWishlist,
    #[error("give your wishlist a name of 50 characters or fewer")]
    InvalidName,
    #[error("that wishlist was not found")]
    WishlistNotFound,
    #[error("that stay was not found")]
    ListingNotFound,
    #[error("you can keep up to 100 wishlists")]
    TooManyWishlists,
    #[error("a wishlist can hold up to 500 stays")]
    WishlistFull,
    #[error("{0}: {1}")]
    Database(String, #[source] sqlx::Error),
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Stay {
    pub listing_id: Uuid,
    #[serde(serialize_with = "web::rfc3339")]
    pub saved_at: DateTime<Utc>,
    pub available: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Wishlist {
    pub id: Uuid,
    pub name: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    pub stays: Vec<Stay>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SavedStay {
    #[serde(deserialize_with = "web::null_as_default")]
    pub listing_id: Uuid,
    #[serde(deserialize_with = "timestamp")]
    pub saved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Draft {
    #[serde(deserialize_with = "web::null_as_default")]
    pub name: String,
    #[serde(deserialize_with = "timestamp")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "objects")]
    pub stays: Vec<SavedStay>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Upload {
    #[serde(deserialize_with = "web::null_as_default")]
    pub id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    pub name: String,
    #[serde(deserialize_with = "identifiers")]
    pub listing_ids: Vec<Uuid>,
}

fn timestamp<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DateTime<Utc>>, D::Error> {
    let Some(text) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let strict = text.as_bytes().get(10) == Some(&b'T')
        && !text.ends_with('z')
        && text.get(17..19) != Some("60");
    DateTime::parse_from_rfc3339(&text)
        .ok()
        .filter(|_| strict)
        .map(|parsed| Some(parsed.with_timezone(&Utc)))
        .ok_or_else(|| serde::de::Error::custom("invalid timestamp"))
}

fn objects<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    Option::<Vec<serde_json::Value>>::deserialize(deserializer)?
        .unwrap_or_default()
        .into_iter()
        .map(|value| match value {
            serde_json::Value::Null => Ok(T::default()),
            serde_json::Value::Object(_) => {
                serde_json::from_value(value).map_err(serde::de::Error::custom)
            }
            _ => Err(serde::de::Error::custom("expected an object")),
        })
        .collect()
}

fn identifiers<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Uuid>, D::Error> {
    Ok(Option::<Vec<Option<Uuid>>>::deserialize(deserializer)?
        .unwrap_or_default()
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect())
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn list(&self, owner_id: Uuid) -> Result<Vec<Wishlist>, Error>;
    async fn save(&self, owner_id: Uuid, wishlist: Wishlist) -> Result<(Wishlist, bool), Error>;
    async fn rename(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        name: &str,
    ) -> Result<Wishlist, Error>;
    async fn delete(&self, owner_id: Uuid, wishlist_id: Uuid) -> Result<(), Error>;
    async fn add_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        stay: Stay,
    ) -> Result<Wishlist, Error>;
    async fn remove_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(), Error>;
    async fn remove_everywhere(&self, owner_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
    async fn import(
        &self,
        owner_id: Uuid,
        wishlists: Vec<Wishlist>,
    ) -> Result<Vec<Wishlist>, Error>;
}

#[async_trait]
pub trait Shelf: Send + Sync {
    async fn list(&self, owner_id: Uuid) -> Result<Vec<Wishlist>, Error>;
    async fn save(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        draft: Draft,
    ) -> Result<(Wishlist, bool), Error>;
    async fn rename(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        name: &str,
    ) -> Result<Wishlist, Error>;
    async fn delete(&self, owner_id: Uuid, wishlist_id: Uuid) -> Result<(), Error>;
    async fn add_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        stay: SavedStay,
    ) -> Result<Wishlist, Error>;
    async fn remove_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(), Error>;
    async fn remove_everywhere(&self, owner_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
    async fn import(&self, owner_id: Uuid, uploads: Vec<Upload>) -> Result<Vec<Wishlist>, Error>;
}

#[cfg(test)]
mod tests;
