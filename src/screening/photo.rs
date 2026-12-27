use std::io::Cursor;

use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};

use super::scores::MODEL_EDGE;

const MAX_READ_PIXELS: u64 = 60_000_000;
const MAX_READ_EDGE: u32 = 2400;
const ENLARGED_BELOW: u32 = 1900;

pub(super) struct Prepared {
    pub readable: Vec<u8>,
    pub square: RgbImage,
}

pub(super) fn prepare(photo: &[u8], content_type: &str) -> Option<Prepared> {
    let format = ImageFormat::from_mime_type(content_type)?;
    let mut decoder = ImageReader::with_format(Cursor::new(photo), format)
        .into_decoder()
        .ok()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_READ_PIXELS {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    let mut square = picture.resize_exact(MODEL_EDGE, MODEL_EDGE, FilterType::Triangle);
    square.apply_orientation(orientation);
    if width.max(height) > MAX_READ_EDGE {
        picture = picture.resize(MAX_READ_EDGE, MAX_READ_EDGE, FilterType::Triangle);
    }
    let mut picture = picture.grayscale();
    picture.apply_orientation(orientation);
    Some(Prepared {
        readable: png_of(&picture)?,
        square: square.to_rgb8(),
    })
}

pub(super) fn at_another_size(readable: &[u8]) -> Option<Vec<u8>> {
    let picture = image::load_from_memory_with_format(readable, ImageFormat::Png).ok()?;
    let edge = picture.width().max(picture.height());
    let edge = if edge < ENLARGED_BELOW {
        edge * 5 / 4
    } else {
        edge * 4 / 5
    };
    png_of(&picture.resize(edge, edge, FilterType::Triangle))
}

fn png_of(picture: &DynamicImage) -> Option<Vec<u8>> {
    let mut png = Vec::new();
    picture
        .to_luma8()
        .write_with_encoder(PngEncoder::new(&mut png))
        .ok()?;
    Some(png)
}
