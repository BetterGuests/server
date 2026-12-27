use std::io::Cursor;

use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};

use super::scores::MODEL_EDGE;

const MAX_READ_PIXELS: u64 = 60_000_000;
const MAX_READ_EDGE: u32 = 2400;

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
    let mut readable = Vec::new();
    picture
        .to_luma8()
        .write_with_encoder(PngEncoder::new(&mut readable))
        .ok()?;
    Some(Prepared {
        readable,
        square: square.to_rgb8(),
    })
}
