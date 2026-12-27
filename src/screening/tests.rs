use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use image::RgbImage;
use sha2::{Digest, Sha256};

use super::models::{Model, read_saved, save};
use super::service::lines_in;
use super::*;
use crate::listings::{PhotoRefusal, PhotoVerdict};
use crate::object_store;
use crate::proof_scan::{Error, ToolRunner};

const PHONE_SIGN: &[u8] = include_bytes!("testdata/phone_sign.jpg");
const PHONE_SIGN_TURNED: &[u8] = include_bytes!("testdata/phone_sign_turned.jpg");
const WELCOME_SIGN: &[u8] = include_bytes!("testdata/welcome_sign.jpg");
const REFUSED_CONTACT: PhotoVerdict = PhotoVerdict::Refused(PhotoRefusal::CONTACT_DETAILS);

fn a_home() -> Scores {
    Scores {
        home: 0.97,
        business: 0.03,
        ..Scores::default()
    }
}

#[derive(Default)]
struct Scorer {
    scores: Option<Scores>,
    calls: AtomicUsize,
}

#[async_trait]
impl PhotoScorer for Scorer {
    async fn score(&self, photo: RgbImage) -> Result<Scores, ModelError> {
        assert_eq!(photo.dimensions(), (224, 224));
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.scores.ok_or(ModelError::NotReady)
    }
}

fn scoring(scores: Scores) -> Arc<Scorer> {
    Arc::new(Scorer {
        scores: Some(scores),
        ..Scorer::default()
    })
}

struct Tools {
    words: Option<String>,
    words_again: Option<String>,
    codes: Option<&'static str>,
}

#[async_trait]
impl ToolRunner for Tools {
    async fn run(&self, name: &str, arguments: &[OsString]) -> Result<Vec<u8>, Error> {
        let output = if name == "tesseract" {
            let copy = std::fs::read(&arguments[0]).expect("photo copy");
            assert!(copy.starts_with(b"\x89PNG"));
            let again = std::path::Path::new(&arguments[0]).ends_with("again.png");
            self.words_again
                .clone()
                .filter(|_| again)
                .or_else(|| self.words.clone())
        } else {
            assert_eq!(name, "ZXingReader");
            self.codes.map(str::to_owned)
        };
        output
            .map(String::into_bytes)
            .ok_or_else(|| Error::Tool(format!("{name}: exit status 1")))
    }
}

fn reading(words: &str) -> Tools {
    Tools {
        words: Some(words.to_owned()),
        words_again: None,
        codes: Some("No barcode found\n"),
    }
}

fn word(line: usize, confidence: &str, text: &str) -> String {
    format!("5\t1\t1\t1\t{line}\t1\t0\t0\t9\t9\t{confidence}\t{text}\n")
}

async fn verdict_of(scores: Scores, tools: Tools) -> PhotoVerdict {
    ScreeningService::with_runner(scoring(scores), Arc::new(tools))
        .screen(PHONE_SIGN, "image/jpeg")
        .await
        .expect("verdict")
}

#[tokio::test]
async fn a_photo_is_refused_for_contact_details_it_clearly_shows() {
    for (table, expected) in [
        (String::new(), PhotoVerdict::Passed),
        (
            word(1, "95", "Call") + &word(1, "91.5", "865-555-1234"),
            REFUSED_CONTACT,
        ),
        (
            word(1, "95", "865") + &word(1, "95", "555") + &word(1, "95", "1234"),
            REFUSED_CONTACT,
        ),
        (word(1, "95", "jane@example.com"), REFUSED_CONTACT),
        (word(1, "20", "865-555-1234"), PhotoVerdict::Passed),
        (
            word(1, "95", "86555") + &word(2, "95", "51234"),
            PhotoVerdict::Passed,
        ),
    ] {
        assert_eq!(
            verdict_of(a_home(), reading(&table)).await,
            expected,
            "{table}"
        );
    }
}

#[tokio::test]
async fn contact_details_seen_in_only_one_reading_do_not_refuse_a_photo() {
    let first = word(1, "95", "865-555-1234");
    for (again, expected) in [
        (String::new(), PhotoVerdict::Passed),
        (word(1, "95", "1 4 1"), PhotoVerdict::Passed),
        (
            word(1, "95", "865-555-1284"),
            PhotoVerdict::Unsure(PhotoRefusal::CONTACT_DETAILS),
        ),
        (word(1, "95", "865 555 1234"), REFUSED_CONTACT),
    ] {
        let tools = Tools {
            words_again: Some(again.clone()),
            ..reading(&first)
        };
        assert_eq!(verdict_of(a_home(), tools).await, expected, "{again}");
    }
}

#[tokio::test]
async fn a_photo_with_a_qr_code_is_refused() {
    let tools = Tools {
        words: Some(String::new()),
        words_again: None,
        codes: Some("photo.png QRCode \"https://pay.example.com\"\n"),
    };
    assert_eq!(verdict_of(a_home(), tools).await, REFUSED_CONTACT);
}

#[tokio::test]
async fn nothing_passes_when_any_part_of_the_check_fails() {
    let no_words = Tools {
        words: None,
        ..reading("")
    };
    let no_codes = Tools {
        codes: None,
        ..reading("")
    };
    for (scorer, tools) in [
        (scoring(a_home()), no_words),
        (scoring(a_home()), no_codes),
        (Arc::new(Scorer::default()), reading("")),
    ] {
        let service = ScreeningService::with_runner(scorer, Arc::new(tools));
        assert!(service.screen(PHONE_SIGN, "image/jpeg").await.is_err());
    }
    let service =
        ScreeningService::with_runner(Arc::new(PhotoModels::default()), Arc::new(reading("")));
    assert!(service.screen(PHONE_SIGN, "image/jpeg").await.is_err());
}

#[tokio::test]
async fn the_same_photo_is_only_checked_once() {
    let scorer = scoring(a_home());
    let service = ScreeningService::with_runner(scorer.clone(), Arc::new(reading("")));
    for _ in 0..3 {
        service
            .screen(PHONE_SIGN, "image/jpeg")
            .await
            .expect("verdict");
    }
    assert_eq!(scorer.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_file_that_cannot_be_opened_is_refused_without_a_check() {
    let scorer = scoring(a_home());
    let service = ScreeningService::with_runner(scorer.clone(), Arc::new(reading("")));
    let verdict = service.screen(b"junk", "image/jpeg").await;
    assert_eq!(
        verdict.expect("verdict"),
        PhotoVerdict::Refused(PhotoRefusal::NOT_A_PHOTO)
    );
    assert_eq!(scorer.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn only_clear_scores_decide_without_a_person() {
    let none = Scores::default();
    for (scores, expected) in [
        (a_home(), PhotoVerdict::Passed),
        (
            Scores {
                graphic: 0.99,
                ..none
            },
            PhotoVerdict::Refused(PhotoRefusal::UNRELATED),
        ),
        (
            Scores {
                scenery: 0.85,
                home: 0.15,
                ..none
            },
            PhotoVerdict::Unsure(PhotoRefusal::UNRELATED),
        ),
        (
            Scores {
                private: 0.9,
                ..none
            },
            PhotoVerdict::Refused(PhotoRefusal::PERSONAL_INFORMATION),
        ),
        (
            Scores {
                home: 0.6,
                violent: 0.4,
                ..none
            },
            PhotoVerdict::Unsure(PhotoRefusal::UNRELATED),
        ),
        (
            Scores {
                violent: 1.0,
                ..none
            },
            PhotoVerdict::Unsure(PhotoRefusal::UNRELATED),
        ),
        (
            Scores {
                nudity: 0.99,
                ..a_home()
            },
            PhotoVerdict::Unsure(PhotoRefusal::EXPLICIT),
        ),
        (
            Scores {
                nudity: 0.99,
                explicit: 0.98,
                ..none
            },
            PhotoVerdict::Refused(PhotoRefusal::EXPLICIT),
        ),
    ] {
        assert_eq!(scores.verdict(), expected, "{scores:?}");
    }
}

#[test]
fn unusable_model_outputs_give_no_scores() {
    assert!(Scores::from_outputs(&[1.0; 768], [0.0, 0.0]).is_some());
    assert!(Scores::from_outputs(&[1.0; 5], [0.0, 0.0]).is_none());
    assert!(Scores::from_outputs(&[0.0; 768], [0.0, 0.0]).is_none());
    assert!(Scores::from_outputs(&[f32::NAN; 768], [0.0, 0.0]).is_none());
    assert!(Scores::from_outputs(&[1.0; 768], [f32::NAN, 0.0]).is_none());
}

#[test]
fn words_are_joined_by_line() {
    let table = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n"
        .to_owned()
        + &word(1, "-1", "")
        + &word(1, "90", "Call")
        + &word(1, "90", "me")
        + &word(2, "90", "today");
    assert_eq!(lines_in(&table), ["Call me", "today"]);
}

#[tokio::test]
async fn real_signs_are_read() {
    if !missing_tools().is_empty() {
        eprintln!("photo tools are not installed");
        return;
    }
    let service = ScreeningService::new(scoring(a_home()));
    for (name, photo, expected) in [
        ("sign", PHONE_SIGN, REFUSED_CONTACT),
        ("turned", PHONE_SIGN_TURNED, REFUSED_CONTACT),
        ("welcome", WELCOME_SIGN, PhotoVerdict::Passed),
    ] {
        let verdict = service.screen(photo, "image/jpeg").await;
        assert_eq!(verdict.expect("verdict"), expected, "{name}");
    }
}

#[derive(Default)]
struct Bucket(Mutex<BTreeMap<String, Vec<u8>>>);

fn missing() -> object_store::Error {
    object_store::Error::Operation {
        operation: "read object",
        reason: "missing".to_owned(),
        code: None,
    }
}

#[async_trait]
impl object_store::Store for Bucket {
    async fn presign_upload(
        &self,
        _: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> Result<String, object_store::Error> {
        Err(missing())
    }

    async fn presign_download(&self, _: &str, _: Duration) -> Result<String, object_store::Error> {
        Err(missing())
    }

    async fn stat(&self, _: &str) -> Result<object_store::Info, object_store::Error> {
        Err(missing())
    }

    async fn read(&self, key: &str, _: u64) -> Result<Vec<u8>, object_store::Error> {
        let saved = self.0.lock().expect("bucket");
        saved.get(key).cloned().ok_or_else(missing)
    }

    async fn write(&self, key: &str, _: &str, data: Vec<u8>) -> Result<(), object_store::Error> {
        self.0.lock().expect("bucket").insert(key.to_owned(), data);
        Ok(())
    }
}

#[tokio::test]
async fn a_saved_model_comes_back_whole_and_is_not_trusted_once_changed() {
    let content: Vec<u8> = (0..(16 << 20) + 5)
        .map(|index: u32| index.to_le_bytes()[0])
        .collect();
    let model = Model {
        name: "test",
        url: "",
        checksum: Box::leak(hex::encode(Sha256::digest(&content)).into_boxed_str()),
        bytes: content.len(),
    };
    let bucket = Bucket::default();
    assert!(read_saved(&bucket, &model).await.is_err());
    let file = tempfile::NamedTempFile::new().expect("file");
    std::fs::write(file.path(), &content).expect("write");
    save(&bucket, &model, file.path()).await.expect("save");
    let keys: Vec<String> = bucket.0.lock().expect("bucket").keys().cloned().collect();
    assert_eq!(keys.len(), 2);
    let back = read_saved(&bucket, &model).await.expect("saved");
    assert!(std::fs::read(back.path()).expect("read") == content);

    bucket
        .0
        .lock()
        .expect("bucket")
        .insert(keys[1].clone(), vec![9; 5]);
    assert!(matches!(
        read_saved(&bucket, &model).await,
        Err(ModelError::Checksum(_))
    ));
}
