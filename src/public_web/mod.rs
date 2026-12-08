mod client;

pub use client::Client;
#[cfg(test)]
use client::is_public;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("address is not public")]
    PrivateAddress,
    #[error("redirect is not allowed")]
    UnsafeRedirect,
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

#[cfg(test)]
mod tests;
