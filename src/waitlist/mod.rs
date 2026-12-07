mod http;
mod service;
mod store;

use async_trait::async_trait;
use uuid::Uuid;

pub use http::join;
pub use service::WaitlistService;
pub use store::PostgresWaitlistStore;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signup {
    pub id: Uuid,
    pub email: String,
    pub country: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("enter a valid email address")]
    InvalidEmail,
    #[error("invalid country code")]
    InvalidCountry,
    #[error("insert waitlist signup: {0}")]
    Database(#[from] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn add(&self, signup: &Signup) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;
