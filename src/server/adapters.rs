use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use crate::accounts::PostgresAccountStore;
use crate::auth::ClerkUsers;
use crate::bookings;
use crate::guest_tier;
use crate::host_billing;
use crate::listings;
use crate::nearby;
use crate::object_store;
use crate::profiles;
use crate::trust;
use crate::verification::{CurrentChecker, CurrentVerifier};

pub struct Verified(pub Arc<CurrentVerifier>);

#[async_trait]
impl guest_tier::VerificationChecker for Verified {
    async fn current_verification_id(&self, account_id: Uuid) -> anyhow::Result<Option<Uuid>> {
        Ok(self.0.current_verification_id(account_id).await?)
    }
}

#[async_trait]
impl listings::HostVerifier for Verified {
    async fn current_verification_id(
        &self,
        account_id: Uuid,
    ) -> Result<Option<Uuid>, listings::BoxError> {
        Ok(self.0.current_verification_id(account_id).await?)
    }
}

pub struct BookingHostFees(pub host_billing::Service);

#[async_trait]
impl bookings::HostFees for BookingHostFees {
    async fn charge(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        base_cents: i64,
        currency: &str,
    ) -> anyhow::Result<()> {
        Ok(self
            .0
            .charge(host_id, booking_id, base_cents, currency)
            .await?)
    }
}

pub struct ClerkPhones {
    pub accounts: PostgresAccountStore,
    pub clerk: Arc<ClerkUsers>,
}

#[async_trait]
impl trust::PhoneSource for ClerkPhones {
    async fn verified_phone(&self, account_id: Uuid) -> anyhow::Result<String> {
        let clerk_user_id = self.accounts.clerk_user_id(account_id).await?;
        if clerk_user_id.is_empty() {
            return Ok(String::new());
        }
        Ok(self.clerk.verified_phone(&clerk_user_id).await?)
    }
}

pub struct ListingLocations(pub Arc<dyn listings::PublishedListingReader>);

#[async_trait]
impl nearby::LocationReader for ListingLocations {
    async fn location(&self, listing_id: Uuid) -> Result<nearby::Point, nearby::Error> {
        match self.0.get_published(listing_id).await {
            Ok(listing) => Ok(nearby::Point {
                latitude: listing.location.latitude,
                longitude: listing.location.longitude,
            }),
            Err(listings::Error::ListingNotFound) => Err(nearby::Error::ListingNotFound),
            Err(error) => Err(nearby::Error::Other(error.to_string())),
        }
    }
}

pub struct BannerObjects(pub Arc<dyn object_store::Store>);

#[async_trait]
impl profiles::ObjectStore for BannerObjects {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> anyhow::Result<String> {
        Ok(self
            .0
            .presign_upload(key, content_type, size_bytes, expires)
            .await?)
    }

    async fn presign_download(&self, key: &str, expires: Duration) -> anyhow::Result<String> {
        Ok(self.0.presign_download(key, expires).await?)
    }

    async fn stat(&self, key: &str) -> anyhow::Result<profiles::ObjectInfo> {
        let info = self.0.stat(key).await?;
        Ok(profiles::ObjectInfo {
            size: info.size,
            content_type: info.content_type,
        })
    }

    async fn remove(&self, key: &str) -> anyhow::Result<()> {
        Ok(self.0.remove(key).await?)
    }
}
