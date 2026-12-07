use image::ImageFormat;

use super::photo;

const COLUMNS: usize = 9;
const ROWS: usize = 8;
const SAMPLES_PER_ROW: usize = 12;
const MAX_DUPLICATE_DISTANCE: u32 = 6;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhotoFingerprint(pub u64);

impl PhotoFingerprint {
    pub const NONE: Self = Self(0);

    pub fn same_image_as(self, other: Self) -> bool {
        self != Self::NONE
            && other != Self::NONE
            && (self.0 ^ other.0).count_ones() <= MAX_DUPLICATE_DISTANCE
    }
}

struct Brightness {
    width: usize,
    height: usize,
    levels: Vec<u8>,
}

fn grey(red: u32, green: u32, blue: u32) -> u8 {
    ((19595 * red + 38470 * green + 7471 * blue + (1 << 15)) >> 24) as u8
}

fn grey_of_ycbcr(luma: u8, blue_difference: u8, red_difference: u8) -> u8 {
    let luma = i32::from(luma) * 0x10101;
    let blue = i32::from(blue_difference) - 128;
    let red = i32::from(red_difference) - 128;
    let channel = |value: i32| (value >> 8).clamp(0, 0xffff) as u32;
    grey(
        channel(luma + 91881 * red),
        channel(luma - 22554 * blue - 46802 * red),
        channel(luma + 116130 * blue),
    )
}

fn premultiplied(channel: u16, alpha: u16) -> u32 {
    u32::from(channel) * u32::from(alpha) / 0xffff
}

fn brightness_of(data: &[u8]) -> Option<Brightness> {
    match image::guess_format(data).ok()? {
        ImageFormat::Jpeg => jpeg_brightness(data),
        ImageFormat::Png => png_brightness(data),
        _ => None,
    }
}

fn jpeg_brightness(data: &[u8]) -> Option<Brightness> {
    let decoded = photo::decode_jpeg(data)?;
    let levels = match decoded.colour {
        photo::Colour::Grey => decoded.pixels,
        photo::Colour::YCbCr => decoded
            .pixels
            .chunks_exact(3)
            .map(|pixel| grey_of_ycbcr(pixel[0], pixel[1], pixel[2]))
            .collect(),
        photo::Colour::Rgb => decoded
            .pixels
            .chunks_exact(3)
            .map(|pixel| {
                let wide = |value: u8| u32::from(value) * 0x101;
                grey(wide(pixel[0]), wide(pixel[1]), wide(pixel[2]))
            })
            .collect(),
    };
    Some(Brightness {
        width: decoded.width,
        height: decoded.height,
        levels,
    })
}

fn png_brightness(data: &[u8]) -> Option<Brightness> {
    let picture = image::load_from_memory_with_format(data, ImageFormat::Png)
        .ok()?
        .into_rgba16();
    Some(Brightness {
        width: picture.width() as usize,
        height: picture.height() as usize,
        levels: picture
            .pixels()
            .map(|pixel| {
                let [red, green, blue, alpha] = pixel.0;
                grey(
                    premultiplied(red, alpha),
                    premultiplied(green, alpha),
                    premultiplied(blue, alpha),
                )
            })
            .collect(),
    })
}

impl Brightness {
    fn cell(&self, row: usize, column: usize) -> u64 {
        let left = column * self.width / COLUMNS;
        let right = (column + 1) * self.width / COLUMNS;
        let top = row * self.height / ROWS;
        let bottom = (row + 1) * self.height / ROWS;
        let mut total = 0;
        for sample_y in 0..SAMPLES_PER_ROW {
            let y = top + (2 * sample_y + 1) * (bottom - top) / (2 * SAMPLES_PER_ROW);
            for sample_x in 0..SAMPLES_PER_ROW {
                let x = left + (2 * sample_x + 1) * (right - left) / (2 * SAMPLES_PER_ROW);
                total += u64::from(self.levels[y * self.width + x]);
            }
        }
        total
    }
}

pub(super) fn fingerprint_of(data: &[u8]) -> PhotoFingerprint {
    let Some(picture) = brightness_of(data) else {
        return PhotoFingerprint::NONE;
    };
    if picture.width < COLUMNS || picture.height < ROWS {
        return PhotoFingerprint::NONE;
    }
    let mut hash = 0;
    for row in 0..ROWS {
        let mut previous = picture.cell(row, 0);
        for column in 1..COLUMNS {
            let current = picture.cell(row, column);
            hash = (hash << 1) | u64::from(previous > current);
            previous = current;
        }
    }
    PhotoFingerprint(hash)
}
