use std::time::Duration;

use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

use crate::logging::Fields;

const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
const TAGGED_FIELDS: [&str; 3] = ["method", "path", "event"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub dsn: String,
    pub environment: String,
    pub release: String,
}

impl Config {
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).unwrap_or_default())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> Self {
        let pick = |keys: &[&str]| {
            keys.iter()
                .map(|key| lookup(key).trim().to_owned())
                .find(|value| !value.is_empty())
                .unwrap_or_default()
        };
        let mut environment = pick(&["SENTRY_ENVIRONMENT", "RAILWAY_ENVIRONMENT_NAME"]);
        if environment.is_empty() {
            environment = "development".to_owned();
        }
        Self {
            dsn: pick(&["SENTRY_DSN"]),
            environment,
            release: pick(&["SENTRY_RELEASE", "RAILWAY_GIT_COMMIT_SHA"]),
        }
    }
}

pub struct SentryLayer;

pub struct Guard(Option<sentry::ClientInitGuard>);

impl Guard {
    pub fn flush(&self) {
        if let Some(client) = &self.0 {
            client.flush(Some(FLUSH_TIMEOUT));
        }
    }
}

pub fn install(config: Config) -> anyhow::Result<(Option<SentryLayer>, Guard)> {
    if config.dsn.is_empty() {
        return Ok((None, Guard(None)));
    }
    let dsn: sentry::types::Dsn = config
        .dsn
        .parse()
        .map_err(|error| anyhow::anyhow!("initialise sentry: {error}"))?;
    let mut options = sentry::ClientOptions::new();
    options.dsn = Some(dsn);
    options.environment = Some(config.environment.into());
    options.release = (!config.release.is_empty()).then(|| config.release.into());
    options.send_default_pii = false;
    options.attach_stacktrace = true;
    options.before_send = Some(std::sync::Arc::new(|mut event| {
        event.request = None;
        event.user = None;
        event.server_name = None;
        event.contexts.clear();
        Some(event)
    }));
    let guard = sentry::init(options);
    Ok((Some(SentryLayer), Guard(Some(guard))))
}

impl<S: Subscriber> Layer<S> for SentryLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if *event.metadata().level() != Level::ERROR
            || event.metadata().target().starts_with("sentry")
        {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let text = |value: &serde_json::Value| {
            value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string())
        };
        let message = fields.0.get("message").map(&text).unwrap_or_default();
        sentry::with_scope(
            |scope| {
                scope.set_level(Some(sentry::Level::Error));
                for key in TAGGED_FIELDS {
                    if let Some(value) = fields.0.get(key) {
                        scope.set_tag(key, text(value));
                    }
                }
                scope.set_tag("log_message", &message);
            },
            || {
                let captured = match fields.0.get("error") {
                    Some(error) => format!("{message}: {}", text(error)),
                    None => message.clone(),
                };
                sentry::capture_message(&captured, sentry::Level::Error);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use sentry::protocol::{Context as Detail, Event as Sent, Request, User};
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    fn sent_while(log: impl FnOnce()) -> Vec<Sent<'static>> {
        sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(Registry::default().with(SentryLayer), log);
        })
    }

    #[test]
    fn an_error_log_reaches_sentry_with_its_error_and_safe_tags() {
        let events = sent_while(|| {
            tracing::error!(
                error = "signature mismatch",
                path = "/api/v1/webhooks/stripe",
                method = "POST",
                "Stripe webhook"
            );
        });
        let [event] = &events[..] else {
            panic!("events = {events:?}");
        };
        assert_eq!(
            event.message.as_deref(),
            Some("Stripe webhook: signature mismatch")
        );
        assert_eq!(event.level, sentry::Level::Error);
        assert_eq!(event.tags["path"], "/api/v1/webhooks/stripe");
        assert_eq!(event.tags["method"], "POST");
        assert_eq!(event.tags["log_message"], "Stripe webhook");
    }

    #[test]
    fn lower_levels_never_reach_sentry() {
        let events = sent_while(|| {
            tracing::info!("Starting server");
            tracing::warn!(remote_addr = "203.0.113.9:4000", "Persona webhook rejected");
            tracing::debug!("noise");
        });
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn untagged_fields_are_never_sent() {
        let events = sent_while(|| {
            tracing::error!(
                error = "boom",
                remote_addr = "203.0.113.9:4000",
                account_id = "11111111-1111-1111-1111-111111111111",
                stack = "trace",
                "Start verification"
            );
        });
        let tags: Vec<&str> = events[0].tags.keys().map(String::as_str).collect();
        assert_eq!(tags, ["log_message"]);
        assert!(events[0].extra.is_empty());
    }

    fn config(dsn: &str) -> Config {
        Config {
            dsn: dsn.to_owned(),
            ..Config::default()
        }
    }

    #[test]
    fn without_a_dsn_nothing_is_installed_and_a_bad_one_is_an_error() {
        let (layer, guard) = install(config("")).expect("no dsn");
        assert!(layer.is_none() && guard.0.is_none());
        guard.flush();
        assert!(install(config("not a dsn")).is_err());
    }

    #[test]
    fn request_user_and_server_details_are_scrubbed_before_sending() {
        let (layer, guard) = install(config("http://public@127.0.0.1:9/1")).expect("install");
        assert!(layer.is_some());
        let client = guard.0.as_ref().expect("a client");
        let scrub = client.options().before_send.clone().expect("a scrubber");
        let mut event = Sent::new();
        event.request = Some(Request {
            data: Some("body".to_owned()),
            ..Request::default()
        });
        event.user = Some(User {
            email: Some("guest@example.com".to_owned()),
            ..User::default()
        });
        event.server_name = Some("railway-host".into());
        event
            .contexts
            .insert("device".to_owned(), Detail::Device(Box::default()));
        let scrubbed = scrub(event).expect("still sent");
        assert!(scrubbed.request.is_none());
        assert!(scrubbed.user.is_none());
        assert!(scrubbed.server_name.is_none());
        assert!(scrubbed.contexts.is_empty());
    }

    #[test]
    fn the_environment_and_release_fall_back_to_railway() {
        let railway = |key: &str| match key {
            "SENTRY_DSN" => " https://k@o.ingest.sentry.io/1 ".to_owned(),
            "RAILWAY_ENVIRONMENT_NAME" => "production".to_owned(),
            "RAILWAY_GIT_COMMIT_SHA" => "abc".to_owned(),
            _ => String::new(),
        };
        let config = Config::from_lookup(railway);
        assert_eq!(config.dsn, "https://k@o.ingest.sentry.io/1");
        assert_eq!(config.environment, "production");
        assert_eq!(config.release, "abc");
        let explicit = Config::from_lookup(|key| match key {
            "SENTRY_ENVIRONMENT" => "staging".to_owned(),
            "SENTRY_RELEASE" => "v1".to_owned(),
            other => railway(other),
        });
        assert_eq!(explicit.environment, "staging");
        assert_eq!(explicit.release, "v1");
        let empty = Config::from_lookup(|_| String::new());
        assert_eq!(empty.dsn, "");
        assert_eq!(empty.environment, "development");
    }
}
