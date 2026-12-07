mod http;
mod instructions;
mod service;

pub use http::interpret;
pub use service::{
    Config, Error, Interpretation, Interpreter, Query, SearchAssistService, config_from_lookup,
};

#[cfg(test)]
mod tests;
