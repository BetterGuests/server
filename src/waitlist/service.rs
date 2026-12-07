use std::net::IpAddr;
use std::sync::Arc;

use uuid::Uuid;

use super::{Error, Signup, Store};

const MAX_EMAIL_BYTES: usize = 254;

pub struct WaitlistService {
    store: Arc<dyn Store>,
}

impl WaitlistService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }

    pub async fn join(&self, email: &str, country: &str) -> Result<(), Error> {
        let email = normalize_email(email)?;
        let country: String = country.trim().chars().map(upper).collect();
        if !country.is_empty() && !is_country_code(&country) {
            return Err(Error::InvalidCountry);
        }
        self.store
            .add(&Signup {
                id: Uuid::new_v4(),
                email,
                country,
            })
            .await
    }
}

fn upper(character: char) -> char {
    let mut mapped = character.to_uppercase();
    match (mapped.next(), mapped.next()) {
        (Some(single), None) => single,
        _ => character,
    }
}

fn is_country_code(country: &str) -> bool {
    matches!(country.as_bytes(), [b'A'..=b'Z', b'A'..=b'Z' | b'0'..=b'9'])
}

fn is_atext(character: char) -> bool {
    (character.is_ascii_graphic() || !character.is_ascii()) && !"()<>[]:;@\\,\"".contains(character)
}

fn is_dot_atom(text: &str) -> bool {
    text.split('.')
        .all(|atom| !atom.is_empty() && atom.chars().all(is_atext))
}

fn is_domain(domain: &str) -> bool {
    match domain.strip_prefix('[') {
        Some(literal) => literal
            .strip_suffix(']')
            .is_some_and(|address| address.parse::<IpAddr>().is_ok()),
        None => is_dot_atom(domain),
    }
}

fn normalize_email(raw: &str) -> Result<String, Error> {
    let email: String = raw
        .trim()
        .chars()
        .map(|character| character.to_lowercase().next().unwrap_or(character))
        .collect();
    if email.len() > MAX_EMAIL_BYTES {
        return Err(Error::InvalidEmail);
    }
    let valid = email.split_once('@').is_some_and(|(local, domain)| {
        is_dot_atom(local) && is_domain(domain) && domain.trim_matches('.').contains('.')
    });
    if valid {
        Ok(email)
    } else {
        Err(Error::InvalidEmail)
    }
}
