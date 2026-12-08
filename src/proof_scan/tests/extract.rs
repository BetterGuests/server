use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use super::super::*;
use super::UTILITY_BILL;

#[derive(Default)]
struct FakeTools {
    calls: Mutex<Vec<(String, Vec<OsString>)>>,
    outputs: Vec<(&'static str, &'static str)>,
}

impl FakeTools {
    fn answering(outputs: &[(&'static str, &'static str)]) -> Arc<Self> {
        Arc::new(Self {
            outputs: outputs.to_vec(),
            ..Self::default()
        })
    }

    fn names(&self) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls.iter().map(|(name, _)| name.clone()).collect()
    }
}

#[async_trait]
impl ToolRunner for FakeTools {
    async fn run(&self, name: &str, arguments: &[OsString]) -> Result<Vec<u8>, Error> {
        self.calls
            .lock()
            .unwrap()
            .push((name.to_owned(), arguments.to_vec()));
        if name == "pdftoppm" {
            let mut page = arguments.last().unwrap().clone();
            page.push("-1.png");
            std::fs::write(page, "png").unwrap();
        }
        let output = self.outputs.iter().find(|(tool, _)| *tool == name);
        Ok(output.map_or("", |(_, text)| *text).into())
    }
}

async fn extract(tools: &Arc<FakeTools>, data: &str, content_type: &str) -> Result<String, Error> {
    let image = image_of(8, 8, content_type);
    let data = if content_type == "application/pdf" {
        data.as_bytes()
    } else {
        &image
    };
    CommandExtractor::with_runner(tools.clone(), Duration::from_secs(90))
        .extract(data, content_type)
        .await
}

fn image_of(width: u32, height: u32, content_type: &str) -> Vec<u8> {
    let format = match content_type {
        "image/jpeg" => image::ImageFormat::Jpeg,
        _ => image::ImageFormat::Png,
    };
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_luma8(width, height)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

#[tokio::test]
async fn a_pdf_with_a_text_layer_skips_ocr() {
    let tools = FakeTools::answering(&[("pdftotext", UTILITY_BILL)]);

    let text = extract(&tools, "%PDF", "application/pdf").await.unwrap();

    assert_eq!(text, UTILITY_BILL);
    assert_eq!(tools.names(), ["pdftotext"]);
}

#[tokio::test]
async fn a_scanned_pdf_falls_back_to_ocr() {
    let tools = FakeTools::answering(&[("pdftotext", "  "), ("tesseract", UTILITY_BILL)]);

    let text = extract(&tools, "%PDF", "application/pdf").await.unwrap();

    assert!(text.contains("COAWETTE"));
    assert_eq!(tools.names(), ["pdftotext", "pdftoppm", "tesseract"]);
    let calls = tools.calls.lock().unwrap();
    let pdf = PathBuf::from(&calls[0].1[3]);
    let folder = pdf.parent().unwrap();
    let page = folder.join("page");
    let rendered = folder.join("page-1.png");
    let expected: [Vec<OsString>; 3] = [
        vec![
            "-layout".into(),
            "-l".into(),
            "3".into(),
            pdf.clone().into(),
            "-".into(),
        ],
        vec![
            "-scale-to".into(),
            "2800".into(),
            "-l".into(),
            "3".into(),
            "-png".into(),
            pdf.clone().into(),
            page.into(),
        ],
        vec![rendered.into(), "-".into(), "-l".into(), "eng".into()],
    ];
    for (call, want) in calls.iter().zip(expected) {
        assert_eq!(call.1, want, "{}", call.0);
    }
}

#[tokio::test]
async fn an_image_is_read_with_ocr() {
    let tools = FakeTools::answering(&[("tesseract", UTILITY_BILL)]);

    extract(&tools, "jpg", "image/jpeg").await.unwrap();

    assert_eq!(tools.names(), ["tesseract"]);
}

#[tokio::test]
async fn heic_is_not_supported() {
    let tools = FakeTools::answering(&[]);

    let outcome = extract(&tools, "heic", "image/heic").await;

    assert!(matches!(outcome, Err(Error::UnsupportedType)));
    assert!(tools.names().is_empty());
}

#[tokio::test]
async fn an_image_with_no_text_is_reported() {
    let tools = FakeTools::answering(&[("tesseract", "\n")]);

    let outcome = extract(&tools, "png", "image/png").await;

    assert!(matches!(outcome, Err(Error::NoText)));
}

#[tokio::test]
async fn scratch_files_are_removed_afterwards() {
    let tools = FakeTools::answering(&[]);

    let _ = extract(&tools, "png", "image/png").await;

    let image = PathBuf::from(&tools.calls.lock().unwrap()[0].1[0]);
    let folder = image.parent().unwrap();
    assert!(!folder.exists(), "{folder:?}");
}

struct SlowTools;

#[async_trait]
impl ToolRunner for SlowTools {
    async fn run(&self, _: &str, _: &[OsString]) -> Result<Vec<u8>, Error> {
        tokio::time::sleep(Duration::from_secs(600)).await;
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn the_deadline_covers_the_whole_document() {
    let extractor = CommandExtractor::with_runner(Arc::new(SlowTools), Duration::from_millis(50));

    let outcome = extractor.extract(b"%PDF", "application/pdf").await;

    assert_eq!(
        outcome.unwrap_err().to_string(),
        "pdftoppm: context deadline exceeded: "
    );
}

#[tokio::test]
async fn a_failing_tool_is_described() {
    let arguments = ["-c".into(), "echo broken >&2; exit 3".into()];

    let failed = CommandRunner.run("sh", &arguments).await.unwrap_err();
    let missing = CommandRunner
        .run("betterguests-missing-tool", &[])
        .await
        .unwrap_err();

    assert_eq!(failed.to_string(), "sh: exit status 3: broken");
    assert_eq!(
        missing.to_string(),
        "betterguests-missing-tool: exec: \"betterguests-missing-tool\": executable file not found in $PATH: "
    );
}

#[tokio::test]
async fn tools_do_not_inherit_the_server_environment() {
    let seen = CommandRunner
        .run("sh", &["-c".into(), "env".into()])
        .await
        .unwrap();

    let seen = String::from_utf8(seen).unwrap();
    assert!(seen.contains("PATH="));
    assert!(!seen.contains("CARGO_MANIFEST_DIR="), "{seen}");
}

#[tokio::test]
async fn a_tool_that_prints_without_end_is_stopped() {
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        CommandRunner.run("sh", &["-c".into(), "exec yes".into()]),
    )
    .await
    .expect("the output was never capped");

    assert_eq!(outcome.unwrap_err().to_string(), "sh: too much output: ");
}

#[tokio::test]
async fn an_oversized_or_disguised_picture_is_not_given_to_ocr() {
    let tools = FakeTools::answering(&[("tesseract", UTILITY_BILL)]);
    let extractor = CommandExtractor::with_runner(tools.clone(), Duration::from_secs(90));

    let huge = extractor
        .extract(&image_of(8_000, 7_000, "image/png"), "image/png")
        .await;
    let disguised = extractor.extract(b"/etc/hostname\n", "image/png").await;

    assert!(matches!(huge, Err(Error::UnsupportedType)));
    assert!(matches!(disguised, Err(Error::UnsupportedType)));
    assert!(tools.names().is_empty());
}
