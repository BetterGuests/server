use std::fmt;

use super::Error;
use crate::identity::MIN_SECRET_BYTES;

#[derive(Clone)]
pub struct Config {
    pub base_url: String,
    pub secret: Vec<u8>,
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Config")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

fn private_or_tls(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    let rest = rest.strip_prefix("//")?;
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, path) = rest
        .find('/')
        .map_or((rest, ""), |slash| rest.split_at(slash));
    let forbidden = |character: char| {
        character.is_whitespace() || character.is_control() || "\\@%".contains(character)
    };
    if !query.is_empty() || !(path.is_empty() || path == "/") || authority.contains(forbidden) {
        return None;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => {
            let (host, after) = bracketed.split_once(']')?;
            let port = if after.is_empty() {
                ""
            } else {
                after.strip_prefix(':')?
            };
            (host, port)
        }
        None => authority.rsplit_once(':').unwrap_or((authority, "")),
    };
    if host.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let private = host.ends_with(".railway.internal") || host == "localhost" || host == "127.0.0.1";
    let allowed = scheme == "https" || (scheme == "http" && private);
    allowed.then(|| format!("{scheme}://{authority}"))
}

impl Config {
    pub fn from_env() -> Result<Option<Self>, Error> {
        Self::from_lookup(|name| std::env::var(name).unwrap_or_default())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> Result<Option<Self>, Error> {
        let raw = lookup("IDENTITY_SERVICE_URL");
        let raw = raw.trim();
        let secret = lookup("IDENTITY_SERVICE_SECRET");
        if raw.is_empty() && secret.is_empty() {
            return Ok(None);
        }
        if raw.is_empty() || secret.is_empty() {
            return Err(Error::NotConfigured);
        }
        if secret.len() < MIN_SECRET_BYTES {
            return Err(Error::WeakServiceSecret);
        }
        let base_url = private_or_tls(raw).ok_or(Error::BadServiceUrl)?;
        Ok(Some(Self {
            base_url,
            secret: secret.into_bytes(),
        }))
    }
}
