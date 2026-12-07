use std::collections::HashMap;

use tokio_util::sync::CancellationToken;

use super::Error;
use super::graph::Graph;
use super::ops::Tensor;
use super::picture::{CHANNEL_COUNT, Picture};

pub(super) const LANDMARK_COUNT: usize = 5;
const DETECTOR_INPUT: &str = "input";
pub(super) const DETECTOR_DIVISOR: usize = 32;
const DETECTION_THRESHOLD: f64 = 0.8;
const OVERLAP_THRESHOLD: f64 = 0.3;
pub(super) const LONGEST_SIDE: usize = 1280;
const DETECTOR_STRIDES: [usize; 3] = [8, 16, 32];

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Detection {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub landmarks: [Point; LANDMARK_COUNT],
    pub score: f64,
}

fn padded_size(size: usize) -> usize {
    size.div_ceil(DETECTOR_DIVISOR) * DETECTOR_DIVISOR
}

fn detector_tensor(source: &Picture) -> Tensor {
    let (width, height) = (padded_size(source.width), padded_size(source.height));
    let mut data = vec![0.0f32; CHANNEL_COUNT * height * width];
    for y in 0..source.height {
        for x in 0..source.width {
            let pixel = &source.pixels[(y * source.width + x) * CHANNEL_COUNT..][..CHANNEL_COUNT];
            for channel in 0..CHANNEL_COUNT {
                data[(channel * height + y) * width + x] =
                    f32::from(pixel[CHANNEL_COUNT - 1 - channel]);
            }
        }
    }
    Tensor::new(vec![1, CHANNEL_COUNT, height, width], data)
}

pub(super) fn detect_faces(
    model: &Graph,
    source: &Picture,
    cancel: &CancellationToken,
) -> Result<Vec<Detection>, Error> {
    let input = detector_tensor(source);
    let (height, width) = (input.shape[2], input.shape[3]);
    let outputs = model.run(DETECTOR_INPUT, &input, cancel);
    input.erase();
    let outputs = outputs?;
    let mut found = Vec::new();
    for stride in DETECTOR_STRIDES {
        found.extend(decode_stride(
            &outputs,
            stride,
            height / stride,
            width / stride,
        )?);
    }
    Ok(suppress_overlaps(found))
}

fn decode_stride(
    outputs: &HashMap<String, Tensor>,
    stride: usize,
    rows: usize,
    columns: usize,
) -> Result<Vec<Detection>, Error> {
    let output = |prefix: &str, per_cell: usize| -> Result<&[f32], Error> {
        outputs
            .get(&format!("{prefix}{stride}"))
            .filter(|output| output.data.len() == rows * columns * per_cell)
            .map(|output| output.data.as_slice())
            .ok_or_else(|| Error::ModelContent(format!("detector output {prefix}{stride}")))
    };
    let (classes, objects) = (output("cls_", 1)?, output("obj_", 1)?);
    let boxes = output("bbox_", 4)?;
    let marks = output("kps_", LANDMARK_COUNT * 2)?;
    let unit = |value: f32| f64::from(value).clamp(0.0, 1.0);
    let step = stride as f64;
    let mut found = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            let cell = row * columns + column;
            let score = (unit(classes[cell]) * unit(objects[cell])).sqrt();
            if score < DETECTION_THRESHOLD {
                continue;
            }
            let bounds = &boxes[cell * 4..][..4];
            let center_x = (column as f64 + f64::from(bounds[0])) * step;
            let center_y = (row as f64 + f64::from(bounds[1])) * step;
            let width = f64::from(bounds[2]).exp() * step;
            let height = f64::from(bounds[3]).exp() * step;
            let landmarks = std::array::from_fn(|index| {
                let at = cell * LANDMARK_COUNT * 2 + index * 2;
                Point {
                    x: (f64::from(marks[at]) + column as f64) * step,
                    y: (f64::from(marks[at + 1]) + row as f64) * step,
                }
            });
            found.push(Detection {
                left: center_x - width / 2.0,
                top: center_y - height / 2.0,
                width,
                height,
                landmarks,
                score,
            });
        }
    }
    Ok(found)
}

fn overlap(first: &Detection, second: &Detection) -> f64 {
    let width =
        (first.left + first.width).min(second.left + second.width) - first.left.max(second.left);
    let height =
        (first.top + first.height).min(second.top + second.height) - first.top.max(second.top);
    if width <= 0.0 || height <= 0.0 {
        return 0.0;
    }
    let shared = width * height;
    shared / (first.width * first.height + second.width * second.height - shared)
}

pub(super) fn suppress_overlaps(mut candidates: Vec<Detection>) -> Vec<Detection> {
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Detection> = Vec::new();
    for candidate in candidates {
        if !kept
            .iter()
            .any(|other| overlap(&candidate, other) > OVERLAP_THRESHOLD)
        {
            kept.push(candidate);
        }
    }
    kept
}

pub(super) fn largest_face(faces: &[Detection]) -> Option<&Detection> {
    faces.iter().reduce(|largest, face| {
        if face.width * face.height > largest.width * largest.height {
            face
        } else {
            largest
        }
    })
}
