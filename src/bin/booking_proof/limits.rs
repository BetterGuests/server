use std::path::PathBuf;
use std::time::Duration;

pub const KEY_VARIABLE: &str = "STRIPE_SANDBOX_SECRET_KEY";
pub const USAGE: &str = "usage: booking_proof --links <file> [--wait-minutes <0 to 25>]";

const SANDBOX_PREFIX: &str = "sk_test_";
const DEFAULT_WAIT_MINUTES: u64 = 15;
const LONGEST_WAIT_MINUTES: u64 = 25;

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub links: PathBuf,
    pub wait: Duration,
}

pub fn options(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut arguments = arguments.into_iter();
    let mut links = None;
    let mut minutes = DEFAULT_WAIT_MINUTES;
    while let Some(name) = arguments.next() {
        let value = arguments.next().ok_or(USAGE)?;
        match name.as_str() {
            "--links" => links = Some(PathBuf::from(value)),
            "--wait-minutes" => {
                minutes = value
                    .parse()
                    .ok()
                    .filter(|minutes| *minutes <= LONGEST_WAIT_MINUTES)
                    .ok_or(USAGE)?;
            }
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(Options {
        links: links.ok_or(USAGE)?,
        wait: Duration::from_secs(minutes * 60),
    })
}

pub fn sandbox_key(value: Option<String>) -> Result<String, String> {
    value
        .filter(|key| key.len() > SANDBOX_PREFIX.len() && key.starts_with(SANDBOX_PREFIX))
        .filter(|key| key.bytes().all(|byte| byte.is_ascii_graphic()))
        .ok_or_else(|| {
            format!("{KEY_VARIABLE} must be a sandbox key that starts with {SANDBOX_PREFIX}")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn only_a_secret_sandbox_key_is_accepted_and_no_key_is_echoed() {
        let accepted = sandbox_key(Some("sk_test_abc".to_owned()));
        assert_eq!(accepted.as_deref(), Ok("sk_test_abc"));
        assert!(sandbox_key(None).is_err());
        for key in [
            "",
            "sk_test_",
            "sk_live_abc",
            "rk_test_abc",
            "rk_live_abc",
            "pk_test_abc",
            " sk_test_abc",
            "sk_test_abc\n",
            "xsk_test_abc",
        ] {
            let refusal = sandbox_key(Some(key.to_owned())).unwrap_err();
            assert!(!refusal.contains("abc"), "{refusal}");
        }
    }

    #[test]
    fn the_links_file_is_required_and_the_wait_is_limited() {
        let chosen = options(words("--links pages.txt")).unwrap();
        assert_eq!(chosen.links, PathBuf::from("pages.txt"));
        assert_eq!(chosen.wait, Duration::from_secs(15 * 60));
        let short = options(words("--wait-minutes 0 --links pages.txt")).unwrap();
        assert_eq!(short.wait, Duration::ZERO);
        for line in [
            "",
            "--links",
            "--wait-minutes 5",
            "--links pages.txt --wait-minutes 26",
            "--links pages.txt --wait-minutes soon",
            "--links pages.txt --live yes",
        ] {
            assert_eq!(options(words(line)), Err(USAGE.to_owned()), "{line}");
        }
    }
}
