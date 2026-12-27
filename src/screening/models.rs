use std::io::Read;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use image::RgbImage;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tract_onnx::prelude::*;

use super::scores::MODEL_EDGE;
use super::{PhotoScorer, Scores};
use crate::object_store;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const STALLED_DOWNLOAD: Duration = Duration::from_secs(30);
const FIRST_RETRY: Duration = Duration::from_secs(5);
const PART_BYTES: usize = 16 << 20;
const PART_TYPE: &str = "application/octet-stream";
const LONGEST_RETRY: Duration = Duration::from_secs(5 * 60);

type Runnable = Arc<TypedRunnableModel>;

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("photo models are still loading")]
    NotReady,
    #[error("download photo model: {0}")]
    Download(#[from] reqwest::Error),
    #[error("store photo model: {0}")]
    Store(#[from] std::io::Error),
    #[error("read saved photo model: {0}")]
    Saved(#[from] object_store::Error),
    #[error("photo model {0} does not match its checksum")]
    Checksum(&'static str),
    #[error("run photo model: {0}")]
    Run(String),
}

#[derive(Clone, Copy)]
pub(super) struct Model {
    pub name: &'static str,
    pub url: &'static str,
    pub checksum: &'static str,
    pub bytes: usize,
}

const CONTENT: Model = Model {
    name: "photo content",
    url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/dedd1e35000301332db9d8d769b3c0f9d5af72ad/onnx/vision_model.onnx",
    checksum: "c0573e3f4140c3a7c4e9cc5912bd6b26a033b46a6a8e8af26cbea262b163bcad",
    bytes: 371_807_752,
};

const NUDITY: Model = Model {
    name: "photo nudity",
    url: "https://huggingface.co/onnx-community/nsfw_image_detection-ONNX/resolve/1ceb3c7fe1e9f3f2507e6df577437f23a9149fd5/onnx/model_int8.onnx",
    checksum: "bdc941491cd09ae75c5f40b038a5cd64482fa4e2b5297747323c5cda31303920",
    bytes: 87_333_629,
};

struct Loaded {
    content: Runnable,
    nudity: Runnable,
}

#[derive(Default)]
pub struct PhotoModels {
    loaded: OnceLock<Arc<Loaded>>,
    loading: Mutex<()>,
    storage: Option<Arc<dyn object_store::Store>>,
}

impl PhotoModels {
    pub fn saved_in(storage: Option<Arc<dyn object_store::Store>>) -> Self {
        Self {
            storage,
            ..Self::default()
        }
    }

    pub async fn run(&self) {
        let mut wait = FIRST_RETRY;
        while let Err(error) = self.load().await {
            tracing::error!(%error, "Load photo models");
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(LONGEST_RETRY);
        }
    }

    pub async fn load(&self) -> Result<(), ModelError> {
        let _only_one = self.loading.lock().await;
        if self.loaded.get().is_some() {
            return Ok(());
        }
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(STALLED_DOWNLOAD)
            .build()?;
        let content = self.file(&client, CONTENT).await?;
        let nudity = self.file(&client, NUDITY).await?;
        let loaded = blocking(move || {
            Ok(Loaded {
                content: runnable(content.path())?,
                nudity: runnable(nudity.path())?,
            })
        })
        .await?;
        let _ = self.loaded.set(Arc::new(loaded));
        tracing::info!("Photo models ready");
        Ok(())
    }

    async fn file(
        &self,
        client: &reqwest::Client,
        model: Model,
    ) -> Result<NamedTempFile, ModelError> {
        let Some(storage) = self.storage.as_deref() else {
            return download(client, &model).await;
        };
        match read_saved(storage, &model).await {
            Ok(file) => return Ok(file),
            Err(error) => {
                tracing::info!(model = model.name, %error, "Photo model is not saved yet");
            }
        }
        let file = download(client, &model).await?;
        if let Err(error) = save(storage, &model, file.path()).await {
            tracing::warn!(model = model.name, %error, "Save photo model");
        }
        Ok(file)
    }
}

#[async_trait]
impl PhotoScorer for PhotoModels {
    async fn score(&self, photo: RgbImage) -> Result<Scores, ModelError> {
        let loaded = self.loaded.get().cloned().ok_or(ModelError::NotReady)?;
        blocking(move || {
            let input = tensor_of(&photo);
            let embedding = last_output(&loaded.content, input.clone())?;
            let nudity = last_output(&loaded.nudity, input)?;
            let nudity = nudity
                .try_into()
                .map_err(|_| ModelError::Run("unexpected nudity scores".to_owned()))?;
            Scores::from_outputs(&embedding, nudity)
                .ok_or_else(|| ModelError::Run("unexpected content scores".to_owned()))
        })
        .await
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ModelError> + Send + 'static,
) -> Result<T, ModelError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ModelError::Run(error.to_string()))?
}

struct Incoming {
    model: Model,
    file: NamedTempFile,
    writer: tokio::fs::File,
    digest: Sha256,
    received: usize,
}

impl Incoming {
    async fn new(model: &Model) -> Result<Self, ModelError> {
        let file = tempfile::Builder::new().prefix("photo-model-").tempfile()?;
        let writer = tokio::fs::File::create(file.path()).await?;
        Ok(Self {
            model: *model,
            file,
            writer,
            digest: Sha256::new(),
            received: 0,
        })
    }

    async fn add(&mut self, chunk: &[u8]) -> Result<(), ModelError> {
        self.received += chunk.len();
        if self.received > self.model.bytes {
            return Err(ModelError::Checksum(self.model.name));
        }
        self.digest.update(chunk);
        self.writer.write_all(chunk).await?;
        Ok(())
    }

    async fn verified(mut self) -> Result<NamedTempFile, ModelError> {
        self.writer.flush().await?;
        if hex::encode(self.digest.finalize()) != self.model.checksum {
            return Err(ModelError::Checksum(self.model.name));
        }
        Ok(self.file)
    }
}

async fn download(client: &reqwest::Client, model: &Model) -> Result<NamedTempFile, ModelError> {
    let mut response = client.get(model.url).send().await?.error_for_status()?;
    let mut incoming = Incoming::new(model).await?;
    while let Some(chunk) = response.chunk().await? {
        incoming.add(&chunk).await?;
    }
    incoming.verified().await
}

fn part_key(model: &Model, part: usize) -> String {
    format!("photo-models/{}/{part}", model.checksum)
}

pub(super) async fn read_saved(
    storage: &dyn object_store::Store,
    model: &Model,
) -> Result<NamedTempFile, ModelError> {
    let mut incoming = Incoming::new(model).await?;
    for part in 0..model.bytes.div_ceil(PART_BYTES) {
        let data = storage
            .read(&part_key(model, part), PART_BYTES as u64)
            .await?;
        incoming.add(&data).await?;
    }
    incoming.verified().await
}

pub(super) async fn save(
    storage: &dyn object_store::Store,
    model: &Model,
    path: &Path,
) -> Result<(), ModelError> {
    let mut file = std::fs::File::open(path)?;
    for part in 0..model.bytes.div_ceil(PART_BYTES) {
        let mut data = Vec::new();
        file.by_ref()
            .take(PART_BYTES as u64)
            .read_to_end(&mut data)?;
        storage
            .write(&part_key(model, part), PART_TYPE, data)
            .await?;
    }
    Ok(())
}

fn failed(error: TractError) -> ModelError {
    ModelError::Run(format!("{error:#}"))
}

fn runnable(path: &Path) -> Result<Runnable, ModelError> {
    let edge = MODEL_EDGE as usize;
    tract_onnx::onnx()
        .with_ignore_output_shapes(true)
        .with_ignore_value_info(true)
        .model_for_path(path)
        .and_then(|model| model.with_input_fact(0, f32::fact([1, 3, edge, edge]).into()))
        .and_then(|model| model.into_optimized())
        .and_then(|model| model.into_runnable())
        .map_err(failed)
}

pub(super) fn tensor_of(photo: &RgbImage) -> Tensor {
    let edge = MODEL_EDGE as usize;
    tract_ndarray::Array4::from_shape_fn((1, 3, edge, edge), |(_, channel, row, column)| {
        f32::from(photo.get_pixel(column as u32, row as u32)[channel]) / 127.5 - 1.0
    })
    .into()
}

fn last_output(model: &Runnable, input: Tensor) -> Result<Vec<f32>, ModelError> {
    let outputs = model.run(tvec!(input.into())).map_err(failed)?;
    let last = outputs
        .last()
        .ok_or_else(|| ModelError::Run("no output".to_owned()))?;
    let values = last.to_plain_array_view::<f32>().map_err(failed)?;
    Ok(values.iter().copied().collect())
}
