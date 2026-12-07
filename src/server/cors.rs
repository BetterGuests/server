use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

pub const PREFLIGHT_CACHE_SECONDS: u32 = 600;
const ALLOWED_METHODS: [&str; 6] = ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
const ALLOWED_HEADERS: [&str; 3] = ["Authorization", "Content-Type", "Origin"];

pub struct Cors {
    any_origin: bool,
    origins: Vec<String>,
    wildcards: Vec<(String, String)>,
}

impl Cors {
    pub fn new(allowed: &[String]) -> Arc<Self> {
        let mut cors = Self {
            any_origin: allowed.is_empty() || allowed.iter().any(|origin| origin == "*"),
            origins: Vec::new(),
            wildcards: Vec::new(),
        };
        for origin in allowed {
            let origin = origin.to_lowercase();
            match origin.split_once('*') {
                Some((prefix, suffix)) => {
                    cors.wildcards.push((prefix.to_owned(), suffix.to_owned()));
                }
                None => cors.origins.push(origin),
            }
        }
        Arc::new(cors)
    }

    fn allows_origin(&self, origin: &str) -> bool {
        if self.any_origin {
            return true;
        }
        let origin = origin.to_lowercase();
        self.origins.contains(&origin)
            || self.wildcards.iter().any(|(prefix, suffix)| {
                origin.len() >= prefix.len() + suffix.len()
                    && origin.starts_with(prefix.as_str())
                    && origin.ends_with(suffix.as_str())
            })
    }

    fn allow_origin(&self, headers: &mut HeaderMap, origin: &HeaderValue) {
        let value = if self.any_origin {
            HeaderValue::from_static("*")
        } else {
            origin.clone()
        };
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }

    fn origin_text(&self, origin: &HeaderValue) -> Option<String> {
        let text = String::from_utf8_lossy(origin.as_bytes()).into_owned();
        self.allows_origin(&text).then_some(text)
    }

    fn preflight(&self, request: &HeaderMap, origin: &HeaderValue) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for name in [
            "Origin",
            "Access-Control-Request-Method",
            "Access-Control-Request-Headers",
        ] {
            headers.append(header::VARY, HeaderValue::from_static(name));
        }
        if self.origin_text(origin).is_none() {
            return headers;
        }
        let text = |name: HeaderName| {
            request
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
        };
        let method = text(header::ACCESS_CONTROL_REQUEST_METHOD).to_uppercase();
        if !method_allowed(&method) {
            return headers;
        }
        let requested = header_list(text(header::ACCESS_CONTROL_REQUEST_HEADERS));
        let refused = requested.iter().any(|name| {
            !ALLOWED_HEADERS
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(name))
        });
        if refused {
            return headers;
        }
        self.allow_origin(&mut headers, origin);
        if let Ok(value) = HeaderValue::from_str(&method) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, value);
        }
        if !requested.is_empty()
            && let Ok(value) = HeaderValue::from_str(&requested.join(", "))
        {
            headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value);
        }
        headers.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from(PREFLIGHT_CACHE_SECONDS),
        );
        headers
    }
}

fn method_allowed(method: &str) -> bool {
    ALLOWED_METHODS.contains(&method)
}

fn header_list(list: &str) -> Vec<String> {
    let mut headers = Vec::new();
    let mut current = String::new();
    let mut upper = true;
    let last = list.len().saturating_sub(1);
    for (index, byte) in list.bytes().enumerate() {
        let character = char::from(byte);
        if character.is_ascii_alphabetic() {
            current.push(if upper {
                character.to_ascii_uppercase()
            } else {
                character.to_ascii_lowercase()
            });
        } else if matches!(byte, b'-' | b'_' | b'.') || byte.is_ascii_digit() {
            current.push(character);
        }
        if byte == b' ' || byte == b',' || index == last {
            if !current.is_empty() {
                headers.push(std::mem::take(&mut current));
                upper = true;
            }
        } else {
            upper = byte == b'-';
        }
    }
    headers
}

pub async fn cors(State(cors): State<Arc<Cors>>, request: Request, next: Next) -> Response {
    let origin = request.headers().get(header::ORIGIN).cloned();
    let asks_ahead = request.method() == Method::OPTIONS
        && request
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .is_some_and(|method| !method.is_empty());
    if asks_ahead && let Some(origin) = &origin {
        return (StatusCode::OK, cors.preflight(request.headers(), origin)).into_response();
    }
    let allowed = origin.filter(|origin| {
        cors.origin_text(origin).is_some()
            && method_allowed(&request.method().as_str().to_uppercase())
    });
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = allowed {
        cors.allow_origin(headers, &origin);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_headers_are_split_and_capitalised() {
        assert_eq!(
            header_list("authorization, CONTENT-TYPE,x-a"),
            ["Authorization", "Content-Type", "X-A"]
        );
        assert!(header_list("").is_empty());
    }

    #[test]
    fn origins_match_exactly_by_wildcard_or_all() {
        let listed = Cors::new(&["https://App.Example.com".into(), "https://*.test".into()]);
        assert!(listed.allows_origin("https://app.example.com"));
        assert!(listed.allows_origin("https://a.test"));
        assert!(!listed.allows_origin("https://evil.example.com"));
        assert!(Cors::new(&[]).allows_origin("https://anything.example"));
        assert!(Cors::new(&["*".into()]).allows_origin("null"));
    }
}
