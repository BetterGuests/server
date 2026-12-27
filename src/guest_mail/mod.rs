mod http;
mod service;
mod settings;
mod signature;
mod store;
mod text;

pub use http::webhook;
pub use service::{BookingAddresses, Receiver, Relay};
pub use settings::Settings;
pub use store::PostgresStore;
pub(crate) use text::key;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{action}: {source}")]
    Database {
        action: &'static str,
        source: sqlx::Error,
    },
    #[error(transparent)]
    Email(#[from] crate::email::Error),
    #[error("read the guest's contact details: {0}")]
    Contact(anyhow::Error),
    #[error("the guest has no email address to forward to")]
    NowhereToForward,
}

#[cfg(test)]
pub(crate) mod tests;
