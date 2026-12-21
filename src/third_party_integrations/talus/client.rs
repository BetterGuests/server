use std::time::Duration;

use async_trait::async_trait;
use reqwest::{RequestBuilder, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::application::Sales;
use super::{ApiCredentials, Application, Error, Gateway, HostContact, Merchant};

pub const SANDBOX_ADDRESS: &str = "https://api.taluspay-sandbox.com";
const REQUEST_DEADLINE: Duration = Duration::from_secs(20);
const MAX_RESPONSE_BYTES: usize = 1 << 20;
const MAX_MESSAGE_CHARS: usize = 300;
const LOCKED: &str = "LEAD_DATA_LOCKED";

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

#[derive(Default, Deserialize)]
#[serde(default)]
struct Detailed {
    merchant: Option<Application>,
    current_sales: Option<Sales>,
    status_review_url: Option<String>,
}

fn as_text(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Number(number) => serde_json::Value::String(number.to_string()),
        serde_json::Value::Object(map) => map
            .into_iter()
            .map(|(key, inner)| (key, as_text(inner)))
            .collect(),
        serde_json::Value::Array(items) => items.into_iter().map(as_text).collect(),
        other => other,
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Failure {
    error: String,
    message: serde_json::Value,
}

fn refusal(body: &[u8]) -> Error {
    let Ok(failure) = serde_json::from_slice::<Failure>(body) else {
        return Error::Refused;
    };
    if failure.error == LOCKED {
        return Error::Locked;
    }
    let message = match failure.message {
        serde_json::Value::String(text) => text,
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join("; "),
        _ => String::new(),
    };
    let message: String = message.chars().take(MAX_MESSAGE_CHARS).collect();
    if message.trim().is_empty() {
        Error::Refused
    } else {
        Error::Invalid(message)
    }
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
        let status = response.status();
        match status {
            StatusCode::OK | StatusCode::CREATED | StatusCode::BAD_REQUEST => {}
            StatusCode::CONFLICT => return Err(Error::AlreadyExists),
            status if status.is_client_error() => return Err(Error::Refused),
            _ => return Err(Error::Unavailable),
        }
        let body = response.bytes().await.map_err(|_| Error::Unavailable)?;
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(Error::Unavailable);
        }
        if status == StatusCode::BAD_REQUEST {
            return Err(refusal(&body));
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

    async fn application(&self, merchant_id: &str) -> Result<Option<Application>, Error> {
        if !valid_id(merchant_id) {
            return Err(Error::Refused);
        }
        let raw: serde_json::Value = self
            .send(self.request(
                reqwest::Method::GET,
                &format!("/v1/merchants/{merchant_id}?expand=current_sales"),
            ))
            .await?;
        let detailed: Detailed =
            serde_json::from_value(as_text(raw)).map_err(|error| Error::Other(error.into()))?;
        Ok(detailed.merchant.map(|mut application| {
            if let Some(sales) = detailed.current_sales {
                application.current_sales = sales;
            }
            application
        }))
    }

    async fn update_application(
        &self,
        merchant_id: &str,
        application: &serde_json::Value,
    ) -> Result<Merchant, Error> {
        if !valid_id(merchant_id) {
            return Err(Error::Refused);
        }
        self.send(
            self.request(
                reqwest::Method::PATCH,
                &format!("/v1/merchants/{merchant_id}"),
            )
            .json(application),
        )
        .await
    }

    async fn review_link(&self, merchant_id: &str) -> Result<Option<String>, Error> {
        if !valid_id(merchant_id) {
            return Err(Error::Refused);
        }
        let detailed: Detailed = self
            .send(self.request(
                reqwest::Method::GET,
                &format!("/v1/merchants/{merchant_id}?expand=approval_status"),
            ))
            .await?;
        Ok(detailed
            .status_review_url
            .filter(|url| url.starts_with("https://")))
    }
}
