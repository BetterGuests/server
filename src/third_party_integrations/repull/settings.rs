use std::collections::HashSet;
use std::ops::RangeInclusive;

use chrono::TimeDelta;
use url::{Host, Url};
use uuid::Uuid;

const ENABLED_VARIABLE: &str = "REPULL_ENABLED";
const KEY_VARIABLE: &str = "REPULL_API_KEY";
const HOSTS_VARIABLE: &str = "REPULL_HOSTS";
const URL_VARIABLE: &str = "REPULL_API_URL";
const SYNC_VARIABLE: &str = "REPULL_SYNC_MINUTES";
const WEBHOOK_SECRET_VARIABLE: &str = "REPULL_WEBHOOK_SECRET";
const DEFAULT_URL: &str = "https://api.repull.dev";
const DEFAULT_SYNC_MINUTES: i64 = 240;
const SYNC_MINUTES_ALLOWED: RangeInclusive<i64> = 5..=1_440;

#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let usable = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic());
        usable.then(|| Self(value.to_owned()))
    }

    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ApiKey([hidden])")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct WebhookSecret(String);

impl WebhookSecret {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        (!value.is_empty()).then(|| Self(value.to_owned()))
    }

    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for WebhookSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WebhookSecret([hidden])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub(super) api_key: ApiKey,
    pub(super) base_url: String,
    pub(super) sync_every: TimeDelta,
    pub(super) webhook_secret: Option<WebhookSecret>,
    hosts: HashSet<Uuid>,
}

fn is_this_computer(address: &Url) -> bool {
    match address.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn base_url(raw: &str) -> Option<String> {
    let raw = match raw.trim() {
        "" => DEFAULT_URL,
        given => given,
    };
    let address = Url::parse(raw).ok()?;
    let private =
        address.scheme() == "https" || (address.scheme() == "http" && is_this_computer(&address));
    let plain = address.username().is_empty()
        && address.password().is_none()
        && address.query().is_none()
        && address.fragment().is_none();
    (private && plain).then(|| raw.trim_end_matches('/').to_owned())
}

fn hosts(raw: &str) -> HashSet<Uuid> {
    let mut hosts = HashSet::new();
    for entry in raw
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|entry| !entry.is_empty())
    {
        match Uuid::parse_str(entry) {
            Ok(host_id) if !host_id.is_nil() => {
                hosts.insert(host_id);
            }
            _ => tracing::error!(
                "{HOSTS_VARIABLE} has an entry that is not an account ID, so it is ignored"
            ),
        }
    }
    hosts
}

fn sync_every(raw: &str) -> TimeDelta {
    let minutes = match raw.trim() {
        "" => DEFAULT_SYNC_MINUTES,
        given => given
            .parse()
            .ok()
            .filter(|minutes| SYNC_MINUTES_ALLOWED.contains(minutes))
            .unwrap_or_else(|| {
                tracing::error!(
                    "{SYNC_VARIABLE} must be a whole number from {} to {}, so {DEFAULT_SYNC_MINUTES} is used",
                    SYNC_MINUTES_ALLOWED.start(),
                    SYNC_MINUTES_ALLOWED.end()
                );
                DEFAULT_SYNC_MINUTES
            }),
    };
    TimeDelta::minutes(minutes)
}

impl Settings {
    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> Option<Self> {
        if lookup(ENABLED_VARIABLE).trim() != "true" {
            return None;
        }
        let Some(api_key) = ApiKey::parse(&lookup(KEY_VARIABLE)) else {
            tracing::error!("Repull is off: {KEY_VARIABLE} is not set to a usable key");
            return None;
        };
        let Some(base_url) = base_url(&lookup(URL_VARIABLE)) else {
            tracing::error!("Repull is off: {URL_VARIABLE} is not a safe https address");
            return None;
        };
        let hosts = hosts(&lookup(HOSTS_VARIABLE));
        tracing::info!(hosts = hosts.len(), "Repull is on");
        Some(Self {
            api_key,
            base_url,
            sync_every: sync_every(&lookup(SYNC_VARIABLE)),
            webhook_secret: WebhookSecret::parse(&lookup(WEBHOOK_SECRET_VARIABLE)),
            hosts,
        })
    }

    pub fn on_for(&self, host_id: Uuid) -> bool {
        self.hosts.contains(&host_id)
    }
}
