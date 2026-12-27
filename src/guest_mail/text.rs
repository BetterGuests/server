use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};

use crate::third_party_integrations::pms::plain_text;

fn compiled(source: &str) -> Regex {
    Regex::new(source).expect("email pattern")
}

static LINKS: LazyLock<Regex> = LazyLock::new(|| compiled(r"(?i)https?://\S+"));
static MEDIA: LazyLock<Regex> = LazyLock::new(|| compiled(r"\[(?:Photo|Video)\]"));
static REPLY_ABOVE: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?i)reply\s+above\s+this\s+line\.?"));
static HIDDEN_MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    compiled(r"(?is)<style\b.*?</style>|<script\b.*?</script>|<title\b.*?</title>|<!--.*?-->")
});
static QUOTE_STARTS: LazyLock<Regex> = LazyLock::new(|| {
    compiled(
        r"(?m)^[ \t]*(?:>|On [^\n]+(?:\n[^\n]+){0,2}wrote:[ \t]*$|-{2,} ?Original Message|_{10,}|From: [^\n]+@|This message was sent using )",
    )
});
static PHONE_SIGNATURE: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?m)^[ \t]*Sent from my [^\n]*$"));

pub(crate) fn key(body: &str) -> Vec<u8> {
    let body = LINKS.replace_all(body, "");
    let body = MEDIA.replace_all(&body, "");
    let letters: String = body
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    let compared = if letters.is_empty() {
        body.split_whitespace().collect()
    } else {
        letters
    };
    Sha256::digest(compared.as_bytes()).to_vec()
}

fn readable(text: &str, html: &str) -> String {
    if text.trim().is_empty() {
        plain_text(&HIDDEN_MARKUP.replace_all(html, ""))
    } else {
        text.replace("\r\n", "\n").replace('\0', "")
    }
}

pub fn host_message(text: &str, html: &str) -> Option<String> {
    let whole = readable(text, html);
    let marker = REPLY_ABOVE.find(&whole)?;
    let body = whole[marker.end()..].trim();
    (!body.is_empty()).then(|| body.to_owned())
}

pub fn new_part(text: &str, html: &str) -> String {
    let whole = readable(text, html);
    let end = QUOTE_STARTS
        .find(&whole)
        .map_or(whole.len(), |quote| quote.start());
    PHONE_SIGNATURE
        .replace_all(&whole[..end], "")
        .trim()
        .to_owned()
}

pub fn mailbox(value: &str) -> (String, String) {
    let (name, address) = match value.rsplit_once('<') {
        Some((name, address)) => (name, address.trim_end().trim_end_matches('>')),
        None => ("", value),
    };
    let name: String = name
        .chars()
        .filter(|character| !character.is_control() && !"\"<>\\".contains(*character))
        .collect();
    (name.trim().to_owned(), address.trim().to_lowercase())
}

pub fn domain(address: &str) -> &str {
    address.rsplit_once('@').map_or("", |(_, domain)| domain)
}

fn header<'a>(headers: &'a BTreeMap<String, String>, wanted: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
        .map(|(_, value)| value.as_str())
}

pub fn sent_by_a_machine(headers: &BTreeMap<String, String>) -> bool {
    header(headers, "auto-submitted").is_some_and(|value| !value.trim().eq_ignore_ascii_case("no"))
        || header(headers, "x-autoreply").is_some()
        || header(headers, "x-autorespond").is_some()
}

pub fn is_forged(headers: &BTreeMap<String, String>) -> bool {
    header(headers, "authentication-results")
        .is_some_and(|results| results.to_lowercase().contains("dmarc=fail"))
}
