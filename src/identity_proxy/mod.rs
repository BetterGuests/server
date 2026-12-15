mod config;
mod http;
mod probe;
mod proxy;

use thiserror::Error as ThisError;

pub use config::Config;
pub use http::{
    HttpHandler, NameSource, cancel, claim, decide, legal_hold, requirements, review_item,
    review_photo, review_queue, session_status, start, status, submit, upload,
};
pub use proxy::Client;

#[derive(Debug, ThisError)]
pub enum Error {
    #[error("IDENTITY_SERVICE_URL and IDENTITY_SERVICE_SECRET must be set together")]
    NotConfigured,
    #[error("{}", crate::identity::Error::WeakServiceSecret)]
    WeakServiceSecret,
    #[error(
        "IDENTITY_SERVICE_URL must be an http://….railway.internal, http://localhost or https:// address with no path"
    )]
    BadServiceUrl,
    #[error("unreachable: {0}")]
    Unreachable(&'static str),
    #[error("answered {0} (401 means the shared secrets differ)")]
    Answered(u16),
    #[error("build client: {0}")]
    Client(#[from] reqwest::Error),
    #[error(transparent)]
    Sign(#[from] crate::identity::Error),
}

#[cfg(test)]
mod tests;
