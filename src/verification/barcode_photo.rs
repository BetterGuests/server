use std::fs::{OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

use super::picture::{self, Picture};
use super::{Error, LicenseBarcode, parse_license_barcode};

const BARCODE_TOOL: &str = "ZXingReader";
const BARCODE_DEADLINE: Duration = Duration::from_secs(30);
pub(super) const MAX_PHOTO_BYTES: usize = 10 << 20;
pub(super) const MAX_PHOTO_PIXELS: u64 = 24_000_000;
const SHARPEN_RADIUS: usize = 2;
const SHARPEN_AMOUNT: f64 = 0.8;

#[async_trait]
pub trait BarcodeScanner: Send + Sync {
    async fn scan(&self, arguments: &[String]) -> Result<Vec<u8>, Error>;
}

pub struct ZxingScanner;

#[async_trait]
impl BarcodeScanner for ZxingScanner {
    async fn scan(&self, arguments: &[String]) -> Result<Vec<u8>, Error> {
        let output = tokio::process::Command::new(BARCODE_TOOL)
            .args(arguments)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|error| Error::Scan(format!("{BARCODE_TOOL}: {error}: ")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Scan(format!(
                "{BARCODE_TOOL}: {}: {}",
                output.status,
                stderr.trim()
            )));
        }
        Ok(output.stdout)
    }
}

pub struct BarcodeReader {
    scanner: Arc<dyn BarcodeScanner>,
}

impl Default for BarcodeReader {
    fn default() -> Self {
        Self::new()
    }
}

impl BarcodeReader {
    pub fn new() -> Self {
        Self::with_scanner(Arc::new(ZxingScanner))
    }

    pub fn with_scanner(scanner: Arc<dyn BarcodeScanner>) -> Self {
        Self { scanner }
    }

    pub async fn read_license(&self, photo: &[u8]) -> Result<LicenseBarcode, Error> {
        let extension = usable_photo_type(photo)?;
        tokio::time::timeout(BARCODE_DEADLINE, self.read_scratch(photo, extension))
            .await
            .unwrap_or_else(|_| Err(Error::Scan("context deadline exceeded".to_owned())))
    }

    async fn read_scratch(&self, photo: &[u8], extension: &str) -> Result<LicenseBarcode, Error> {
        let folder = scratch_folder("barcode-")
            .map_err(|error| Error::Scratch("make scratch folder", error))?;
        let original = folder.path().join(format!("photo.{extension}"));
        write_private(&original, photo).map_err(|error| Error::Scratch("write photo", error))?;
        match self.read_file(&original).await {
            Err(Error::NotLicenseBarcode) => {}
            other => return other,
        }
        let sharpened = folder.path().join("sharpened.png");
        write_sharpened(sharpened.clone(), photo.to_vec()).await?;
        self.read_file(&sharpened).await
    }

    async fn read_file(&self, path: &Path) -> Result<LicenseBarcode, Error> {
        for binarizer in ["local", "global"] {
            let path = path.to_string_lossy().into_owned();
            let arguments = [
                "-format",
                "PDF417",
                "-binarizer",
                binarizer,
                "-bytes",
                &path,
            ]
            .map(str::to_owned);
            let output = self.scanner.scan(&arguments).await?;
            match parse_license_barcode(&utf8_text(output)) {
                Err(Error::NotLicenseBarcode) => {}
                other => return other,
            }
        }
        Err(Error::NotLicenseBarcode)
    }
}

pub(crate) fn scratch_folder(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
}

pub(crate) fn write_private(path: &PathBuf, data: &[u8]) -> std::io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(data)
}

fn usable_photo_type(photo: &[u8]) -> Result<&'static str, Error> {
    if photo.len() > MAX_PHOTO_BYTES {
        return Err(Error::UnusablePhoto);
    }
    match picture::dimensions(photo) {
        Some((format, width, height)) if width.saturating_mul(height) <= MAX_PHOTO_PIXELS => {
            Ok(format.extension())
        }
        _ => Err(Error::UnusablePhoto),
    }
}

async fn write_sharpened(path: PathBuf, photo: Vec<u8>) -> Result<(), Error> {
    let written = tokio::task::spawn_blocking(move || {
        let source = picture::decode(&photo).ok_or(Error::UnusablePhoto)?;
        let mut encoded = Vec::new();
        PngEncoder::new_with_quality(&mut encoded, CompressionType::Fast, FilterType::Adaptive)
            .write_image(
                &sharpened_gray(&source),
                source.width as u32,
                source.height as u32,
                ExtendedColorType::L8,
            )
            .map_err(|error| Error::Other(format!("write sharpened photo: {error}")))?;
        write_private(&path, &encoded)
            .map_err(|error| Error::Scratch("create sharpened photo", error))
    })
    .await;
    written.unwrap_or_else(|error| Err(Error::Other(format!("write sharpened photo: {error}"))))
}

fn sharpened_gray(source: &Picture) -> Vec<u8> {
    let (width, height) = (source.width, source.height);
    let mut gray = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            gray.push(source.gray(x, y));
        }
    }
    let mut sharp = Vec::with_capacity(gray.len());
    for y in 0..height {
        for x in 0..width {
            let mut value = f64::from(gray[y * width + x]);
            value += SHARPEN_AMOUNT * (value - neighbourhood_mean(&gray, width, height, x, y));
            sharp.push((value.clamp(0.0, 255.0) + 0.5) as u8);
        }
    }
    sharp
}

fn neighbourhood_mean(gray: &[u8], width: usize, height: usize, x: usize, y: usize) -> f64 {
    let left = x.saturating_sub(SHARPEN_RADIUS);
    let right = (x + SHARPEN_RADIUS + 1).min(width);
    let top = y.saturating_sub(SHARPEN_RADIUS);
    let bottom = (y + SHARPEN_RADIUS + 1).min(height);
    let sum: u32 = (top..bottom)
        .flat_map(|row| &gray[row * width + left..row * width + right])
        .map(|&value| u32::from(value))
        .sum();
    f64::from(sum) / ((right - left) * (bottom - top)) as f64
}

fn utf8_text(raw: Vec<u8>) -> String {
    String::from_utf8(raw)
        .unwrap_or_else(|invalid| invalid.as_bytes().iter().copied().map(char::from).collect())
}
