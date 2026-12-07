mod address;
mod service;

pub use service::{ResendClient, config_from_env};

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
    #[error("send email: {0}")]
    Send(#[from] reqwest::Error),
}

#[cfg(test)]
mod tests;
