use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::Error;
use super::detector::{DETECTOR_DIVISOR, Detection, LONGEST_SIDE, detect_faces, largest_face};
use super::graph::Graph;
use super::picture::{Picture, decode_picture};
use super::recognizer::{ALIGNED_SIDE, aligned_face, cosine_similarity, face_template};
use crate::identity::{FaceComparer, FaceComparison, FaceMatchStatus};

const QUARTER_TURNS: usize = 4;

pub(super) struct Models {
    pub detector: Graph,
    pub recognizer: Graph,
}

pub struct Matcher {
    pub(super) models: Arc<Models>,
    pub(super) busy: Arc<Semaphore>,
}

struct Template {
    values: Zeroizing<Vec<f32>>,
    faces: usize,
}

fn without_score(status: FaceMatchStatus) -> FaceComparison {
    FaceComparison {
        status,
        score: 0.0,
        several_faces_in_selfie: false,
    }
}

impl Matcher {
    pub(super) fn new(detector: Graph, recognizer: Graph) -> Self {
        Self {
            models: Arc::new(Models {
                detector,
                recognizer,
            }),
            busy: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) fn self_check(&self, cancel: &CancellationToken) -> Result<(), Error> {
        let blank = Picture::new(DETECTOR_DIVISOR * 2, DETECTOR_DIVISOR * 2);
        detect_faces(&self.models.detector, &blank, cancel)?;
        let blank = Picture::new(ALIGNED_SIDE, ALIGNED_SIDE);
        face_template(&self.models.recognizer, &blank, cancel)?;
        Ok(())
    }

    pub(super) async fn compare_until(
        &self,
        cancel: CancellationToken,
        document_photo: &[u8],
        selfie: &[u8],
    ) -> Result<FaceComparison, Error> {
        let slot = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Cancelled),
            slot = self.busy.clone().acquire_owned() => slot.map_err(|_| Error::Stopped)?,
        };
        let models = self.models.clone();
        let document_photo = Zeroizing::new(document_photo.to_vec());
        let selfie = Zeroizing::new(selfie.to_vec());
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            models.compare(&document_photo, &selfie, &cancel)
        })
        .await
        .map_err(|_| Error::Stopped)?
    }
}

#[async_trait]
impl FaceComparer for Matcher {
    async fn compare(
        &self,
        document_photo: &[u8],
        selfie: &[u8],
    ) -> anyhow::Result<FaceComparison> {
        let cancel = CancellationToken::new();
        let _abandoned = cancel.clone().drop_guard();
        Ok(self.compare_until(cancel, document_photo, selfie).await?)
    }
}

impl Models {
    fn compare(
        &self,
        document_photo: &[u8],
        selfie: &[u8],
        cancel: &CancellationToken,
    ) -> Result<FaceComparison, Error> {
        let document = match self.template_of(document_photo, cancel) {
            Err(Error::NoFace) => {
                return Ok(without_score(FaceMatchStatus::NotFoundOnDocument));
            }
            found => found.map_err(|error| Error::DocumentPhoto(Box::new(error)))?,
        };
        let selfie = match self.template_of(selfie, cancel) {
            Err(Error::NoFace) => return Ok(without_score(FaceMatchStatus::NotFoundInSelfie)),
            found => found.map_err(|error| Error::Selfie(Box::new(error)))?,
        };
        Ok(FaceComparison {
            status: FaceMatchStatus::Compared,
            score: cosine_similarity(&document.values, &selfie.values)?,
            several_faces_in_selfie: selfie.faces > 1,
        })
    }

    fn template_of(&self, encoded: &[u8], cancel: &CancellationToken) -> Result<Template, Error> {
        let shrunk = decode_picture(encoded)?.shrunk_to(LONGEST_SIDE);
        let (turned, faces) = self.faces_in_best_orientation(shrunk, cancel)?;
        let largest = largest_face(&faces).ok_or(Error::NoFace)?;
        let aligned = aligned_face(&turned, &largest.landmarks)?;
        Ok(Template {
            values: face_template(&self.recognizer, &aligned, cancel)?,
            faces: faces.len(),
        })
    }

    fn faces_in_best_orientation(
        &self,
        source: Picture,
        cancel: &CancellationToken,
    ) -> Result<(Picture, Vec<Detection>), Error> {
        let mut faces = detect_faces(&self.detector, &source, cancel)?;
        if !faces.is_empty() {
            return Ok((source, faces));
        }
        let mut turned = source.clone();
        let mut best = source;
        for _ in 1..QUARTER_TURNS {
            turned = turned.turned_clockwise();
            let candidates = detect_faces(&self.detector, &turned, cancel)?;
            let better = match (largest_face(&candidates), largest_face(&faces)) {
                (Some(candidate), Some(current)) => candidate.score > current.score,
                (candidate, current) => candidate.is_some() && current.is_none(),
            };
            if better {
                best = turned.clone();
                faces = candidates;
            }
        }
        Ok((best, faces))
    }
}
