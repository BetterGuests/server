use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use super::photo::prepare;
use super::{ModelError, PhotoScorer};
use crate::contact_info;
use crate::listings::{BoxError, PhotoRefusal, PhotoScreener, PhotoVerdict};
use crate::proof_scan::{self, CommandRunner, ToolRunner};
use crate::verification;

const TEXT_TOOL: &str = "tesseract";
const CODE_TOOL: &str = "ZXingReader";
const CODE_FOUND: &str = "QRCode";
const SCREENING_DEADLINE: Duration = Duration::from_secs(45);
const PHOTOS_AT_ONCE: usize = 2;
const REMEMBERED_VERDICTS: usize = 500;
const MIN_WORD_CONFIDENCE: f64 = 60.0;
const WORD_COLUMNS: usize = 12;

type PhotoDigest = [u8; 32];

#[derive(Debug, thiserror::Error)]
pub enum ScreeningError {
    #[error("read photo: {0}")]
    Tool(#[from] proof_scan::Error),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("screen photo: deadline exceeded")]
    Deadline,
    #[error("prepare photo: {0}")]
    Prepare(#[source] BoxError),
}

pub fn missing_tools() -> Vec<&'static str> {
    [TEXT_TOOL, CODE_TOOL]
        .into_iter()
        .filter(|tool| !proof_scan::tool_installed(tool))
        .collect()
}

pub struct ScreeningService {
    runner: Arc<dyn ToolRunner>,
    scorer: Arc<dyn PhotoScorer>,
    turns: Semaphore,
    recent: Mutex<VecDeque<(PhotoDigest, PhotoVerdict)>>,
}

fn unprepared(error: impl Into<BoxError>) -> ScreeningError {
    ScreeningError::Prepare(error.into())
}

impl ScreeningService {
    pub fn new(scorer: Arc<dyn PhotoScorer>) -> Self {
        Self::with_runner(scorer, Arc::new(CommandRunner))
    }

    pub fn with_runner(scorer: Arc<dyn PhotoScorer>, runner: Arc<dyn ToolRunner>) -> Self {
        Self {
            runner,
            scorer,
            turns: Semaphore::new(PHOTOS_AT_ONCE),
            recent: Mutex::default(),
        }
    }

    pub async fn screen(
        &self,
        photo: &[u8],
        content_type: &str,
    ) -> Result<PhotoVerdict, ScreeningError> {
        let _turn = self.turns.acquire().await.map_err(unprepared)?;
        let digest: PhotoDigest = Sha256::digest(photo).into();
        if let Some(verdict) = self.remembered(&digest) {
            return Ok(verdict);
        }
        let verdict = tokio::time::timeout(SCREENING_DEADLINE, self.judge(photo, content_type))
            .await
            .map_err(|_| ScreeningError::Deadline)??;
        self.remember(digest, verdict.clone());
        Ok(verdict)
    }

    async fn judge(
        &self,
        photo: &[u8],
        content_type: &str,
    ) -> Result<PhotoVerdict, ScreeningError> {
        let (photo, content_type) = (photo.to_vec(), content_type.to_owned());
        let prepared = tokio::task::spawn_blocking(move || prepare(&photo, &content_type))
            .await
            .map_err(unprepared)?;
        let Some(prepared) = prepared else {
            return Ok(PhotoVerdict::Refused(PhotoRefusal::NOT_A_PHOTO));
        };
        let folder = verification::scratch_folder("photo-").map_err(unprepared)?;
        let path = folder.path().join("photo.png");
        verification::write_private(&path, &prepared.readable).map_err(unprepared)?;
        let score = async { Ok(self.scorer.score(prepared.square).await?) };
        let (words, code, scores) =
            tokio::try_join!(self.read_words(&path), self.has_code(&path), score)?;
        let verdict = scores.verdict();
        let advertises = code
            || lines_in(&words)
                .iter()
                .any(|line| contact_info::found(line));
        let worse = matches!(
            &verdict,
            PhotoVerdict::Refused(refusal) | PhotoVerdict::Unsure(refusal)
                if *refusal != PhotoRefusal::UNRELATED
        );
        if advertises && !worse {
            return Ok(PhotoVerdict::Refused(PhotoRefusal::CONTACT_DETAILS));
        }
        Ok(verdict)
    }

    async fn read_words(&self, photo: &Path) -> Result<String, ScreeningError> {
        let mut arguments: Vec<OsString> = vec![photo.into()];
        arguments.extend(["-", "-l", "eng", "--psm", "11", "tsv"].map(OsString::from));
        let output = self.runner.run(TEXT_TOOL, &arguments).await?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    async fn has_code(&self, photo: &Path) -> Result<bool, ScreeningError> {
        let arguments = [
            "-format".into(),
            CODE_FOUND.into(),
            "-1".into(),
            photo.into(),
        ];
        let output = self.runner.run(CODE_TOOL, &arguments).await?;
        Ok(String::from_utf8_lossy(&output).contains(CODE_FOUND))
    }

    fn remembered(&self, digest: &PhotoDigest) -> Option<PhotoVerdict> {
        self.recent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(known, _)| known == digest)
            .map(|(_, verdict)| verdict.clone())
    }

    fn remember(&self, digest: PhotoDigest, verdict: PhotoVerdict) {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if recent.len() >= REMEMBERED_VERDICTS {
            recent.pop_front();
        }
        recent.push_back((digest, verdict));
    }
}

#[async_trait]
impl PhotoScreener for ScreeningService {
    async fn screen(&self, photo: &[u8], content_type: &str) -> Result<PhotoVerdict, BoxError> {
        Ok(ScreeningService::screen(self, photo, content_type).await?)
    }
}

pub(super) fn lines_in(table: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = None;
    for row in table.lines() {
        let columns: Vec<&str> = row.splitn(WORD_COLUMNS, '\t').collect();
        let [
            _,
            page,
            block,
            paragraph,
            line,
            _,
            _,
            _,
            _,
            _,
            confidence,
            word,
        ] = columns[..]
        else {
            continue;
        };
        let sure = confidence
            .parse::<f64>()
            .is_ok_and(|confidence| confidence >= MIN_WORD_CONFIDENCE);
        if !sure || word.trim().is_empty() {
            continue;
        }
        let place = (page, block, paragraph, line);
        match lines.last_mut().filter(|_| current == Some(place)) {
            Some(text) => {
                text.push(' ');
                text.push_str(word.trim());
            }
            None => lines.push(word.trim().to_owned()),
        }
        current = Some(place);
    }
    lines
}
