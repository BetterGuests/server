use std::collections::HashSet;

use uuid::Uuid;

use super::Feed;
use crate::stripe_api::is_test_key;

const ENABLED_VARIABLE: &str = "GUEST_PAYMENTS_ENABLED";
const HOSTS_VARIABLE: &str = "GUEST_PAYMENTS_HOSTS";
const WEB_URL_VARIABLE: &str = "APP_WEB_URL";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuestPayments {
    hosts: HashSet<Uuid>,
}

impl GuestPayments {
    pub fn from_lookup(lookup: impl Fn(&str) -> String, stripe_key: &str) -> Self {
        if lookup(ENABLED_VARIABLE).trim() != "true" {
            return Self::default();
        }
        if !is_test_key(stripe_key) {
            tracing::error!("Guest payments are off: they only work with a Stripe test key");
            return Self::default();
        }
        if lookup(WEB_URL_VARIABLE).trim().is_empty() {
            tracing::error!("Guest payments are off: {WEB_URL_VARIABLE} is not set");
            return Self::default();
        }
        let mut hosts = HashSet::new();
        for entry in lookup(HOSTS_VARIABLE)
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
        tracing::info!(hosts = hosts.len(), "Guest payments are on in test mode");
        Self { hosts }
    }

    pub fn on_for(&self, host_id: Uuid) -> bool {
        self.hosts.contains(&host_id)
    }

    pub fn on_for_anyone(&self) -> bool {
        !self.hosts.is_empty()
    }
}

pub fn signing_secrets(lookup: impl Fn(&str) -> String) -> Vec<(Feed, String)> {
    [
        (Feed::Platform, "STRIPE_WEBHOOK_SECRET"),
        (Feed::Connected, "STRIPE_CONNECT_WEBHOOK_SECRET"),
        (Feed::Accounts, "STRIPE_ACCOUNTS_WEBHOOK_SECRET"),
    ]
    .into_iter()
    .map(|(feed, variable)| (feed, lookup(variable).trim().to_owned()))
    .filter(|(_, secret)| !secret.is_empty())
    .collect()
}
