use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use crate::accounts::PostgresAccountStore;
use crate::auth::{BoxError, ClerkUsers};
use crate::bookings;
use crate::direct_checkout;
use crate::guest_tier;
use crate::host_billing;
use crate::identity_proxy;
use crate::listings;
use crate::manual_id;
use crate::nearby;
use crate::notifications::{AccountEmails, EmailAddresses as _};
use crate::object_store;
use crate::profiles;
use crate::third_party_integrations::pms::GuestDetails;
use crate::third_party_integrations::{channex, talus};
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

    async fn ready(&self, host_id: Uuid) -> anyhow::Result<bool> {
        let summary = self.0.summary(host_id).await?;
        Ok(summary.has_card && !summary.on_hold)
    }
}

#[async_trait]
pub trait SignInIds: Send + Sync {
    async fn clerk_user_id(&self, account_id: Uuid) -> Result<String, BoxError>;
}

#[async_trait]
impl SignInIds for PostgresAccountStore {
    async fn clerk_user_id(&self, account_id: Uuid) -> Result<String, BoxError> {
        Ok(PostgresAccountStore::clerk_user_id(self, account_id).await?)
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

#[async_trait]
pub trait LegalNames: Send + Sync {
    async fn legal_name_of(&self, clerk_user_id: &str) -> anyhow::Result<(String, String)>;
}

#[async_trait]
impl LegalNames for ClerkUsers {
    async fn legal_name_of(&self, clerk_user_id: &str) -> anyhow::Result<(String, String)> {
        Ok(self.legal_name(clerk_user_id).await?)
    }
}

pub struct AccountLegalNames {
    pub accounts: Arc<dyn SignInIds>,
    pub fetcher: Arc<dyn LegalNames>,
}

#[async_trait]
impl identity_proxy::NameSource for AccountLegalNames {
    async fn legal_name(&self, account_id: Uuid) -> anyhow::Result<(String, String)> {
        let clerk_user_id = self
            .accounts
            .clerk_user_id(account_id)
            .await
            .map_err(|error| anyhow::anyhow!("find sign in identity: {error}"))?;
        self.fetcher.legal_name_of(&clerk_user_id).await
    }
}

pub struct AccountContacts {
    pub accounts: PostgresAccountStore,
    pub clerk: Arc<ClerkUsers>,
}

#[async_trait]
impl direct_checkout::GuestContacts for AccountContacts {
    async fn contact(&self, account_id: Uuid) -> anyhow::Result<GuestDetails> {
        let clerk_user_id = self.accounts.clerk_user_id(account_id).await?;
        if clerk_user_id.is_empty() {
            return Ok(GuestDetails::default());
        }
        let found = self.clerk.contact_details(&clerk_user_id).await?;
        Ok(GuestDetails {
            first_name: found.first_name,
            last_name: found.last_name,
            email: found.email,
            phone: found.phone,
        })
    }
}

pub struct ManualCheckEmails(pub AccountEmails);

#[async_trait]
impl manual_id::EmailLookup for ManualCheckEmails {
    async fn verified_email(&self, account_id: Uuid) -> Result<String, BoxError> {
        self.0.verified_email(account_id).await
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

#[async_trait]
impl talus::Contacts for AccountContacts {
    async fn contact(&self, host_id: Uuid) -> Result<talus::HostContact, talus::Error> {
        let found = direct_checkout::GuestContacts::contact(self, host_id)
            .await
            .map_err(|error| talus::Error::Other(error.into()))?;
        Ok(talus::HostContact {
            email: found.email,
            first_name: found.first_name,
        })
    }
}

pub struct ChannelListings(pub Arc<listings::ListingService>);

#[async_trait]
impl channex::Listings for ChannelListings {
    async fn facts(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<channex::ListingFacts, channex::Error> {
        let setup = self
            .0
            .setup(host_id, listing_id)
            .await
            .map_err(|error| match error {
                listings::Error::ListingNotFound => channex::Error::ListingNotFound,
                other => channex::Error::Other(other.into()),
            })?;
        Ok(channex::ListingFacts {
            title: setup.title,
            city: setup.city,
            max_guests: setup.max_guests,
            nightly_cents: setup.nightly_price_cents,
            ..channex::ListingFacts::default()
        })
    }
}
