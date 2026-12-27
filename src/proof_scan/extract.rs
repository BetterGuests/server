use std::ffi::OsString;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use image::{ImageFormat, ImageReader};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::{Instant, timeout_at};

use super::{Error, TextExtractor};
use crate::verification;

const EXTRACT_DEADLINE: Duration = Duration::from_secs(90);
const MIN_USEFUL_TEXT_LENGTH: usize = 40;
const OCR_PAGE_LIMIT: &str = "3";
const OCR_PAGE_PIXELS: &str = "2800";
const MAX_PICTURE_PIXELS: u64 = 50_000_000;
const MAX_TOOL_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOL_ERROR_BYTES: usize = 64 * 1024;
const ONE_THREAD: (&str, &str) = ("OMP_THREAD_LIMIT", "1");
const TOOL_ENVIRONMENT: [&str; 10] = [
    "PATH",
    "HOME",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LD_LIBRARY_PATH",
    "TESSDATA_PREFIX",
    "FONTCONFIG_PATH",
    "FONTCONFIG_FILE",
    "OMP_THREAD_LIMIT",
];
const REQUIRED_TOOLS: [&str; 3] = ["pdftotext", "pdftoppm", "tesseract"];

#[async_trait]
pub trait ToolRunner: Send + Sync {
    async fn run(&self, name: &str, arguments: &[OsString]) -> Result<Vec<u8>, Error>;
}

pub struct CommandRunner;

fn exit_description(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit status {code}"),
        (None, Some(9)) => "signal: killed".to_owned(),
        _ => status.to_string(),
    }
}

fn start_failure(name: &str, error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        format!("{name}: exec: {name:?}: executable file not found in $PATH: ")
    } else {
        format!("{name}: {error}: ")
    }
}

#[async_trait]
impl ToolRunner for CommandRunner {
    async fn run(&self, name: &str, arguments: &[OsString]) -> Result<Vec<u8>, Error> {
        let kept = TOOL_ENVIRONMENT
            .into_iter()
            .filter_map(|key| std::env::var_os(key).map(|value| (key, value)));
        let mut child = tokio::process::Command::new(name)
            .args(arguments)
            .env_clear()
            .envs(kept)
            .env(ONE_THREAD.0, ONE_THREAD.1)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| Error::Tool(start_failure(name, &error)))?;
        let stdout = capped(child.stdout.take(), MAX_TOOL_OUTPUT_BYTES);
        let stderr = capped(child.stderr.take(), MAX_TOOL_ERROR_BYTES);
        let (stdout, stderr) = tokio::try_join!(stdout, stderr)
            .map_err(|error| Error::Tool(format!("{name}: {error}: ")))?;
        let status = child
            .wait()
            .await
            .map_err(|error| Error::Tool(format!("{name}: {error}: ")))?;
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr);
            return Err(Error::Tool(format!(
                "{name}: {}: {}",
                exit_description(status),
                stderr.trim()
            )));
        }
        Ok(stdout)
    }
}

async fn capped(stream: Option<impl AsyncRead + Unpin>, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(stream) = stream {
        stream
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
    }
    if bytes.len() > limit {
        return Err(std::io::Error::other("too much output"));
    }
    Ok(bytes)
}

pub fn tool_installed(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|folder| {
            std::fs::metadata(folder.join(tool))
                .is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o111 != 0)
        })
    })
}

pub fn missing_tools() -> Vec<&'static str> {
    REQUIRED_TOOLS
        .into_iter()
        .filter(|tool| !tool_installed(tool))
        .collect()
}

fn safe_to_read(data: &[u8], content_type: &str) -> bool {
    ImageFormat::from_mime_type(content_type)
        .and_then(|format| {
            ImageReader::with_format(Cursor::new(data), format)
                .into_dimensions()
                .ok()
        })
        .is_some_and(|(width, height)| u64::from(width) * u64::from(height) <= MAX_PICTURE_PIXELS)
}

fn image_extension(content_type: &str) -> Option<&'static str> {
    match content_type {
        "image/jpeg" => Some(".jpg"),
        "image/png" => Some(".png"),
        "image/webp" => Some(".webp"),
        _ => None,
    }
}

pub struct CommandExtractor {
    runner: Arc<dyn ToolRunner>,
    time_limit: Duration,
}

impl Default for CommandExtractor {
    fn default() -> Self {
        Self::new()
    }
}

struct Run<'a> {
    runner: &'a dyn ToolRunner,
    deadline: Instant,
}

impl Run<'_> {
    async fn tool(&self, name: &str, arguments: &[OsString]) -> Result<Vec<u8>, Error> {
        if Instant::now() >= self.deadline {
            return Err(Error::Tool(format!("{name}: context deadline exceeded: ")));
        }
        timeout_at(self.deadline, self.runner.run(name, arguments))
            .await
            .unwrap_or_else(|_| Err(Error::Tool(format!("{name}: signal: killed: "))))
    }

    async fn read_pdf(&self, folder: &Path, data: &[u8]) -> Result<String, Error> {
        let pdf = folder.join("document.pdf");
        write(&pdf, data, "write pdf")?;
        let layer = self
            .tool(
                "pdftotext",
                &[
                    "-layout".into(),
                    "-l".into(),
                    OCR_PAGE_LIMIT.into(),
                    pdf.clone().into(),
                    "-".into(),
                ],
            )
            .await;
        if let Ok(layer) = layer {
            let text = String::from_utf8_lossy(&layer);
            if text.trim().len() >= MIN_USEFUL_TEXT_LENGTH {
                return Ok(text.into_owned());
            }
        }
        let prefix = folder.join("page");
        self.tool(
            "pdftoppm",
            &[
                "-scale-to".into(),
                OCR_PAGE_PIXELS.into(),
                "-l".into(),
                OCR_PAGE_LIMIT.into(),
                "-png".into(),
                pdf.into(),
                prefix.into(),
            ],
        )
        .await?;
        let pages = rendered_pages(folder);
        if pages.is_empty() {
            return Err(Error::NoText);
        }
        self.ocr(&pages).await
    }

    async fn ocr(&self, images: &[PathBuf]) -> Result<String, Error> {
        let mut text = String::new();
        for image in images {
            let output = self
                .tool(
                    "tesseract",
                    &[image.into(), "-".into(), "-l".into(), "eng".into()],
                )
                .await?;
            text.push_str(&String::from_utf8_lossy(&output));
            text.push('\n');
        }
        if text.trim().is_empty() {
            return Err(Error::NoText);
        }
        Ok(text)
    }
}

fn write(path: &PathBuf, data: &[u8], context: &'static str) -> Result<(), Error> {
    verification::write_private(path, data)
        .map_err(|error| Error::Context(context, Box::new(error)))
}

fn rendered_pages(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut pages: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("page") && name.ends_with(".png")
        })
        .map(|entry| entry.path())
        .collect();
    pages.sort();
    pages
}

impl CommandExtractor {
    pub fn new() -> Self {
        Self::with_runner(Arc::new(CommandRunner), EXTRACT_DEADLINE)
    }

    pub fn with_runner(runner: Arc<dyn ToolRunner>, time_limit: Duration) -> Self {
        Self { runner, time_limit }
    }
}

#[async_trait]
impl TextExtractor for CommandExtractor {
    async fn extract(&self, data: &[u8], content_type: &str) -> Result<String, Error> {
        let run = Run {
            runner: self.runner.as_ref(),
            deadline: Instant::now() + self.time_limit,
        };
        let folder = verification::scratch_folder("proofscan-")
            .map_err(|error| Error::Context("make scratch folder", Box::new(error)))?;
        if content_type == "application/pdf" {
            return run.read_pdf(folder.path(), data).await;
        }
        let extension = image_extension(content_type).ok_or(Error::UnsupportedType)?;
        if !safe_to_read(data, content_type) {
            return Err(Error::UnsupportedType);
        }
        let image = folder.path().join(format!("document{extension}"));
        write(&image, data, "write image")?;
        run.ocr(&[image]).await
    }
}
