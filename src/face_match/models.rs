use std::path::Path;

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::graph::Graph;
use super::onnx::parse_model;
use super::{Error, Matcher};

pub const DEFAULT_MODEL_DIRECTORY: &str = "src/face_match/models";

macro_rules! model_source {
    ($path:literal) => {
        concat!(
            "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/",
            $path
        )
    };
}

#[derive(Debug, Clone, Copy)]
pub struct Model {
    pub file: &'static str,
    pub checksum: &'static str,
    pub source: &'static str,
}

pub const DETECTOR: Model = Model {
    file: "face_detection_yunet_2023mar.onnx",
    checksum: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
    source: model_source!("face_detection_yunet/face_detection_yunet_2023mar.onnx"),
};

pub const RECOGNIZER: Model = Model {
    file: "face_recognition_sface_2021dec.onnx",
    checksum: "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
    source: model_source!("face_recognition_sface/face_recognition_sface_2021dec.onnx"),
};

#[cfg(feature = "facemodels")]
fn bundled(model: &Model) -> Result<Vec<u8>, Error> {
    let content: &[u8] = if model.file == DETECTOR.file {
        include_bytes!("models/face_detection_yunet_2023mar.onnx")
    } else {
        include_bytes!("models/face_recognition_sface_2021dec.onnx")
    };
    Ok(content.to_vec())
}

#[cfg(not(feature = "facemodels"))]
fn bundled(_: &Model) -> Result<Vec<u8>, Error> {
    Err(Error::NotBundled)
}

impl Model {
    pub fn verify(&self, content: &[u8]) -> Result<(), Error> {
        if hex::encode(Sha256::digest(content)) != self.checksum {
            return Err(Error::Checksum(self.file));
        }
        Ok(())
    }

    fn load(&self, directory: &str) -> Result<Graph, Error> {
        let content = if directory.is_empty() {
            bundled(self)?
        } else {
            std::fs::read(Path::new(directory).join(self.file)).map_err(|source| {
                Error::ReadModel {
                    file: self.file,
                    source,
                }
            })?
        };
        self.verify(&content)?;
        parse_model(&content).map_err(|source| Error::ParseModel {
            file: self.file,
            source: Box::new(source),
        })
    }
}

pub async fn load(directory: &str) -> Result<Matcher, Error> {
    let directory = directory.to_owned();
    let cancel = CancellationToken::new();
    let _abandoned = cancel.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        let matcher = Matcher::new(DETECTOR.load(&directory)?, RECOGNIZER.load(&directory)?);
        matcher
            .self_check(&cancel)
            .map_err(|error| Error::CannotRun(Box::new(error)))?;
        Ok(matcher)
    })
    .await
    .map_err(|_| Error::Stopped)?
}
