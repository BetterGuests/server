use std::io::Cursor;

use image::{DynamicImage, ImageFormat, ImageReader};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
const PNG_HEADER_END: usize = 33;
const PNG_HEADER_LENGTH: u32 = 13;
const TRUNCATED_JPEG: &str = "Exhausted data";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhotoFormat {
    Jpeg,
    Png,
}

impl PhotoFormat {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            PhotoFormat::Jpeg => "jpeg",
            PhotoFormat::Png => "png",
        }
    }
}

pub(crate) struct Picture {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub pixels: Vec<u8>,
}

impl Picture {
    pub(crate) fn is_gray(&self) -> bool {
        self.channels == 1
    }

    pub(crate) fn rgb(&self, x: usize, y: usize) -> (u8, u8, u8) {
        let start = (y * self.width + x) * self.channels;
        if self.is_gray() {
            let value = self.pixels[start];
            return (value, value, value);
        }
        (
            self.pixels[start],
            self.pixels[start + 1],
            self.pixels[start + 2],
        )
    }

    pub(crate) fn gray(&self, x: usize, y: usize) -> u8 {
        let (red, green, blue) = self.rgb(x, y);
        let wide = |value: u8| u32::from(value) * 0x101;
        ((19595 * wide(red) + 38470 * wide(green) + 7471 * wide(blue) + (1 << 15)) >> 24) as u8
    }
}

pub(crate) fn sniff(data: &[u8]) -> Option<PhotoFormat> {
    if data.starts_with(&[0xFF, 0xD8]) {
        Some(PhotoFormat::Jpeg)
    } else if data.starts_with(&PNG_SIGNATURE) {
        Some(PhotoFormat::Png)
    } else {
        None
    }
}

pub(crate) fn dimensions(data: &[u8]) -> Option<(PhotoFormat, u64, u64)> {
    let format = sniff(data)?;
    let (width, height) = match format {
        PhotoFormat::Jpeg => {
            let (width, height) = ImageReader::with_format(Cursor::new(data), ImageFormat::Jpeg)
                .into_dimensions()
                .ok()?;
            (u64::from(width), u64::from(height))
        }
        PhotoFormat::Png => png_dimensions(data)?,
    };
    Some((format, width, height))
}

fn png_dimensions(data: &[u8]) -> Option<(u64, u64)> {
    let header = data.get(PNG_SIGNATURE.len()..PNG_HEADER_END)?;
    let number = |from: usize| -> Option<u32> {
        Some(u32::from_be_bytes(
            header.get(from..from + 4)?.try_into().ok()?,
        ))
    };
    if number(0)? != PNG_HEADER_LENGTH || header.get(4..8)? != b"IHDR" {
        return None;
    }
    let mut checksum = flate2::Crc::new();
    checksum.update(header.get(4..21)?);
    if checksum.sum() != number(21)? {
        return None;
    }
    Some((u64::from(number(8)?), u64::from(number(12)?)))
}

pub(crate) fn decode(data: &[u8]) -> Option<Picture> {
    match sniff(data)? {
        PhotoFormat::Jpeg => decode_jpeg(data),
        PhotoFormat::Png => decode_png(data),
    }
}

fn decode_jpeg(data: &[u8]) -> Option<Picture> {
    match decode_jpeg_with(data, true) {
        Ok(picture) => Some(picture),
        Err(reason) if reason.contains(TRUNCATED_JPEG) => None,
        Err(_) => decode_jpeg_with(data, false).ok(),
    }
}

fn decode_jpeg_with(data: &[u8], strict: bool) -> Result<Picture, String> {
    let options = DecoderOptions::default()
        .set_strict_mode(strict)
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder
        .decode_headers()
        .map_err(|error| error.to_string())?;
    let (output, channels) = if decoder.input_colorspace() == Some(ColorSpace::Luma) {
        (ColorSpace::Luma, 1)
    } else {
        (ColorSpace::RGB, 3)
    };
    decoder.set_options(options.jpeg_set_out_colorspace(output));
    let pixels = decoder.decode().map_err(|error| error.to_string())?;
    let (width, height) = decoder.dimensions().ok_or("missing dimensions")?;
    if pixels.len() != width * height * channels {
        return Err("unexpected pixel count".to_owned());
    }
    Ok(Picture {
        width,
        height,
        channels,
        pixels,
    })
}

fn decode_png(data: &[u8]) -> Option<Picture> {
    let decoded = image::load_from_memory_with_format(data, ImageFormat::Png).ok()?;
    let width = decoded.width() as usize;
    let height = decoded.height() as usize;
    let (channels, pixels) = match decoded {
        DynamicImage::ImageLuma8(gray) => (1, gray.into_raw()),
        gray @ DynamicImage::ImageLuma16(_) => (1, gray.into_luma8().into_raw()),
        colored => {
            let rgba = colored.into_rgba8();
            let mut pixels = Vec::with_capacity(width * height * 3);
            for pixel in rgba.pixels() {
                let [red, green, blue, alpha] = pixel.0;
                for value in [red, green, blue] {
                    let premultiplied = u32::from(value) * 0x101 * u32::from(alpha) / 0xFF;
                    pixels.push((premultiplied >> 8) as u8);
                }
            }
            (3, pixels)
        }
    };
    Some(Picture {
        width,
        height,
        channels,
        pixels,
    })
}
