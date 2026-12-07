use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};

use super::super::barcode_photo::{MAX_PHOTO_BYTES, MAX_PHOTO_PIXELS};
use super::super::{BarcodeReader, BarcodeScanner, Error};
use super::barcode::{american_license, barcode_text};

fn blank_photo(width: u32, height: u32) -> Vec<u8> {
    let mut encoded = Vec::new();
    PngEncoder::new(&mut encoded)
        .write_image(
            &vec![0; (width * height) as usize],
            width,
            height,
            ExtendedColorType::L8,
        )
        .unwrap();
    encoded
}

#[derive(Default)]
struct FakeScanner {
    answers: Vec<Vec<u8>>,
    fail: bool,
    calls: Mutex<Vec<Vec<String>>>,
}

#[async_trait]
impl BarcodeScanner for FakeScanner {
    async fn scan(&self, arguments: &[String]) -> Result<Vec<u8>, Error> {
        let mut calls = self.calls.lock().unwrap();
        calls.push(arguments.to_vec());
        if self.fail {
            return Err(Error::Scan("scanner is missing".to_owned()));
        }
        Ok(self
            .answers
            .get(calls.len() - 1)
            .cloned()
            .unwrap_or_default())
    }
}

fn reader(scanner: FakeScanner) -> (BarcodeReader, Arc<FakeScanner>) {
    let scanner = Arc::new(scanner);
    (BarcodeReader::with_scanner(scanner.clone()), scanner)
}

fn answering(answers: Vec<Vec<u8>>) -> (BarcodeReader, Arc<FakeScanner>) {
    reader(FakeScanner {
        answers,
        ..FakeScanner::default()
    })
}

#[tokio::test]
async fn stops_at_the_first_readable_attempt() {
    let good = barcode_text(&american_license()).into_bytes();
    let (reader, scanner) = answering(vec![Vec::new(), good]);
    let got = reader.read_license(&blank_photo(40, 20)).await.unwrap();
    assert_eq!(got.name.last, "MORGAN");
    assert_eq!(scanner.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn retries_with_a_sharpened_copy() {
    let good = barcode_text(&american_license()).into_bytes();
    let (reader, scanner) = answering(vec![Vec::new(), Vec::new(), good]);
    reader.read_license(&blank_photo(40, 20)).await.unwrap();
    let calls = scanner.calls.lock().unwrap();
    let last = calls.last().unwrap().last().unwrap();
    assert_eq!(
        Path::new(last).file_name().unwrap().to_str(),
        Some("sharpened.png")
    );
}

#[tokio::test]
async fn asks_only_for_the_license_barcode_with_the_same_arguments() {
    let (reader, scanner) = answering(Vec::new());
    let got = reader.read_license(&blank_photo(40, 20)).await;
    assert!(matches!(got, Err(Error::NotLicenseBarcode)));
    let calls = scanner.calls.lock().unwrap();
    let flags: Vec<_> = calls.iter().map(|call| call[..5].join(" ")).collect();
    assert_eq!(
        flags,
        [
            "-format PDF417 -binarizer local -bytes",
            "-format PDF417 -binarizer global -bytes",
            "-format PDF417 -binarizer local -bytes",
            "-format PDF417 -binarizer global -bytes",
        ]
    );
    assert!(!Path::new(&calls[0][5]).exists());
}

#[tokio::test]
async fn reads_accented_names() {
    let latin: Vec<u8> = barcode_text(&[
        "DAQA1234",
        "DCSMU\u{d1}OZ",
        "DACJOS\u{c9}",
        "DBB04091990",
        "DBA04092030",
    ])
    .chars()
    .map(|character| u8::try_from(u32::from(character)).unwrap())
    .collect();
    let (reader, _) = answering(vec![latin]);
    let got = reader.read_license(&blank_photo(40, 20)).await.unwrap();
    assert_eq!(got.name.first, "JOS\u{c9}");
    assert_eq!(got.name.last, "MU\u{d1}OZ");
}

#[tokio::test]
async fn refuses_unusable_photos_before_scanning() {
    let cases = [
        ("empty", Vec::new()),
        ("not image", b"%PDF-1.7".to_vec()),
        ("too large", vec![0; MAX_PHOTO_BYTES + 1]),
        (
            "too many pixels",
            blank_photo((MAX_PHOTO_PIXELS / 100 + 1) as u32, 100),
        ),
    ];
    for (case, photo) in cases {
        let (reader, scanner) = answering(Vec::new());
        let got = reader.read_license(&photo).await;
        assert!(matches!(got, Err(Error::UnusablePhoto)), "{case}");
        assert!(scanner.calls.lock().unwrap().is_empty(), "{case}");
    }
}

#[tokio::test]
async fn reports_a_scanner_failure_as_its_own_error() {
    let (reader, _) = reader(FakeScanner {
        fail: true,
        ..FakeScanner::default()
    });
    let got = reader.read_license(&blank_photo(40, 20)).await;
    assert!(matches!(got, Err(Error::Scan(message)) if message == "scanner is missing"));
}

#[tokio::test]
async fn decodes_a_generated_barcode() {
    let folder = tempfile::tempdir().unwrap();
    let text = folder.path().join("license.txt");
    let picture = folder.path().join("license.png");
    std::fs::write(&text, barcode_text(&american_license())).unwrap();
    let drawn = std::process::Command::new("ZXingWriter")
        .args(["-binary", "-scale", "3", "PDF417"])
        .args([&text, &picture])
        .output();
    let installed = std::process::Command::new("ZXingReader")
        .arg("-help")
        .output()
        .is_ok();
    if !installed || !drawn.is_ok_and(|output| output.status.success()) {
        eprintln!("skipped: ZXingReader or ZXingWriter cannot run the sample");
        return;
    }
    let photo = std::fs::read(&picture).unwrap();
    let got = BarcodeReader::new().read_license(&photo).await.unwrap();
    assert_eq!(got.document_number, "D12345678901");
    assert_eq!(got.birth_date, "1990-04-09");
}
