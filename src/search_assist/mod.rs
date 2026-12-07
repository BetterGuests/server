mod http;
mod instructions;
mod service;

pub use http::interpret;
pub use service::{
    Error, Interpretation, Interpreter, Query, SearchAssistService, config_from_lookup,
};

#[cfg(test)]
mod tests;
