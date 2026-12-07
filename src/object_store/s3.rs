use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use jiff::Timestamp;
use rand::Rng;
use regex::Regex;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, RANGE};
use reqwest::{Response, StatusCode};
use rusty_s3::Method;
use url::Url;

use super::sniff::{SNIFF_BYTES, UNKNOWN_CONTENT_TYPE, content_matches};
use super::{Config, DEFAULT_REGION, Error, Info, Store};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_URL_LIFETIME: Duration = Duration::from_secs(15 * 60);
const SHORTEST_EXPIRY_SECONDS: u64 = 1;
const LONGEST_EXPIRY_SECONDS: u64 = 7 * 24 * 60 * 60;
const MAX_ATTEMPTS: u32 = 10;
const RETRY_UNIT: Duration = Duration::from_millis(200);
const RETRY_CAP: Duration = Duration::from_secs(1);
const MAX_ERROR_BODY_BYTES: usize = 64 << 10;
const MAX_OBJECT_NAME_BYTES: usize = 1024;

const RETRYABLE_STATUSES: [u16; 8] = [408, 429, 499, 500, 502, 503, 504, 520];
const RETRYABLE_CODES: [&str; 12] = [
    "RequestError",
    "RequestTimeout",
    "Throttling",
    "ThrottlingException",
    "RequestLimitExceeded",
    "RequestThrottled",
    "InternalError",
    "ExpiredToken",
    "ExpiredTokenException",
    "SlowDown",
    "SlowDownWrite",
    "SlowDownRead",
];

static BUCKET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9][A-Za-z0-9.\-_:]{1,61}[A-Za-z0-9]$").expect("bucket name pattern")
});
static IP_SHAPED_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]+\.){3}[0-9]+$").expect("address pattern"));

pub fn config_from_lookup(lookup: impl Fn(&str) -> String) -> Result<Option<Config>, Error> {
    let value = |name: &str| lookup(name).trim().to_owned();
    let mut config = Config {
        endpoint: value("S3_ENDPOINT"),
        bucket: value("S3_BUCKET"),
        region: value("S3_REGION"),
        access_key_id: value("S3_ACCESS_KEY_ID"),
        secret_access_key: value("S3_SECRET_ACCESS_KEY"),
        use_ssl: true,
        path_style: value("S3_URL_STYLE").eq_ignore_ascii_case("path"),
    };
    let required = [
        &config.endpoint,
        &config.bucket,
        &config.access_key_id,
        &config.secret_access_key,
    ];
    let filled = required.iter().filter(|value| !value.is_empty()).count();
    if filled == 0 {
        return Ok(None);
    }
    if filled != required.len() {
        return Err(Error::IncompleteConfig);
    }
    if config.region.is_empty() {
        config.region = DEFAULT_REGION.to_owned();
    }
    if config.endpoint.contains("://")
        && let Ok(parsed) = Url::parse(&config.endpoint)
        && let Some(host) = parsed.host_str()
    {
        config.use_ssl = parsed.scheme() != "http";
        config.endpoint = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
    }
    Ok(Some(config))
}

pub fn config_from_env() -> Result<Option<Config>, Error> {
    config_from_lookup(|name| std::env::var(name).unwrap_or_default())
}

pub struct S3Store {
    client: reqwest::Client,
    endpoint: Url,
    bucket: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
    path_style: bool,
}

struct Failure {
    reason: String,
    code: Option<String>,
}

impl Failure {
    fn plain(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            code: None,
        }
    }

    fn transport(error: reqwest::Error) -> Self {
        let error = error.without_url();
        let mut reason = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            reason = format!("{reason}: {cause}");
            source = cause.source();
        }
        Self::plain(reason)
    }

    fn during(self, operation: &'static str) -> Error {
        Error::Operation {
            operation,
            reason: self.reason,
            code: self.code,
        }
    }
}

struct Call<'a> {
    method: Method,
    key: &'a str,
    content_type: Option<&'a str>,
    range: Option<String>,
    body: Option<Bytes>,
}

impl<'a> Call<'a> {
    fn new(method: Method, key: &'a str) -> Self {
        Self {
            method,
            key,
            content_type: None,
            range: None,
            body: None,
        }
    }
}

fn endpoint_url(config: &Config) -> Result<Url, String> {
    let scheme = if config.use_ssl { "https" } else { "http" };
    let malformed = || {
        format!(
            "Endpoint: {} does not follow ip address or domain name standards.",
            config.endpoint
        )
    };
    let parsed = Url::parse(&format!("{scheme}://{}", config.endpoint)).map_err(|_| malformed())?;
    if parsed.path() != "/" {
        return Err("Endpoint url cannot have fully qualified paths.".to_owned());
    }
    let host = parsed.host_str().ok_or_else(malformed)?;
    let address = host.trim_start_matches('[').trim_end_matches(']');
    let valid_domain = !host.starts_with(['-', '_', '.'])
        && !host.ends_with(['-', '_'])
        && host.len() <= 255
        && !host.contains(|character: char| "`~!@#$%^&*()+={}[]|\\\"';:><?/".contains(character));
    if address.parse::<IpAddr>().is_err() && !valid_domain {
        return Err(malformed());
    }
    Ok(parsed)
}

fn check_bucket_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        return Err("Bucket name cannot be empty");
    }
    if name.contains(['/', '\\']) {
        return Err("Bucket name cannot contain path separators");
    }
    if name == "." || name == ".." {
        return Err("Bucket name cannot be a relative path element");
    }
    if name.len() < 3 {
        return Err("Bucket name cannot be shorter than 3 characters");
    }
    if name.len() > 63 {
        return Err("Bucket name cannot be longer than 63 characters");
    }
    if IP_SHAPED_NAME.is_match(name) {
        return Err("Bucket name cannot be an ip address");
    }
    if name.contains("..")
        || name.contains(".-")
        || name.contains("-.")
        || !BUCKET_NAME.is_match(name)
    {
        return Err("Bucket name contains invalid characters");
    }
    Ok(())
}

fn check_object_name(key: &str) -> Result<(), &'static str> {
    if key.trim().is_empty() {
        return Err("Object name cannot be empty");
    }
    if key.len() > MAX_OBJECT_NAME_BYTES {
        return Err("Object name cannot be longer than 1024 characters");
    }
    if key
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err("Object name cannot contain relative path segments");
    }
    Ok(())
}

fn encode_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn xml_text(body: &str, element: &str) -> Option<String> {
    let (_, after) = body.split_once(&format!("<{element}>"))?;
    let (text, _) = after.split_once(&format!("</{element}>"))?;
    Some(
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

fn error_response(status: StatusCode, body: &str) -> Failure {
    if let Some(code) = xml_text(body, "Code") {
        let reason = xml_text(body, "Message").unwrap_or_else(|| code.clone());
        return Failure {
            reason,
            code: Some(code),
        };
    }
    let (code, reason) = match status {
        StatusCode::NOT_FOUND => (
            "NoSuchKey".to_owned(),
            "The specified key does not exist.".to_owned(),
        ),
        StatusCode::FORBIDDEN => ("AccessDenied".to_owned(), "Access Denied.".to_owned()),
        StatusCode::CONFLICT => ("Conflict".to_owned(), "Bucket not empty.".to_owned()),
        StatusCode::PRECONDITION_FAILED => (
            "PreconditionFailed".to_owned(),
            "At least one of the pre-conditions you specified did not hold".to_owned(),
        ),
        _ => (status.to_string(), status.to_string()),
    };
    Failure {
        reason,
        code: Some(code),
    }
}

async fn read_up_to(mut response: Response, limit: usize) -> Result<Vec<u8>, reqwest::Error> {
    let mut data = Vec::new();
    while data.len() < limit {
        let Some(chunk) = response.chunk().await? else {
            break;
        };
        let wanted = chunk.len().min(limit - data.len());
        data.extend_from_slice(&chunk[..wanted]);
    }
    Ok(data)
}

fn header_text(headers: &HeaderMap, name: reqwest::header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn backoff(attempt: u32) -> Duration {
    let ceiling = RETRY_UNIT.saturating_mul(1 << attempt).min(RETRY_CAP);
    ceiling.mul_f64(1.0 - rand::rng().random::<f64>())
}

impl S3Store {
    pub fn new(config: Config) -> Result<Self, Error> {
        let endpoint = endpoint_url(&config).map_err(Error::CreateClient)?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .map_err(|error| Error::CreateClient(error.to_string()))?;
        Ok(Self {
            client,
            endpoint,
            bucket: config.bucket,
            region: config.region,
            access_key_id: config.access_key_id,
            secret_access_key: config.secret_access_key,
            path_style: config.path_style,
        })
    }

    pub fn from_env() -> Result<Option<Self>, Error> {
        config_from_env()?.map(Self::new).transpose()
    }

    fn object_url(&self, key: &str) -> Result<Url, String> {
        let host = self.endpoint.host_str().unwrap_or_default();
        let port = self
            .endpoint
            .port()
            .map(|port| format!(":{port}"))
            .unwrap_or_default();
        let scheme = self.endpoint.scheme();
        let (base, path) = if self.path_style {
            (
                format!("{scheme}://{host}{port}/"),
                format!("/{}/{}", self.bucket, encode_path(key)),
            )
        } else {
            (
                format!("{scheme}://{}.{host}{port}/", self.bucket),
                format!("/{}", encode_path(key)),
            )
        };
        let mut url = Url::parse(&base).map_err(|error| error.to_string())?;
        url.set_path(&path);
        Ok(url)
    }

    pub(super) fn presign_at(
        &self,
        now: Timestamp,
        method: Method,
        key: &str,
        expires: Duration,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<String, String> {
        check_bucket_name(&self.bucket)?;
        check_object_name(key)?;
        let seconds = expires.as_secs();
        if seconds < SHORTEST_EXPIRY_SECONDS {
            return Err("Expires cannot be lesser than 1 second.".to_owned());
        }
        if seconds > LONGEST_EXPIRY_SECONDS {
            return Err("Expires cannot be greater than 7 days.".to_owned());
        }
        let signed = rusty_s3::signing::sign(
            &now,
            method,
            self.object_url(key)?,
            &self.access_key_id,
            &self.secret_access_key,
            None,
            &self.region,
            seconds,
            query.iter().copied(),
            headers.iter().copied(),
        );
        Ok(signed.into())
    }

    pub(super) fn upload_url_at(
        &self,
        now: Timestamp,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> Result<String, Error> {
        let refused = |reason: String| Failure::plain(reason).during("presign put");
        if size_bytes <= 0 {
            return Err(refused("size must be positive".to_owned()));
        }
        let content_type = content_type
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let size = size_bytes.to_string();
        self.presign_at(
            now,
            Method::Put,
            key,
            expires,
            &[],
            &[("content-length", &size), ("content-type", &content_type)],
        )
        .map_err(refused)
    }

    pub(super) fn download_url_at(
        &self,
        now: Timestamp,
        key: &str,
        expires: Duration,
    ) -> Result<String, Error> {
        self.presign_at(now, Method::Get, key, expires, &[], &[])
            .map_err(|reason| Failure::plain(reason).during("presign get"))
    }

    pub(super) fn cacheable_download_url_at(
        &self,
        now: Timestamp,
        key: &str,
        expires: Duration,
    ) -> Result<String, Error> {
        let cache_control = format!("private, max-age={}", expires.as_secs());
        self.presign_at(
            now,
            Method::Get,
            key,
            expires,
            &[("response-cache-control", &cache_control)],
            &[],
        )
        .map_err(|reason| Failure::plain(reason).during("presign cacheable get"))
    }

    async fn attempt(&self, call: &Call<'_>) -> Result<Response, (Failure, bool)> {
        let signed_headers: Vec<(&str, &str)> = call
            .content_type
            .map(|content_type| ("content-type", content_type))
            .into_iter()
            .collect();
        let url = self
            .presign_at(
                Timestamp::now(),
                call.method,
                call.key,
                REQUEST_URL_LIFETIME,
                &[],
                &signed_headers,
            )
            .map_err(|reason| (Failure::plain(reason), false))?;
        let method = match call.method {
            Method::Head => reqwest::Method::HEAD,
            Method::Get => reqwest::Method::GET,
            Method::Put => reqwest::Method::PUT,
            Method::Post => reqwest::Method::POST,
            Method::Delete => reqwest::Method::DELETE,
        };
        let mut request = self.client.request(method, url);
        if let Some(content_type) = call.content_type {
            request = request.header(CONTENT_TYPE, content_type);
        }
        if let Some(range) = &call.range {
            request = request.header(RANGE, range);
        }
        if let Some(body) = &call.body {
            request = request
                .header(CONTENT_LENGTH, body.len())
                .body(body.clone());
        }
        let response = request
            .send()
            .await
            .map_err(|error| (Failure::transport(error), true))?;
        let status = response.status();
        if matches!(
            status,
            StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::PARTIAL_CONTENT
        ) {
            return Ok(response);
        }
        let body = read_up_to(response, MAX_ERROR_BODY_BYTES)
            .await
            .unwrap_or_default();
        let failure = error_response(status, &String::from_utf8_lossy(&body));
        let retryable = RETRYABLE_STATUSES.contains(&status.as_u16())
            || failure
                .code
                .as_deref()
                .is_some_and(|code| RETRYABLE_CODES.contains(&code));
        Err((failure, retryable))
    }

    async fn execute(&self, call: Call<'_>) -> Result<Response, Failure> {
        let mut attempt = 0;
        loop {
            match self.attempt(&call).await {
                Ok(response) => return Ok(response),
                Err((failure, retryable)) => {
                    if !retryable || attempt + 1 >= MAX_ATTEMPTS {
                        return Err(failure);
                    }
                    tokio::time::sleep(backoff(attempt)).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn read_head(&self, key: &str) -> Result<Vec<u8>, Error> {
        let during = |failure: Failure| failure.during("read object head");
        let mut call = Call::new(Method::Get, key);
        call.range = Some(format!("bytes=0-{}", SNIFF_BYTES - 1));
        let response = self.execute(call).await.map_err(during)?;
        read_up_to(response, SNIFF_BYTES)
            .await
            .map_err(|error| during(Failure::transport(error)))
    }
}

#[async_trait]
impl Store for S3Store {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> Result<String, Error> {
        self.upload_url_at(Timestamp::now(), key, content_type, size_bytes, expires)
    }

    async fn presign_download(&self, key: &str, expires: Duration) -> Result<String, Error> {
        self.download_url_at(Timestamp::now(), key, expires)
    }

    async fn presign_cacheable_download(
        &self,
        key: &str,
        expires: Duration,
    ) -> Result<String, Error> {
        self.cacheable_download_url_at(Timestamp::now(), key, expires)
    }

    async fn stat(&self, key: &str) -> Result<Info, Error> {
        let during = |failure: Failure| failure.during("stat object");
        let response = self
            .execute(Call::new(Method::Head, key))
            .await
            .map_err(during)?;
        let headers = response.headers();
        let size = match header_text(headers, CONTENT_LENGTH) {
            Some(length) => length
                .parse::<i64>()
                .map_err(|_| during(Failure::plain("Content-Length is not an integer")))?,
            None => -1,
        };
        let stored_type = header_text(headers, CONTENT_TYPE)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(UNKNOWN_CONTENT_TYPE)
            .to_owned();
        let head = self.read_head(key).await?;
        let content_type = if content_matches(&head, &stored_type) {
            stored_type
        } else {
            UNKNOWN_CONTENT_TYPE.to_owned()
        };
        Ok(Info { size, content_type })
    }

    async fn read(&self, key: &str, max_bytes: u64) -> Result<Vec<u8>, Error> {
        check_object_name(key).map_err(|reason| Failure::plain(reason).during("get object"))?;
        let during = |failure: Failure| failure.during("read object");
        let response = self
            .execute(Call::new(Method::Get, key))
            .await
            .map_err(during)?;
        let limit = usize::try_from(max_bytes.saturating_add(1)).unwrap_or(usize::MAX);
        let data = read_up_to(response, limit)
            .await
            .map_err(|error| during(Failure::transport(error)))?;
        if data.len() as u64 > max_bytes {
            return Err(Error::TooLarge(max_bytes));
        }
        Ok(data)
    }

    async fn write(&self, key: &str, content_type: &str, data: Vec<u8>) -> Result<(), Error> {
        let content_type = if content_type.is_empty() {
            UNKNOWN_CONTENT_TYPE
        } else {
            content_type
        };
        let mut call = Call::new(Method::Put, key);
        call.content_type = Some(content_type);
        call.body = Some(Bytes::from(data));
        self.execute(call)
            .await
            .map_err(|failure| failure.during("put object"))?;
        Ok(())
    }

    async fn remove(&self, key: &str) -> Result<(), Error> {
        let during = |failure: Failure| failure.during("remove object");
        let response = self
            .execute(Call::new(Method::Delete, key))
            .await
            .map_err(during)?;
        if response.status() != StatusCode::NO_CONTENT {
            return Err(during(error_response(response.status(), "")));
        }
        Ok(())
    }
}
