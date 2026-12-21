use std::time::Duration;

use async_trait::async_trait;
use reqwest::{RequestBuilder, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::{ApiCredentials, Error, Gateway, HostContact, Merchant};

pub const SANDBOX_ADDRESS: &str = "https://api.taluspay-sandbox.com";
const REQUEST_DEADLINE: Duration = Duration::from_secs(20);
const MAX_RESPONSE_BYTES: usize = 1 << 20;

pub struct TalusClient {
    http: reqwest::Client,
    address: String,
    credentials: ApiCredentials,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OnboardingLink {
    url: String,
}

impl TalusClient {
    pub fn new(address: &str, credentials: ApiCredentials) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(REQUEST_DEADLINE)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("payments HTTP client"),
            address: address.trim_end_matches('/').to_owned(),
            credentials,
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.address))
            .basic_auth(
                &self.credentials.account_id,
                Some(&self.credentials.secret_key),
            )
            .header(reqwest::header::ACCEPT, "application/json")
    }

    async fn send<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, Error> {
        let response = request.send().await.map_err(|_| Error::Unavailable)?;
        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {}
            StatusCode::CONFLICT => return Err(Error::AlreadyExists),
            status if status.is_client_error() => return Err(Error::Refused),
            _ => return Err(Error::Unavailable),
        }
        let body = response.bytes().await.map_err(|_| Error::Unavailable)?;
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(Error::Unavailable);
        }
        serde_json::from_slice(&body).map_err(|error| Error::Other(error.into()))
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[async_trait]
impl Gateway for TalusClient {
    async fn create_merchant(&self, contact: &HostContact) -> Result<Merchant, Error> {
        let mut body = json!({ "email": contact.email });
        if !contact.first_name.is_empty() {
            body["auto_email_onboarding_first_name"] = json!(contact.first_name);
        }
        let merchant: Merchant = self
            .send(
                self.request(reqwest::Method::POST, "/v1/merchants")
                    .json(&body),
            )
            .await?;
        if valid_id(&merchant.id) {
            Ok(merchant)
        } else {
            Err(Error::Unavailable)
        }
    }

    async fn merchant(&self, merchant_id: &str) -> Result<Merchant, Error> {
        if !valid_id(merchant_id) {
            return Err(Error::Refused);
        }
        self.send(self.request(
            reqwest::Method::GET,
            &format!("/v1/merchants/{merchant_id}"),
        ))
        .await
    }

    async fn onboarding_link(&self, merchant_id: &str, return_url: &str) -> Result<String, Error> {
        if !valid_id(merchant_id) {
            return Err(Error::Refused);
        }
        let link: OnboardingLink = self
            .send(
                self.request(reqwest::Method::POST, "/v1/onboarding_links")
                    .json(&json!({
                        "merchant_id": merchant_id,
                        "return_url": return_url,
                        "type": "account_onboarding",
                    })),
            )
            .await?;
        if link.url.starts_with("https://") {
            Ok(link.url)
        } else {
            Err(Error::Unavailable)
        }
    }
}
