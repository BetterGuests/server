mod address;
mod service;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::web;

pub use service::{ResendClient, config_from_lookup};

pub(crate) use address::is_valid;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub api_key: String,
    pub from: String,
    pub web_url: String,
    pub api_url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
    pub idempotency_key: String,
    pub unsubscribe_url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub filename: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Letter {
    pub from: String,
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
    pub headers: BTreeMap<String, String>,
    pub attachments: Vec<Attachment>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ReceivedEmail {
    #[serde(deserialize_with = "web::null_as_default")]
    pub from: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub subject: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub reply_to: Vec<String>,
    #[serde(deserialize_with = "web::null_as_default")]
    pub text: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub html: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub headers: BTreeMap<String, String>,
    #[serde(deserialize_with = "web::null_as_default")]
    pub message_id: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub attachments: Vec<ReceivedFile>,
    #[serde(deserialize_with = "web::null_as_default")]
    pub authentication: SenderCheck,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SenderCheck {
    #[serde(deserialize_with = "web::null_as_default")]
    pub dkim: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub dmarc: String,
}

impl SenderCheck {
    pub fn is_forged(&self) -> bool {
        self.dmarc == "fail"
    }

    pub fn is_proven(&self) -> bool {
        self.dmarc == "pass" || (self.dmarc == "gray" && self.dkim == "pass")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ReceivedFile {
    pub id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("EMAIL_FROM must be an address such as Better Guests <hello@example.com>")]
    InvalidFrom,
    #[error("APP_WEB_URL must be an https address, or localhost")]
    InvalidWebUrl,
    #[error("API_PUBLIC_URL must be an https address, or localhost")]
    InvalidApiUrl,
    #[error("the email provider rejected the message: status {status} {name}")]
    Rejected { status: u16, name: String },
    #[error("the email provider sent an unreadable reply")]
    Unreadable,
    #[error("send email: {0}")]
    Send(#[from] reqwest::Error),
}

#[cfg(test)]
mod tests;
