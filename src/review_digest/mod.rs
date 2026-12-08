mod instructions;
mod service;

pub use service::{ReviewDigestService, config_from_lookup};

#[cfg(test)]
mod tests;
