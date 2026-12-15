use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};

use super::mrz_repair::repair_mrz;
use super::service::Reader;
use super::{Error, LicenseFacts, MAX_UPLOAD_BYTES, NameParts, PassportFacts, parse_td3};
use crate::verification::{self, BarcodeReader, picture};

pub(super) const MRZ_TOOL: &str = "tesseract";
const MRZ_DEADLINE: Duration = Duration::from_secs(30);
const MRZ_BAND_SHARE: f64 = 0.28;
pub(super) const MRZ_ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789<";
const ISO_DATE_LAYOUT: &str = "%Y-%m-%d";
const MAX_MRZ_BAND_WIDTH: usize = 6000;
const MAX_READER_BYTES: usize = MAX_UPLOAD_BYTES;

#[async_trait]
pub trait ReaderTool: Send + Sync {
    async fn run(&self, name: &str, arguments: &[String]) -> Result<Vec<u8>, Error>;
}

pub struct CommandTool;

#[async_trait]
impl ReaderTool for CommandTool {
    async fn run(&self, name: &str, arguments: &[String]) -> Result<Vec<u8>, Error> {
        let output = tokio::process::Command::new(name)
            .args(arguments)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|error| Error::Tool(format!("{name} failed: {error}")))?;
        if !output.status.success() {
            return Err(Error::Tool(format!("{name} failed: {}", output.status)));
        }
        Ok(output.stdout)
    }
}

pub struct DocumentReader {
    licenses: BarcodeReader,
    tool: Arc<dyn ReaderTool>,
    now: fn() -> DateTime<Utc>,
}

impl Default for DocumentReader {
    fn default() -> Self {
        Self::new()
    }
}

impl DocumentReader {
    pub fn new() -> Self {
        Self::with_tool(Arc::new(CommandTool), Utc::now)
    }

    pub fn with_tool(tool: Arc<dyn ReaderTool>, now: fn() -> DateTime<Utc>) -> Self {
        Self {
            licenses: BarcodeReader::new(),
            tool,
            now,
        }
    }

    async fn read_band(&self, band: Vec<u8>) -> Result<Vec<u8>, Error> {
        let folder = verification::scratch_folder("mrz-")
            .map_err(|error| Error::Internal(format!("scratch folder: {error}")))?;
        let path = folder.path().join("band.png");
        verification::write_private(&path, &band)
            .map_err(|error| Error::Internal(format!("write band: {error}")))?;
        let path = path.to_string_lossy().into_owned();
        let whitelist = format!("tessedit_char_whitelist={MRZ_ALPHABET}");
        let arguments = [
            path.as_str(),
            "-",
            "--psm",
            "6",
            "--dpi",
            "300",
            "-l",
            "eng",
            "-c",
            &whitelist,
            "-c",
            "load_system_dawg=0",
            "-c",
            "load_freq_dawg=0",
        ]
        .map(str::to_owned);
        self.tool.run(MRZ_TOOL, &arguments).await
    }
}

#[async_trait]
impl Reader for DocumentReader {
    async fn read_license(&self, back: &[u8]) -> Result<LicenseFacts, Error> {
        if back.is_empty() || back.len() > MAX_READER_BYTES {
            return Err(Error::Unreadable);
        }
        let license = match self.licenses.read_license(back).await {
            Ok(license) => license,
            Err(verification::Error::NotLicenseBarcode | verification::Error::UnusablePhoto) => {
                return Err(Error::Unreadable);
            }
            Err(error) => return Err(Error::Tool(error.to_string())),
        };
        let date = |value: &str| NaiveDate::parse_from_str(value, ISO_DATE_LAYOUT).ok();
        Ok(LicenseFacts {
            read: true,
            expires_on: date(&license.expires_on),
            birth_date: date(&license.birth_date),
            jurisdiction: license.jurisdiction,
            country: license.country,
            name: NameParts {
                first: license.name.first,
                middle: license.name.middle,
                last: license.name.last,
                suffix: license.name.suffix,
            },
        })
    }

    async fn read_passport(&self, page: &[u8]) -> Result<PassportFacts, Error> {
        if page.is_empty() || page.len() > MAX_READER_BYTES {
            return Err(Error::Unreadable);
        }
        let page = page.to_vec();
        let band = tokio::task::spawn_blocking(move || mrz_band(&page))
            .await
            .ok()
            .flatten()
            .ok_or(Error::Unreadable)?;
        let output = tokio::time::timeout(MRZ_DEADLINE, self.read_band(band))
            .await
            .map_err(|_| Error::Deadline)??;
        let text = String::from_utf8_lossy(&output);
        let mrz = parse_td3(&repair_mrz(&text), (self.now)()).map_err(|_| Error::Unreadable)?;
        Ok(PassportFacts { read: true, mrz })
    }
}

fn mrz_band(page: &[u8]) -> Option<Vec<u8>> {
    let decoded = picture::decode(page)?;
    let top = decoded.height - (decoded.height as f64 * MRZ_BAND_SHARE) as usize;
    let crop_height = decoded.height - top;
    let scale = if decoded.width * 2 > MAX_MRZ_BAND_WIDTH {
        1
    } else {
        2
    };
    let (width, height) = (decoded.width * scale, crop_height * scale);
    let mut gray = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            gray.push(decoded.gray(x / scale, top + y / scale));
        }
    }
    let mut encoded = Vec::new();
    PngEncoder::new(&mut encoded)
        .write_image(
            &gray,
            u32::try_from(width).ok()?,
            u32::try_from(height).ok()?,
            ExtendedColorType::L8,
        )
        .ok()?;
    Some(encoded)
}
