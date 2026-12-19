use async_trait::async_trait;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

use super::{BoxError, ClerkConfig};

pub(super) const API_URL: &str = "https://api.clerk.com/v1";
const API_VERSION: &str = "2026-05-12";
const MAX_NAME_PART_CHARS: usize = 40;
const MAX_PHOTO_URL_BYTES: usize = 2000;
const VERIFIED: &str = "verified";

#[derive(Debug, thiserror::Error)]
pub enum ClerkError {
    #[error("clerk user has no name")]
    NoDisplayName,
    #[error("clerk user has no verified primary email")]
    NoVerifiedEmail,
    #[error("fetch clerk user: {0}")]
    Api(BoxError),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountSignIn {
    pub can_delete: bool,
    pub emails: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PublicProfile {
    pub display_name: String,
    pub avatar_url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct Verification {
    status: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct Contact {
    id: String,
    email_address: String,
    phone_number: String,
    verification: Option<Verification>,
}

impl Contact {
    fn verified(&self) -> bool {
        self.verification
            .as_ref()
            .is_some_and(|verification| verification.status == VERIFIED)
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ContactDetails {
    pub first_name: String,
    pub last_name: String,
    pub email: String,
    pub phone: String,
}

impl std::fmt::Debug for ContactDetails {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ContactDetails([redacted])")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct User {
    first_name: Option<String>,
    last_name: Option<String>,
    image_url: Option<String>,
    has_image: bool,
    primary_email_address_id: Option<String>,
    primary_phone_number_id: Option<String>,
    email_addresses: Vec<Contact>,
    phone_numbers: Vec<Contact>,
    delete_self_enabled: bool,
}

#[async_trait]
pub(super) trait UserApi: Send + Sync {
    async fn get(&self, clerk_user_id: &str) -> Result<User, BoxError>;
    async fn delete(&self, clerk_user_id: &str) -> Result<(), BoxError>;
}

struct HttpUsers {
    client: reqwest::Client,
    secret_key: String,
}

impl HttpUsers {
    fn request(
        &self,
        method: Method,
        clerk_user_id: &str,
    ) -> Result<reqwest::RequestBuilder, BoxError> {
        let mut url = url::Url::parse(API_URL)?;
        url.path_segments_mut()
            .map_err(|()| "invalid clerk URL")?
            .push("users")
            .push(clerk_user_id);
        Ok(self
            .client
            .request(method, url)
            .bearer_auth(&self.secret_key)
            .header("Clerk-API-Version", API_VERSION))
    }
}

#[async_trait]
impl UserApi for HttpUsers {
    async fn get(&self, clerk_user_id: &str) -> Result<User, BoxError> {
        let response = self
            .request(Method::GET, clerk_user_id)?
            .send()
            .await?
            .error_for_status()?;
        Ok(response.json().await?)
    }

    async fn delete(&self, clerk_user_id: &str) -> Result<(), BoxError> {
        let response = self.request(Method::DELETE, clerk_user_id)?.send().await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        response.error_for_status()?;
        Ok(())
    }
}

pub struct ClerkUsers {
    api: Box<dyn UserApi>,
}

impl ClerkUsers {
    pub fn new(config: &ClerkConfig) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !config.secret_key.is_empty(),
            "clerk secret key is required"
        );
        Ok(Self {
            api: Box::new(HttpUsers {
                client: reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(30))
                    .build()?,
                secret_key: config.secret_key.clone(),
            }),
        })
    }

    async fn user(&self, clerk_user_id: &str) -> Result<User, ClerkError> {
        self.api.get(clerk_user_id).await.map_err(ClerkError::Api)
    }

    pub async fn sign_in(&self, clerk_user_id: &str) -> Result<AccountSignIn, ClerkError> {
        let user = self.user(clerk_user_id).await?;
        Ok(AccountSignIn {
            can_delete: user.delete_self_enabled,
            emails: user
                .email_addresses
                .into_iter()
                .filter(Contact::verified)
                .map(|address| address.email_address)
                .collect(),
        })
    }

    pub async fn remove(&self, clerk_user_id: &str) -> Result<(), BoxError> {
        self.api
            .delete(clerk_user_id)
            .await
            .map_err(|error| format!("delete clerk user: {error}").into())
    }

    pub async fn public_profile(&self, clerk_user_id: &str) -> Result<PublicProfile, ClerkError> {
        let user = self.user(clerk_user_id).await?;
        let display_name = public_name(
            user.first_name.as_deref().unwrap_or_default(),
            user.last_name.as_deref().unwrap_or_default(),
        );
        if display_name.is_empty() {
            return Err(ClerkError::NoDisplayName);
        }
        Ok(PublicProfile {
            display_name,
            avatar_url: uploaded_photo(&user),
        })
    }

    pub async fn legal_name(&self, clerk_user_id: &str) -> Result<(String, String), ClerkError> {
        let user = self.user(clerk_user_id).await?;
        Ok(user.legal_name())
    }

    pub async fn verified_email(&self, clerk_user_id: &str) -> Result<String, ClerkError> {
        self.user(clerk_user_id)
            .await?
            .verified_email()
            .ok_or(ClerkError::NoVerifiedEmail)
    }

    pub async fn verified_phone(&self, clerk_user_id: &str) -> Result<String, ClerkError> {
        Ok(self.user(clerk_user_id).await?.verified_phone())
    }

    pub async fn contact_details(&self, clerk_user_id: &str) -> Result<ContactDetails, ClerkError> {
        let user = self.user(clerk_user_id).await?;
        let (first_name, last_name) = user.legal_name();
        Ok(ContactDetails {
            first_name,
            last_name,
            email: user.verified_email().unwrap_or_default(),
            phone: user.verified_phone(),
        })
    }
}

impl User {
    fn legal_name(&self) -> (String, String) {
        let trimmed = |part: &Option<String>| part.as_deref().unwrap_or_default().trim().to_owned();
        (trimmed(&self.first_name), trimmed(&self.last_name))
    }

    fn verified_email(&self) -> Option<String> {
        let primary = self.primary_email_address_id.as_deref().unwrap_or_default();
        self.email_addresses
            .iter()
            .find(|address| address.id == primary && address.verified())
            .map(|address| address.email_address.clone())
    }

    fn verified_phone(&self) -> String {
        let primary = self.primary_phone_number_id.as_deref().unwrap_or_default();
        let verified: Vec<&Contact> = self
            .phone_numbers
            .iter()
            .filter(|number| number.verified())
            .collect();
        verified
            .iter()
            .find(|number| number.id == primary)
            .or_else(|| verified.first())
            .map(|number| number.phone_number.clone())
            .unwrap_or_default()
    }
}

fn uploaded_photo(user: &User) -> String {
    let url = user.image_url.as_deref().unwrap_or_default();
    if !user.has_image || !url.starts_with("https://") || url.len() > MAX_PHOTO_URL_BYTES {
        return String::new();
    }
    url.to_owned()
}

pub fn public_name(first: &str, last: &str) -> String {
    let first = clip(visible(first).trim());
    let last = visible(last).trim().to_owned();
    match (first.is_empty(), last.chars().next()) {
        (true, None) => String::new(),
        (false, None) => first,
        (true, Some(_)) => clip(&last),
        (false, Some(initial)) => format!("{first} {}.", initial.to_uppercase()),
    }
}

fn visible(part: &str) -> String {
    part.nfc()
        .filter(|&character| {
            matches!(character, '\u{200c}' | '\u{200d}')
                || !matches!(
                    get_general_category(character),
                    GeneralCategory::Control | GeneralCategory::Format
                )
        })
        .collect()
}

fn clip(part: &str) -> String {
    part.chars().take(MAX_NAME_PART_CHARS).collect()
}

#[cfg(test)]
mod tests;
