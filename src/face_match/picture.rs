use zeroize::{Zeroize, ZeroizeOnDrop};

use super::Error;
use super::jpeg::decode_sequential;
use crate::verification::picture as photo;

pub(super) const CHANNEL_COUNT: usize = 3;
const MAX_PIXEL_COUNT: u64 = 40_000_000;

#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub(super) struct Picture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

pub(super) fn decode_picture(encoded: &[u8]) -> Result<Picture, Error> {
    let (format, width, height) = photo::dimensions(encoded).ok_or(Error::Picture)?;
    if width < 1 || height < 1 || width > MAX_PIXEL_COUNT / height {
        return Err(Error::Picture);
    }
    if format == photo::PhotoFormat::Jpeg
        && let Some(picture) = decode_sequential(encoded)?
    {
        return Ok(picture);
    }
    let mut decoded = photo::decode(encoded).ok_or(Error::Picture)?;
    let mut converted = Picture::new(decoded.width, decoded.height);
    for (index, pixel) in converted.pixels.chunks_exact_mut(CHANNEL_COUNT).enumerate() {
        let (red, green, blue) = decoded.rgb(index % decoded.width, index / decoded.width);
        pixel.copy_from_slice(&[red, green, blue]);
    }
    decoded.pixels.zeroize();
    Ok(converted)
}

pub(super) fn to_byte(value: f64) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

impl Picture {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width * height * CHANNEL_COUNT],
        }
    }

    pub(super) fn sample(&self, x: f64, y: f64, channel: usize) -> f64 {
        let (left, top) = (x.floor() as i64, y.floor() as i64);
        let (along_x, along_y) = (x - left as f64, y - top as f64);
        let at = |column: i64, row: i64| -> f64 {
            if column < 0 || row < 0 || column >= self.width as i64 || row >= self.height as i64 {
                return 0.0;
            }
            let index = (row as usize * self.width + column as usize) * CHANNEL_COUNT + channel;
            f64::from(self.pixels[index])
        };
        let upper = at(left, top) * (1.0 - along_x) + at(left.saturating_add(1), top) * along_x;
        let below = top.saturating_add(1);
        let lower = at(left, below) * (1.0 - along_x) + at(left.saturating_add(1), below) * along_x;
        upper * (1.0 - along_y) + lower * along_y
    }

    pub(super) fn shrunk_to(&self, longest_side: usize) -> Picture {
        let longest = self.width.max(self.height);
        if longest <= longest_side {
            return self.clone();
        }
        let scale = longest_side as f64 / longest as f64;
        let side = |length: usize| ((length as f64 * scale).round() as usize).max(1);
        let mut result = Picture::new(side(self.width), side(self.height));
        let clamp = |value: f64, size: usize| value.max(0.0).min((size - 1) as f64);
        for y in 0..result.height {
            let source_y = clamp((y as f64 + 0.5) / scale - 0.5, self.height);
            for x in 0..result.width {
                let source_x = clamp((x as f64 + 0.5) / scale - 0.5, self.width);
                for channel in 0..CHANNEL_COUNT {
                    result.pixels[(y * result.width + x) * CHANNEL_COUNT + channel] =
                        to_byte(self.sample(source_x, source_y, channel));
                }
            }
        }
        result
    }

    pub(super) fn turned_clockwise(&self) -> Picture {
        let mut result = Picture::new(self.height, self.width);
        for y in 0..result.height {
            for x in 0..result.width {
                let from = ((self.height - 1 - x) * self.width + y) * CHANNEL_COUNT;
                let to = (y * result.width + x) * CHANNEL_COUNT;
                result.pixels[to..to + CHANNEL_COUNT]
                    .copy_from_slice(&self.pixels[from..from + CHANNEL_COUNT]);
            }
        }
        result
    }
}
