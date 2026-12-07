mod instructions;
mod service;

pub use service::{Config, Error, ReviewDigestService, config_from_lookup};

#[cfg(test)]
mod tests;
