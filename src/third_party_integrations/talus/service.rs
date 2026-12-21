use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use super::super::signed_hooks::{self, Rejection};
use super::client::SANDBOX_ADDRESS;
use super::{
    ApiCredentials, Application, Contacts, Error, Gateway, Merchant, MerchantEvent, MerchantStore,
    OnFile, PaymentsState,
};

pub const RETURN_PATH: &str = "/hosting/payments";

#[derive(Clone, PartialEq, Eq)]
pub struct Settings {
    pub address: String,
    pub credentials: ApiCredentials,
    pub webhook_secret: String,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Settings")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("TALUS_ACCOUNT_ID, TALUS_SECRET_KEY and TALUS_WEBHOOK_SECRET must be set together")]
    HalfConfigured,
    #[error("TALUS_API_URL must be an https address")]
    UnsafeAddress,
}

pub fn settings_from_lookup(
    lookup: impl Fn(&str) -> String,
) -> Result<Option<Settings>, ConfigError> {
    let account_id = lookup("TALUS_ACCOUNT_ID").trim().to_owned();
    let secret_key = lookup("TALUS_SECRET_KEY").trim().to_owned();
    let webhook_secret = lookup("TALUS_WEBHOOK_SECRET").trim().to_owned();
    let set = [&account_id, &secret_key, &webhook_secret]
        .iter()
        .filter(|value| !value.is_empty())
        .count();
    if set == 0 {
        return Ok(None);
    }
    if set < 3 {
        return Err(ConfigError::HalfConfigured);
    }
    let address = match lookup("TALUS_API_URL").trim() {
        "" => SANDBOX_ADDRESS.to_owned(),
        given if given.starts_with("https://") => given.trim_end_matches('/').to_owned(),
        _ => return Err(ConfigError::UnsafeAddress),
    };
    Ok(Some(Settings {
        address,
        credentials: ApiCredentials {
            account_id,
            secret_key,
        },
        webhook_secret,
    }))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct EventData {
    object: String,
    payload: Option<Merchant>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Event {
    created_at: i64,
    event_type: String,
    data: EventData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Recorded,
    Ignored,
    Rejected(Rejection),
    Unreadable,
    Failed,
}

pub struct PaymentsService {
    gateway: Arc<dyn Gateway>,
    store: Arc<dyn MerchantStore>,
    contacts: Arc<dyn Contacts>,
    webhook_secret: Vec<u8>,
    return_url: String,
    now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl PaymentsService {
    pub fn new(
        gateway: Arc<dyn Gateway>,
        store: Arc<dyn MerchantStore>,
        contacts: Arc<dyn Contacts>,
        webhook_secret: &str,
        web_address: &str,
    ) -> Self {
        Self {
            gateway,
            store,
            contacts,
            webhook_secret: webhook_secret.as_bytes().to_vec(),
            return_url: format!("{}{RETURN_PATH}", web_address.trim_end_matches('/')),
            now: Box::new(Utc::now),
        }
    }

    pub fn set_clock(&mut self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        self.now = Box::new(now);
    }

    pub async fn status(&self, host_id: Uuid) -> Result<PaymentsState, Error> {
        Ok(self
            .store
            .merchant_for(host_id)
            .await?
            .map(|merchant| merchant.state())
            .unwrap_or_default())
    }

    async fn ensure_merchant(&self, host_id: Uuid) -> Result<Merchant, Error> {
        if let Some(merchant) = self.store.merchant_for(host_id).await? {
            return Ok(merchant);
        }
        let contact = self.contacts.contact(host_id).await?;
        if !contact.email.contains('@') {
            return Err(Error::ContactMissing);
        }
        let merchant = self.gateway.create_merchant(&contact).await?;
        self.store.keep(host_id, &merchant).await?;
        Ok(merchant)
    }

    pub async fn start(&self, host_id: Uuid) -> Result<String, Error> {
        let merchant = self.ensure_merchant(host_id).await?;
        if merchant.state() == PaymentsState::NeedsAttention
            && let Some(url) = self.gateway.review_link(&merchant.id).await?
        {
            return Ok(url);
        }
        self.gateway
            .onboarding_link(&merchant.id, &self.return_url)
            .await
    }

    pub async fn application(&self, host_id: Uuid) -> Result<(Application, OnFile), Error> {
        let saved = match self.store.merchant_for(host_id).await? {
            Some(merchant) => self.gateway.application(&merchant.id).await?,
            None => None,
        };
        let mut application = match saved {
            Some(application) => application,
            None => {
                let contact = self.contacts.contact(host_id).await?;
                let mut fresh = Application::default();
                fresh.owner_one.first_name = contact.first_name;
                fresh.owner_one.email = contact.email.clone();
                fresh.main_contact_person.email = contact.email;
                fresh
            }
        };
        let on_file = application.hide_secrets();
        Ok((application, on_file))
    }

    pub async fn save(
        &self,
        host_id: Uuid,
        application: &Application,
    ) -> Result<PaymentsState, Error> {
        application
            .validate()
            .map_err(|invalid| Error::Invalid(invalid.0))?;
        let merchant = self.ensure_merchant(host_id).await?;
        let updated = self
            .gateway
            .update_application(&merchant.id, &application.to_talus())
            .await?;
        let updated = Merchant {
            id: merchant.id,
            ..updated
        };
        self.store
            .record(&MerchantEvent {
                merchant: updated.clone(),
                sent_at: (self.now)(),
            })
            .await?;
        Ok(updated.state())
    }

    pub async fn receive(&self, timestamp: &str, signature: &str, body: &[u8]) -> Delivery {
        let signature = signature.trim().strip_prefix("sha256=").unwrap_or("");
        if let Err(rejection) = signed_hooks::verify(
            &self.webhook_secret,
            timestamp,
            [signature],
            body,
            (self.now)(),
        ) {
            return Delivery::Rejected(rejection);
        }
        let Ok(event) = serde_json::from_slice::<Event>(body) else {
            return Delivery::Unreadable;
        };
        let Some(merchant) = event.data.payload.filter(|merchant| {
            event.event_type.starts_with("merchant.")
                && event.data.object == "merchant"
                && !merchant.id.is_empty()
        }) else {
            return Delivery::Ignored;
        };
        let sent_at = DateTime::from_timestamp_millis(event.created_at).unwrap_or_else(&self.now);
        match self
            .store
            .record(&MerchantEvent { merchant, sent_at })
            .await
        {
            Ok(true) => Delivery::Recorded,
            Ok(false) => Delivery::Ignored,
            Err(error) => {
                tracing::error!(%error, "record payments merchant event");
                Delivery::Failed
            }
        }
    }
}
