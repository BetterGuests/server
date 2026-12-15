mod detector;
mod graph;
mod jpeg;
mod matcher;
mod models;
mod onnx;
mod ops;
mod picture;
mod recognizer;

pub use matcher::Matcher;
pub use models::{DEFAULT_MODEL_DIRECTORY, DETECTOR, Model, RECOGNIZER, load};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no face found")]
    NoFace,
    #[error("the photo can't be compared")]
    Picture,
    #[error("unsupported face model file")]
    ModelFormat,
    #[error("unsupported face model file: {0}")]
    ModelContent(String),
    #[error("unexpected tensor shape")]
    Shape,
    #[error("context canceled")]
    Cancelled,
    #[error("face model checksum does not match: {0}")]
    Checksum(&'static str),
    #[error("read face model {file}: {source}")]
    ReadModel {
        file: &'static str,
        source: std::io::Error,
    },
    #[error("parse face model {file}: {source}")]
    ParseModel {
        file: &'static str,
        source: Box<Error>,
    },
    #[error("face models can't run: {0}")]
    CannotRun(Box<Error>),
    #[error(
        "this build has no face models: build with --features facemodels or set IDENTITY_FACE_MODEL_DIR"
    )]
    NotBundled,
    #[error("{operator}: {source}")]
    Operator {
        operator: String,
        source: Box<Error>,
    },
    #[error("document photo: {0}")]
    DocumentPhoto(Box<Error>),
    #[error("selfie: {0}")]
    Selfie(Box<Error>),
    #[error("face comparison stopped")]
    Stopped,
}

#[cfg(test)]
mod tests;
