use std::collections::HashMap;
use std::io::Cursor;
use std::time::Instant;

use image::{GrayImage, ImageFormat};
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::face_match::detector::{
    Detection, LONGEST_SIDE, detect_faces, largest_face, suppress_overlaps,
};
use crate::face_match::graph::{Graph, Node};
use crate::face_match::matcher::Models;
use crate::face_match::onnx::parse_model;
use crate::face_match::picture::{Picture, decode_picture};
use crate::face_match::recognizer::{ALIGNED_LANDMARKS, aligned_face, face_template};
use crate::face_match::{DETECTOR, Error, Matcher, load};
use crate::identity::{FaceComparer, FaceMatchStatus};

pub(super) fn model_directory() -> String {
    std::env::var("IDENTITY_FACE_MODEL_DIR")
        .ok()
        .filter(|directory| !directory.is_empty())
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/src/face_match/models").to_owned())
}

pub(super) async fn loaded_matcher() -> Option<Matcher> {
    match load(&model_directory()).await {
        Ok(matcher) => Some(matcher),
        Err(Error::ReadModel { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound
                && std::env::var("FACEMATCH_REQUIRE_MODELS").as_deref() != Ok("1") =>
        {
            eprintln!("face models are not present; run cargo run --bin facemodels");
            None
        }
        Err(error) => panic!("{error}"),
    }
}

pub(super) fn test_file(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/src/face_match/testdata/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(path).expect("test file")
}

#[derive(Deserialize)]
struct ReferencePicture {
    #[serde(rename = "box")]
    bounds: Vec<f64>,
    landmarks: Vec<f64>,
    score: f64,
    template: Vec<f32>,
}

#[derive(Deserialize)]
struct Reference {
    pictures: HashMap<String, ReferencePicture>,
    similarity: f64,
}

fn opencv_reference() -> Reference {
    serde_json::from_slice(&test_file("reference.json")).expect("reference")
}

#[derive(Deserialize)]
struct GoPicture {
    faces: Vec<Vec<f64>>,
    template: Vec<f32>,
}

#[derive(Deserialize)]
struct GoReference {
    pictures: HashMap<String, GoPicture>,
    similarity: f64,
    decoded: HashMap<String, String>,
    stored_similarity: f64,
}

fn go_reference() -> GoReference {
    serde_json::from_slice(&test_file("go_reference.json")).expect("reference")
}

fn drawn_picture(name: &str) -> Picture {
    decode_picture(&test_file(name)).expect("picture")
}

fn as_jpeg(source: &Picture) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, 95);
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    encoder
        .encode(
            &source.pixels,
            source.width as u16,
            source.height as u16,
            ColorType::Rgb,
        )
        .expect("encode");
    out
}

fn blank_photo() -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    GrayImage::new(700, 600)
        .write_to(&mut out, ImageFormat::Png)
        .expect("encode");
    out.into_inner()
}

fn side_by_side(first: &Picture, second: &Picture) -> Picture {
    let mut joined = Picture::new(first.width + second.width, first.height.max(second.height));
    let row = |source: &Picture, y: usize| source.width * 3 * y..source.width * 3 * (y + 1);
    for y in 0..joined.height {
        let start = y * joined.width * 3;
        joined.pixels[start..start + first.width * 3].copy_from_slice(&first.pixels[row(first, y)]);
        let start = start + first.width * 3;
        joined.pixels[start..start + second.width * 3]
            .copy_from_slice(&second.pixels[row(second, y)]);
    }
    joined
}

fn never() -> CancellationToken {
    CancellationToken::new()
}

fn faces_in(models: &Models, source: &Picture) -> Vec<Detection> {
    detect_faces(&models.detector, source, &never()).expect("detect")
}

fn values(face: &Detection) -> Vec<f64> {
    let mut all = vec![face.score, face.left, face.top, face.width, face.height];
    all.extend(face.landmarks.iter().flat_map(|mark| [mark.x, mark.y]));
    all
}

#[tokio::test]
async fn detector_matches_opencv_on_drawn_faces() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    for (name, expected) in opencv_reference().pictures {
        let faces = faces_in(&matcher.models, &drawn_picture(&format!("{name}.png")));
        assert_eq!(faces.len(), 1, "{name}");
        let face = faces[0];
        assert!((face.score - expected.score).abs() <= 0.002, "{name} score");
        let got = [face.left, face.top, face.width, face.height];
        for (value, wanted) in got.iter().zip(&expected.bounds) {
            assert!((value - wanted).abs() <= 0.5, "{name} box {got:?}");
        }
        for (index, mark) in face.landmarks.iter().enumerate() {
            assert!(
                (mark.x - expected.landmarks[index * 2]).abs() <= 0.5
                    && (mark.y - expected.landmarks[index * 2 + 1]).abs() <= 0.5,
                "{name} landmark {index} at {mark:?}"
            );
        }
    }
}

#[tokio::test]
async fn recognizer_matches_opencv_on_the_same_aligned_picture() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    for (name, expected) in opencv_reference().pictures {
        let aligned = drawn_picture(&format!("{name}_aligned.png"));
        let template =
            face_template(&matcher.models.recognizer, &aligned, &never()).expect("template");
        assert_eq!(template.len(), expected.template.len());
        for (index, (value, wanted)) in template.iter().zip(&expected.template).enumerate() {
            assert!(
                (value - wanted).abs() <= 0.001,
                "{name} value {index}: {value}, OpenCV {wanted}"
            );
        }
    }
}

#[tokio::test]
async fn inference_agrees_with_the_go_implementation() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let expected = go_reference();
    for (name, wanted) in &expected.pictures {
        let picture = drawn_picture(name);
        if name.ends_with("_aligned.png") {
            let template =
                face_template(&matcher.models.recognizer, &picture, &never()).expect("template");
            for (value, wanted) in template.iter().zip(&wanted.template) {
                assert!((value - wanted).abs() <= 1e-5, "{name}: {value} {wanted}");
            }
            continue;
        }
        let faces = faces_in(&matcher.models, &picture);
        assert_eq!(faces.len(), wanted.faces.len(), "{name}");
        for (face, wanted) in faces.iter().zip(&wanted.faces) {
            for (value, wanted) in values(face).iter().zip(wanted) {
                assert!((value - wanted).abs() <= 1e-4, "{name}: {value} {wanted}");
            }
        }
    }
    let comparison = matcher
        .compare(&test_file("drawn_a.png"), &test_file("drawn_b.png"))
        .await
        .expect("compare");
    assert!(
        (comparison.score - expected.similarity).abs() <= 1e-6,
        "{} {}",
        comparison.score,
        expected.similarity
    );
}

#[tokio::test]
async fn whole_comparison_stays_close_to_opencv() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let (first, second) = (test_file("drawn_a.png"), test_file("drawn_b.png"));
    let started = Instant::now();
    let comparison = matcher.compare(&first, &second).await.expect("compare");
    eprintln!("two 640px pictures compared in {:?}", started.elapsed());
    let expected = opencv_reference().similarity;
    assert_eq!(comparison.status, FaceMatchStatus::Compared);
    assert!(
        (comparison.score - expected).abs() <= 0.01,
        "{comparison:?} {expected}"
    );
    assert!(!comparison.several_faces_in_selfie);
    let same = matcher.compare(&first, &first).await.expect("compare");
    assert!(same.score >= 0.999, "{same:?}");
}

#[tokio::test]
async fn reports_which_photo_has_no_face() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let (face, blank) = (test_file("drawn_a.png"), blank_photo());
    for (document, selfie, wanted) in [
        (&blank, &face, FaceMatchStatus::NotFoundOnDocument),
        (&face, &blank, FaceMatchStatus::NotFoundInSelfie),
    ] {
        let comparison = matcher.compare(document, selfie).await.expect("compare");
        assert_eq!(comparison.status, wanted);
        assert_eq!(comparison.score, 0.0);
    }
}

#[tokio::test]
async fn flags_several_faces_in_the_selfie() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let both = as_jpeg(&side_by_side(
        &drawn_picture("drawn_a.png"),
        &drawn_picture("drawn_b.png"),
    ));
    let comparison = matcher
        .compare(&test_file("drawn_a.png"), &both)
        .await
        .expect("compare");
    assert_eq!(comparison.status, FaceMatchStatus::Compared);
    assert!(comparison.several_faces_in_selfie);
}

#[tokio::test]
async fn finds_the_upright_face_in_a_sideways_photo() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let on_its_right = drawn_picture("drawn_a.png").turned_clockwise();
    let on_its_left = on_its_right.turned_clockwise().turned_clockwise();
    for (name, sideways) in [
        ("clockwise", on_its_right),
        ("counterclockwise", on_its_left),
    ] {
        let comparison = matcher
            .compare(&test_file("drawn_a.png"), &as_jpeg(&sideways))
            .await
            .expect("compare");
        assert_eq!(comparison.status, FaceMatchStatus::Compared, "{name}");
        assert!(comparison.score >= 0.9, "{name}: {comparison:?}");
    }
}

#[tokio::test]
async fn stops_when_time_runs_out() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let cancel = CancellationToken::new();
    cancel.cancel();
    let face = test_file("drawn_a.png");
    let comparison = matcher.compare_until(cancel, &face, &face).await;
    assert!(
        matches!(comparison, Err(Error::Cancelled)),
        "{comparison:?}"
    );
}

#[tokio::test]
async fn an_abandoned_comparison_frees_the_slot() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let face = test_file("drawn_a.png");
    let abandoned = tokio::time::timeout(
        std::time::Duration::from_millis(1),
        matcher.compare(&face, &face),
    )
    .await;
    assert!(abandoned.is_err());
    let slot = tokio::time::timeout(std::time::Duration::from_secs(20), matcher.busy.acquire())
        .await
        .expect("the slot comes back");
    assert!(slot.is_ok());
}

#[tokio::test]
async fn unreadable_photos_give_an_error_and_no_score() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let comparison = matcher
        .compare(b"not a photo", &test_file("drawn_a.png"))
        .await;
    assert_eq!(
        comparison.expect_err("refused").to_string(),
        "document photo: the photo can't be compared"
    );
}

fn broken_graph() -> Graph {
    Graph {
        nodes: vec![Node {
            operator: "Relu".to_owned(),
            inputs: vec!["missing".to_owned()],
            outputs: vec!["out".to_owned()],
            ..Node::default()
        }],
        outputs: vec!["out".to_owned()],
        ..Graph::default()
    }
}

fn crashing_graph() -> Graph {
    let mut graph = broken_graph();
    graph.nodes[0].operator = "Conv".to_owned();
    graph.nodes[0].inputs = vec!["input".to_owned(), "short".to_owned()];
    graph.weights.insert(
        "short".to_owned(),
        crate::face_match::ops::Tensor::new(vec![1, 3, 3, 3], Vec::new()),
    );
    graph
}

#[tokio::test]
async fn a_broken_model_is_recovered_as_an_error() {
    let source = as_jpeg(&Picture::new(64, 64));
    for graph in [broken_graph, crashing_graph] {
        let matcher = Matcher::new(graph(), graph());
        assert!(
            matcher.compare(&source, &source).await.is_err(),
            "a model that can't run must not produce a result"
        );
        assert_eq!(
            matcher.busy.available_permits(),
            1,
            "the comparison slot was not released"
        );
    }
}

#[tokio::test]
async fn refuses_a_model_that_does_not_match_its_checksum() {
    let directory = tempfile::tempdir().expect("folder");
    std::fs::write(directory.path().join(DETECTOR.file), b"tampered").expect("write");
    let refused = load(directory.path().to_str().expect("path")).await;
    assert!(matches!(refused, Err(Error::Checksum(file)) if file == DETECTOR.file));
}

#[tokio::test]
async fn refuses_to_start_without_models() {
    let directory = tempfile::tempdir().expect("folder");
    let refused = load(directory.path().to_str().expect("path")).await;
    assert!(matches!(
        refused,
        Err(Error::ReadModel { source, .. }) if source.kind() == std::io::ErrorKind::NotFound
    ));
}

#[cfg(feature = "facemodels")]
#[tokio::test]
async fn a_build_with_models_needs_no_directory() {
    load("").await.expect("embedded models");
}

#[cfg(not(feature = "facemodels"))]
#[tokio::test]
async fn a_build_without_models_says_so() {
    assert!(matches!(load("").await, Err(Error::NotBundled)));
}

#[test]
fn refuses_malformed_model_bytes() {
    for content in [&b""[..], b"junk", &[0x3a, 0xff, 0xff]] {
        assert!(parse_model(content).is_err(), "{content:?} parsed");
    }
}

#[test]
fn alignment_of_already_aligned_landmarks_keeps_the_picture() {
    let source = drawn_picture("drawn_a_aligned.png");
    let aligned = aligned_face(&source, &ALIGNED_LANDMARKS).expect("align");
    assert!(
        aligned.pixels == source.pixels,
        "identity alignment changed the picture"
    );
    assert!(
        aligned_face(&source, &Default::default()).is_err(),
        "collapsed landmarks must be refused"
    );
}

#[test]
fn four_clockwise_turns_return_the_same_picture() {
    let source = drawn_picture("drawn_a_aligned.png").shrunk_to(60);
    let mut turned = source.clone();
    for _ in 0..4 {
        turned = turned.turned_clockwise();
    }
    assert!(turned.pixels == source.pixels, "rotation lost pixels");
}

#[test]
fn shrinking_keeps_the_longest_side_within_the_limit() {
    let shrunk = Picture::new(4000, 3000).shrunk_to(LONGEST_SIDE);
    assert_eq!((shrunk.width, shrunk.height), (LONGEST_SIDE, 960));
}

#[test]
fn overlapping_detections_keep_the_best_one() {
    let face = |left: f64, size: f64, score: f64| Detection {
        left,
        width: size,
        height: size,
        score,
        ..Detection::default()
    };
    let kept = suppress_overlaps(vec![
        face(0.0, 100.0, 0.85),
        face(5.0, 100.0, 0.95),
        face(400.0, 200.0, 0.9),
    ]);
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].score, 0.95);
    assert_eq!(largest_face(&kept).map(|face| face.width), Some(200.0));
}

#[test]
fn jpeg_pixels_match_the_go_decoder() {
    let expected = go_reference();
    assert_eq!(expected.decoded.len(), 5);
    for (name, wanted) in expected.decoded {
        let pixels = Sha256::digest(&drawn_picture(&name).pixels);
        assert_eq!(hex::encode(pixels), wanted, "{name}");
    }
}

#[test]
fn damaged_jpegs_are_refused() {
    let whole = test_file("optimized_42.jpg");
    for length in [0, 2, 20, whole.len() / 2, whole.len() - 2] {
        assert!(decode_picture(&whole[..length]).is_err(), "{length}");
    }
    for position in (0..whole.len()).step_by(7) {
        let mut damaged = whole.clone();
        damaged[position] ^= 0xA5;
        let _ = decode_picture(&damaged);
    }
}

#[tokio::test]
async fn a_stored_photo_scores_as_it_did_in_go() {
    let Some(matcher) = loaded_matcher().await else {
        return;
    };
    let comparison = matcher
        .compare(&test_file("drawn_a.png"), &test_file("drawn_b_stored.jpg"))
        .await
        .expect("compare");
    let expected = go_reference().stored_similarity;
    assert!(
        (comparison.score - expected).abs() <= 1e-6,
        "{} {expected}",
        comparison.score
    );
}
