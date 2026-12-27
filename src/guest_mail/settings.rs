use std::collections::HashSet;

use uuid::Uuid;

use super::signature::Secret;

const DOMAIN_VARIABLE: &str = "GUEST_MAIL_DOMAIN";
const HOSTS_VARIABLE: &str = "GUEST_MAIL_HOSTS";
const SECRET_VARIABLE: &str = "RESEND_WEBHOOK_SECRET";

#[derive(Clone)]
pub struct Settings {
    pub(super) domain: String,
    pub(super) secret: Secret,
    hosts: HashSet<Uuid>,
}

fn is_domain(value: &str) -> bool {
    value.contains('.') && crate::email::is_valid(&format!("stay@{value}"))
}

impl Settings {
    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> Option<Self> {
        let domain = lookup(DOMAIN_VARIABLE).trim().to_lowercase();
        if domain.is_empty() {
            return None;
        }
        if !is_domain(&domain) {
            tracing::error!("Booking emails are off: {DOMAIN_VARIABLE} is not a domain");
            return None;
        }
        let Some(secret) = Secret::parse(lookup(SECRET_VARIABLE).trim()) else {
            tracing::error!("Booking emails are off: {SECRET_VARIABLE} is missing or wrong");
            return None;
        };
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
        tracing::info!(hosts = hosts.len(), "Booking emails are on");
        Some(Self {
            domain,
            secret,
            hosts,
        })
    }

    pub(super) fn on_for(&self, host_id: Uuid) -> bool {
        self.hosts.contains(&host_id)
    }

    pub(super) fn is_ours(&self, address: &str) -> bool {
        address
            .rsplit_once('@')
            .is_some_and(|(_, domain)| domain.eq_ignore_ascii_case(&self.domain))
    }
}
