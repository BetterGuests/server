use std::sync::LazyLock;

use regex::Regex;

const HIDDEN: &str = "[hidden]";

static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\b(?:sk|rk|ek|whsec)_[A-Za-z0-9_*]+",
        r"|\b[A-Za-z0-9_]+_secret_[A-Za-z0-9_]+",
        r"|\bBearer\s+\S+",
        r#"|https?:\\?/\\?/(?:accounts|connect|checkout|billing|hooks)\.stripe\.com[^\s"']*"#,
    ))
    .expect("the secret pattern is valid")
});

pub(super) fn redact(text: &str) -> String {
    SECRETS.replace_all(text, HIDDEN).into_owned()
}
