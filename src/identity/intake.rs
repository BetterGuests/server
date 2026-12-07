use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use serde::{Deserialize, Serialize, Serializer};

use super::Error;
use crate::verification::picture::{self, Picture};
use crate::web;

pub const MAX_UPLOAD_BYTES: usize = 12 << 20;
const MAX_PIXELS: u64 = 40_000_000;
const MAX_SIDE: u64 = 10_000;
const MIN_SHORT_SIDE: u64 = 600;
const REENCODE_QUALITY: u8 = 90;
const SAMPLE_STEP: usize = 4;
const GLARE_LUMA: f64 = 250.0;
const DARK_MEAN_LUMA: f64 = 60.0;
const MAX_GLARE_FRACTION: f64 = 0.08;
const MIN_SHARPNESS: f64 = 40.0;
const LARGEST_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

pub(super) fn go_float<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < LARGEST_EXACT_INTEGER {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

fn nil_when_empty<S: Serializer>(value: &[String], serializer: S) -> Result<S::Ok, S::Error> {
    if value.is_empty() {
        serializer.serialize_none()
    } else {
        value.serialize(serializer)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Quality {
    pub width: i32,
    pub height: i32,
    #[serde(serialize_with = "go_float")]
    pub sharpness: f64,
    #[serde(serialize_with = "go_float")]
    pub glare_fraction: f64,
    #[serde(serialize_with = "go_float")]
    pub mean_luma: f64,
    #[serde(
        serialize_with = "nil_when_empty",
        deserialize_with = "web::null_as_default"
    )]
    pub problems: Vec<String>,
}

pub struct Accepted {
    pub jpeg: Vec<u8>,
    pub quality: Quality,
}

pub fn accept(data: &[u8]) -> Result<Accepted, Error> {
    if data.len() > MAX_UPLOAD_BYTES {
        return Err(Error::UploadTooLarge);
    }
    if !is_jpeg(data) && !is_png(data) {
        return Err(Error::UnsupportedImage);
    }
    let (_, width, height) = picture::dimensions(data).ok_or(Error::ImageCorrupt)?;
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || width * height > MAX_PIXELS
        || width.min(height) < MIN_SHORT_SIDE
    {
        return Err(Error::ImageDimensions);
    }
    let decoded = picture::decode(data).ok_or(Error::ImageCorrupt)?;
    Ok(Accepted {
        jpeg: reencode(&decoded)?,
        quality: measure(&decoded),
    })
}

fn reencode(decoded: &Picture) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, REENCODE_QUALITY);
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    let color = if decoded.is_gray() {
        ColorType::Luma
    } else {
        ColorType::Rgb
    };
    let side = |length: usize| u16::try_from(length).map_err(|_| Error::ImageDimensions);
    encoder
        .encode(
            &decoded.pixels,
            side(decoded.width)?,
            side(decoded.height)?,
            color,
        )
        .map_err(|error| Error::Internal(format!("re-encode: {error}")))?;
    Ok(out)
}

fn is_jpeg(data: &[u8]) -> bool {
    data.len() > 3 && data.starts_with(&[0xFF, 0xD8, 0xFF])
}

fn is_png(data: &[u8]) -> bool {
    data.len() > 8 && data.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'])
}

fn luma(picture: &Picture, x: usize, y: usize) -> f64 {
    let (red, green, blue) = picture.rgb(x, y);
    let wide = |value: u8| f64::from(u32::from(value) * 0x101);
    (0.299 * wide(red) + 0.587 * wide(green) + 0.114 * wide(blue)) / 257.0
}

fn measure(picture: &Picture) -> Quality {
    let mut quality = Quality {
        width: picture.width as i32,
        height: picture.height as i32,
        ..Quality::default()
    };
    let (mut sum, mut laplacian_sum, mut laplacian_squares) = (0.0, 0.0, 0.0);
    let (mut count, mut glare) = (0u64, 0u64);
    let samples =
        |length: usize| (SAMPLE_STEP..length.saturating_sub(SAMPLE_STEP)).step_by(SAMPLE_STEP);
    for y in samples(picture.height) {
        for x in samples(picture.width) {
            let center = luma(picture, x, y);
            sum += center;
            count += 1;
            if center >= GLARE_LUMA {
                glare += 1;
            }
            let laplacian = luma(picture, x - SAMPLE_STEP, y)
                + luma(picture, x + SAMPLE_STEP, y)
                + luma(picture, x, y - SAMPLE_STEP)
                + luma(picture, x, y + SAMPLE_STEP)
                - 4.0 * center;
            laplacian_sum += laplacian;
            laplacian_squares += laplacian * laplacian;
        }
    }
    if count == 0 {
        quality.problems.push("unreadable".to_owned());
        return quality;
    }
    let total = count as f64;
    quality.mean_luma = sum / total;
    quality.glare_fraction = glare as f64 / total;
    let mean = laplacian_sum / total;
    quality.sharpness = laplacian_squares / total - mean * mean;
    if quality.sharpness < MIN_SHARPNESS {
        quality.problems.push("blurry".to_owned());
    }
    if quality.glare_fraction > MAX_GLARE_FRACTION {
        quality.problems.push("glare".to_owned());
    }
    if quality.mean_luma < DARK_MEAN_LUMA {
        quality.problems.push("too_dark".to_owned());
    }
    quality
}
