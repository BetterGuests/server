mod service;

pub use service::clean;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("animated images are not accepted")]
    Animated,
    #[error("the image could not be read")]
    Unreadable,
}

#[cfg(test)]
mod tests;
