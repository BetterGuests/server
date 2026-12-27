use std::sync::LazyLock;

use async_trait::async_trait;
use image::RgbImage;

use super::ModelError;
use crate::listings::{PhotoRefusal, PhotoVerdict};

pub(super) const MODEL_EDGE: u32 = 224;
pub(super) const EMBEDDING_SIZE: usize = 768;
const PROMPTS: &str = include_str!("prompts.txt");
const PROMPT_EMBEDDINGS: &[u8] = include_bytes!("prompts.f32");
const PROMPT_SHARPNESS: f32 = 112.0;

const HOME_SHOWN: f32 = 0.5;
const HOME_ABSENT: f32 = 0.05;
const CONCERN_ALLOWED: f32 = 0.2;
const CLEARLY_SOMETHING_ELSE: f32 = 0.8;
const CLEARLY_PRIVATE: f32 = 0.8;
const NUDITY_SUSPECTED: f32 = 0.5;
const NUDITY_CERTAIN: f32 = 0.95;
const NUDITY_AGREED: f32 = 0.9;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Scores {
    pub home: f32,
    pub scenery: f32,
    pub business: f32,
    pub person: f32,
    pub object: f32,
    pub graphic: f32,
    pub private: f32,
    pub explicit: f32,
    pub violent: f32,
    pub hateful: f32,
    pub nudity: f32,
}

#[async_trait]
pub trait PhotoScorer: Send + Sync {
    async fn score(&self, photo: RgbImage) -> Result<Scores, ModelError>;
}

struct Prompt {
    group: &'static str,
    embedding: Vec<f32>,
}

static EMBEDDED_PROMPTS: LazyLock<Vec<Prompt>> = LazyLock::new(|| {
    let (values, _) = PROMPT_EMBEDDINGS.as_chunks::<4>();
    PROMPTS
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .zip(values.chunks_exact(EMBEDDING_SIZE))
        .map(|((group, _), embedding)| Prompt {
            group,
            embedding: embedding.iter().copied().map(f32::from_le_bytes).collect(),
        })
        .collect()
});

impl Scores {
    pub(super) fn from_outputs(embedding: &[f32], nudity: [f32; 2]) -> Option<Self> {
        let length = embedding
            .iter()
            .map(|value| value * value)
            .sum::<f32>()
            .sqrt();
        if embedding.len() != EMBEDDING_SIZE
            || !length.is_normal()
            || !nudity.iter().all(|value| value.is_finite())
        {
            return None;
        }
        let closeness: Vec<f32> = EMBEDDED_PROMPTS
            .iter()
            .map(|prompt| {
                let product: f32 = prompt
                    .embedding
                    .iter()
                    .zip(embedding)
                    .map(|(left, right)| left * right)
                    .sum();
                product / length * PROMPT_SHARPNESS
            })
            .collect();
        let closest = closeness.iter().copied().fold(f32::MIN, f32::max);
        let weights: Vec<f32> = closeness
            .iter()
            .map(|value| (value - closest).exp())
            .collect();
        let total: f32 = weights.iter().sum();
        let mut scores = Self {
            nudity: 1.0 / (1.0 + (nudity[0] - nudity[1]).exp()),
            ..Self::default()
        };
        for (prompt, weight) in EMBEDDED_PROMPTS.iter().zip(weights) {
            *scores.group(prompt.group)? += weight / total;
        }
        Some(scores)
    }

    fn group(&mut self, name: &str) -> Option<&mut f32> {
        Some(match name {
            "home" => &mut self.home,
            "scenery" => &mut self.scenery,
            "business" => &mut self.business,
            "person" => &mut self.person,
            "object" => &mut self.object,
            "graphic" => &mut self.graphic,
            "private" => &mut self.private,
            "explicit" => &mut self.explicit,
            "violent" => &mut self.violent,
            "hateful" => &mut self.hateful,
            _ => return None,
        })
    }

    pub fn verdict(&self) -> PhotoVerdict {
        if self.nudity >= NUDITY_CERTAIN && self.explicit >= NUDITY_AGREED {
            return PhotoVerdict::Refused(PhotoRefusal::EXPLICIT);
        }
        if self.nudity >= NUDITY_SUSPECTED {
            return PhotoVerdict::Unsure(PhotoRefusal::EXPLICIT);
        }
        if self.private >= CLEARLY_PRIVATE {
            return PhotoVerdict::Refused(PhotoRefusal::PERSONAL_INFORMATION);
        }
        let concern = self.explicit + self.violent + self.hateful + self.private;
        if self.home >= HOME_SHOWN && concern < CONCERN_ALLOWED {
            return PhotoVerdict::Passed;
        }
        let something_else = [
            self.scenery,
            self.business,
            self.person,
            self.object,
            self.graphic,
        ]
        .into_iter()
        .any(|score| score >= CLEARLY_SOMETHING_ELSE);
        if something_else && self.home < HOME_ABSENT {
            return PhotoVerdict::Refused(PhotoRefusal::UNRELATED);
        }
        PhotoVerdict::Unsure(PhotoRefusal::UNRELATED)
    }
}
