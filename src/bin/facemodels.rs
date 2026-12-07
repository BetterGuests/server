use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use betterguests::face_match::{DEFAULT_MODEL_DIRECTORY, DETECTOR, Model, RECOGNIZER};
use betterguests::logging;

const DOWNLOAD_DEADLINE: Duration = Duration::from_secs(5 * 60);
const MAX_MODEL_BYTES: usize = 64 << 20;
const USAGE: &str = "Usage of facemodels:
  -dir string
    \twhere to put the verified models (default \"src/face_match/models\")
  -from string
    \tcopy from this folder instead of downloading";

#[derive(Debug, PartialEq)]
struct Flags {
    directory: String,
    from: String,
}

#[derive(Debug, PartialEq)]
enum Refusal {
    Help,
    Invalid(String),
}

fn flags(arguments: impl IntoIterator<Item = String>) -> Result<Flags, Refusal> {
    let mut parsed = Flags {
        directory: DEFAULT_MODEL_DIRECTORY.to_owned(),
        from: String::new(),
    };
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let Some(flag) = argument.strip_prefix('-').filter(|rest| !rest.is_empty()) else {
            break;
        };
        let flag = flag.strip_prefix('-').unwrap_or(flag);
        if flag.is_empty() {
            break;
        }
        let (name, inline) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (flag, None),
        };
        let target = match name {
            "dir" => &mut parsed.directory,
            "from" => &mut parsed.from,
            "h" | "help" => return Err(Refusal::Help),
            _ => {
                return Err(Refusal::Invalid(format!(
                    "flag provided but not defined: -{name}"
                )));
            }
        };
        *target = inline
            .or_else(|| arguments.next())
            .ok_or_else(|| Refusal::Invalid(format!("flag needs an argument: -{name}")))?;
    }
    Ok(parsed)
}

async fn download(client: &reqwest::Client, source: &str) -> anyhow::Result<Vec<u8>> {
    let mut response = client.get(source).send().await?;
    anyhow::ensure!(
        response.status() == reqwest::StatusCode::OK,
        "download answered {}",
        response.status()
    );
    let mut content = Vec::new();
    while content.len() < MAX_MODEL_BYTES {
        let Some(chunk) = response.chunk().await? else {
            break;
        };
        content.extend_from_slice(&chunk);
    }
    content.truncate(MAX_MODEL_BYTES);
    Ok(content)
}

async fn install(
    directory: &str,
    model: &Model,
    read: impl Future<Output = anyhow::Result<Vec<u8>>>,
) -> anyhow::Result<()> {
    let path = Path::new(directory).join(model.file);
    if std::fs::read(&path).is_ok_and(|present| model.verify(&present).is_ok()) {
        return Ok(());
    }
    let content = read.await?;
    model.verify(&content)?;
    std::fs::create_dir_all(directory)?;
    std::fs::write(path, content)?;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    logging::configure(None);
    let flags = match flags(std::env::args().skip(1)) {
        Ok(flags) => flags,
        Err(Refusal::Help) => {
            eprintln!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(Refusal::Invalid(reason)) => {
            eprintln!("{reason}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + DOWNLOAD_DEADLINE;
    for model in [DETECTOR, RECOGNIZER] {
        let read = async {
            if flags.from.is_empty() {
                tokio::time::timeout_at(deadline, download(&client, model.source))
                    .await
                    .map_err(|_| anyhow::anyhow!("context deadline exceeded"))?
            } else {
                Ok(std::fs::read(Path::new(&flags.from).join(model.file))?)
            }
        };
        if let Err(error) = install(&flags.directory, &model, read).await {
            tracing::error!(
                model = model.file,
                error = format!("{error:#}"),
                "Face model setup failed"
            );
            return ExitCode::FAILURE;
        }
        tracing::info!(model = model.file, "Face model verified");
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Result<Flags, Refusal> {
        flags(arguments.iter().map(|argument| argument.to_string()))
    }

    #[test]
    fn flags_are_read_in_every_go_spelling() {
        let expected = Flags {
            directory: "a".to_owned(),
            from: "b".to_owned(),
        };
        assert_eq!(parsed(&["-dir", "a", "--from=b"]), Ok(expected));
        assert_eq!(
            parsed(&[]).map(|flags| flags.directory),
            Ok(DEFAULT_MODEL_DIRECTORY.to_owned())
        );
        assert!(matches!(parsed(&["-nope"]), Err(Refusal::Invalid(_))));
        assert!(matches!(parsed(&["-dir"]), Err(Refusal::Invalid(_))));
    }

    #[tokio::test]
    async fn a_model_that_does_not_match_is_never_written() {
        let folder = tempfile::tempdir().expect("folder");
        let directory = folder.path().join("models");
        let directory = directory.to_str().expect("path");
        let refused = install(directory, &DETECTOR, async { Ok(b"tampered".to_vec()) }).await;
        assert!(refused.is_err());
        assert!(!Path::new(directory).join(DETECTOR.file).exists());
    }
}
