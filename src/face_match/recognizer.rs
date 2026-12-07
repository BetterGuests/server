use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::Error;
use super::detector::{LANDMARK_COUNT, Point};
use super::graph::Graph;
use super::ops::Tensor;
use super::picture::{CHANNEL_COUNT, Picture, to_byte};

const RECOGNIZER_INPUT: &str = "data";
const RECOGNIZER_OUTPUT: &str = "fc1";
pub(super) const ALIGNED_SIDE: usize = 112;
const TEMPLATE_LENGTH: usize = 128;

pub(super) const ALIGNED_LANDMARKS: [Point; LANDMARK_COUNT] = [
    Point {
        x: 38.2946,
        y: 51.6963,
    },
    Point {
        x: 73.5318,
        y: 51.5014,
    },
    Point {
        x: 56.0252,
        y: 71.7366,
    },
    Point {
        x: 41.5493,
        y: 92.3655,
    },
    Point {
        x: 70.7299,
        y: 92.2041,
    },
];

fn center_of(points: &[Point; LANDMARK_COUNT]) -> Point {
    let mut center = Point::default();
    for each in points {
        center.x += each.x / LANDMARK_COUNT as f64;
        center.y += each.y / LANDMARK_COUNT as f64;
    }
    center
}

pub(super) fn aligned_face(
    source: &Picture,
    landmarks: &[Point; LANDMARK_COUNT],
) -> Result<Picture, Error> {
    let (from, to) = (center_of(landmarks), center_of(&ALIGNED_LANDMARKS));
    let (mut along, mut across, mut spread) = (0.0, 0.0, 0.0);
    for (mark, target) in landmarks.iter().zip(&ALIGNED_LANDMARKS) {
        let (x, y) = (mark.x - from.x, mark.y - from.y);
        let (target_x, target_y) = (target.x - to.x, target.y - to.y);
        along += x * target_x + y * target_y;
        across += x * target_y - y * target_x;
        spread += x * x + y * y;
    }
    if spread == 0.0 {
        return Err(Error::Picture);
    }
    let (cosine, sine) = (along / spread, across / spread);
    let determinant: f64 = cosine * cosine + sine * sine;
    if determinant == 0.0 || !determinant.is_finite() {
        return Err(Error::Picture);
    }
    let mut aligned = Picture::new(ALIGNED_SIDE, ALIGNED_SIDE);
    for y in 0..ALIGNED_SIDE {
        for x in 0..ALIGNED_SIDE {
            let (offset_x, offset_y) = (x as f64 - to.x, y as f64 - to.y);
            let source_x = (cosine * offset_x + sine * offset_y) / determinant + from.x;
            let source_y = (cosine * offset_y - sine * offset_x) / determinant + from.y;
            for channel in 0..CHANNEL_COUNT {
                aligned.pixels[(y * ALIGNED_SIDE + x) * CHANNEL_COUNT + channel] =
                    to_byte(source.sample(source_x, source_y, channel));
            }
        }
    }
    Ok(aligned)
}

pub(super) fn face_template(
    model: &Graph,
    aligned: &Picture,
    cancel: &CancellationToken,
) -> Result<Zeroizing<Vec<f32>>, Error> {
    let area = aligned.width * aligned.height;
    let mut data = vec![0.0f32; CHANNEL_COUNT * area];
    for position in 0..area {
        for channel in 0..CHANNEL_COUNT {
            data[channel * area + position] =
                f32::from(aligned.pixels[position * CHANNEL_COUNT + channel]);
        }
    }
    let input = Tensor::new(vec![1, CHANNEL_COUNT, aligned.height, aligned.width], data);
    let outputs = model.run(RECOGNIZER_INPUT, &input, cancel);
    input.erase();
    let output = outputs?
        .remove(RECOGNIZER_OUTPUT)
        .filter(|output| output.data.len() == TEMPLATE_LENGTH)
        .ok_or_else(|| Error::ModelContent("recognizer output".to_owned()))?;
    let template = Zeroizing::new(output.data.to_vec());
    output.erase();
    Ok(template)
}

pub(super) fn cosine_similarity(first: &[f32], second: &[f32]) -> Result<f64, Error> {
    let (mut product, mut first_norm, mut second_norm) = (0.0f64, 0.0f64, 0.0f64);
    for (&a, &b) in first.iter().zip(second) {
        let (a, b) = (f64::from(a), f64::from(b));
        product += a * b;
        first_norm += a * a;
        second_norm += b * b;
    }
    let similarity = product / (first_norm * second_norm).sqrt();
    if !similarity.is_finite() {
        return Err(Error::Picture);
    }
    Ok(similarity.clamp(-1.0, 1.0))
}
