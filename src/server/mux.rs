use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::MethodRouter;
use tower::ServiceExt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Segment {
    Rest,
    Wildcard,
    Literal(&'static str),
}

impl Segment {
    fn rank(self) -> u8 {
        match self {
            Segment::Rest => 0,
            Segment::Wildcard => 1,
            Segment::Literal(_) => 2,
        }
    }
}

#[derive(Clone)]
struct Route {
    method: Option<Method>,
    pattern: &'static str,
    segments: Vec<Segment>,
    router: Router,
}

impl Route {
    fn matches(&self, parts: &[Part<'_>]) -> bool {
        for (index, segment) in self.segments.iter().enumerate() {
            let Some(part) = parts.get(index) else {
                return false;
            };
            match segment {
                Segment::Rest => return true,
                Segment::Literal(literal) => {
                    if part.decoded != literal.as_bytes() {
                        return false;
                    }
                }
                Segment::Wildcard => {
                    if part.decoded.is_empty() || part.decoded == b"/" {
                        return false;
                    }
                }
            }
        }
        parts.len() == self.segments.len()
    }

    fn is_subtree(&self) -> bool {
        self.segments.last() == Some(&Segment::Rest)
    }

    fn exact(&self, path: &str) -> bool {
        !self.is_subtree()
            || (path.ends_with('/') && self.segments.len() == path.matches('/').count())
    }

    fn forwarded_path(&self, parts: &[Part<'_>]) -> String {
        let mut path = String::new();
        for (segment, part) in self.segments.iter().zip(parts) {
            path.push('/');
            match segment {
                Segment::Literal(literal) => path.push_str(literal),
                _ if std::str::from_utf8(&part.decoded).is_ok() => path.push_str(part.raw),
                _ => path.push_str(&escape_path(&String::from_utf8_lossy(&part.decoded))),
            }
        }
        path
    }
}

struct Part<'a> {
    raw: &'a str,
    decoded: Vec<u8>,
}

fn parts(path: &str) -> Vec<Part<'_>> {
    let rest = path.strip_prefix('/').unwrap_or(path);
    rest.split('/')
        .map(|raw| Part {
            raw,
            decoded: unescape(raw).unwrap_or_else(|| raw.as_bytes().to_vec()),
        })
        .collect()
}

#[derive(Clone, Default)]
pub struct Mux {
    routes: Vec<Route>,
}

impl Mux {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn handle(&mut self, pattern: &'static str, endpoint: MethodRouter) {
        let (method, path) = match pattern.split_once(' ') {
            Some((method, path)) => (Method::from_bytes(method.as_bytes()).ok(), path),
            None => (None, pattern),
        };
        let mut segments: Vec<Segment> = path
            .trim_start_matches('/')
            .split('/')
            .map(|segment| match segment {
                "" => Segment::Rest,
                wildcard if wildcard.starts_with('{') => Segment::Wildcard,
                literal => Segment::Literal(literal),
            })
            .collect();
        segments.shrink_to_fit();
        let router = if segments.last() == Some(&Segment::Rest) {
            Router::new().fallback_service(endpoint)
        } else {
            Router::new().route(path, endpoint)
        };
        assert!(
            !self.routes.iter().any(|route| route.pattern == pattern),
            "{pattern} is registered twice"
        );
        self.routes.push(Route {
            method,
            pattern,
            segments,
            router,
        });
    }

    pub fn patterns(&self) -> Vec<&'static str> {
        self.routes.iter().map(|route| route.pattern).collect()
    }

    fn best(&self, method: Option<&Method>, parts: &[Part<'_>]) -> Option<&Route> {
        self.routes
            .iter()
            .filter(|route| route.method.as_ref() == method && route.matches(parts))
            .max_by_key(|route| {
                route
                    .segments
                    .iter()
                    .map(|segment| segment.rank())
                    .collect::<Vec<_>>()
            })
    }

    fn find(&self, method: &Method, parts: &[Part<'_>]) -> Option<&Route> {
        self.best(Some(method), parts)
            .or_else(|| {
                (method == Method::HEAD)
                    .then(|| self.best(Some(&Method::GET), parts))
                    .flatten()
            })
            .or_else(|| self.best(None, parts))
    }

    fn allowed_methods(&self, path: &str) -> Vec<String> {
        let mut candidates = vec![path.to_owned()];
        if !path.ends_with('/') {
            candidates.push(format!("{path}/"));
        }
        let mut allowed = std::collections::BTreeSet::new();
        for candidate in &candidates {
            let parts = parts(candidate);
            for route in self.routes.iter().filter(|route| route.matches(&parts)) {
                if let Some(method) = &route.method {
                    allowed.insert(method.as_str().to_owned());
                }
            }
        }
        if allowed.contains(Method::GET.as_str()) {
            allowed.insert(Method::HEAD.as_str().to_owned());
        }
        allowed.into_iter().collect()
    }

    pub async fn serve(&self, mut request: Request) -> Response {
        let method = request.method().clone();
        let raw = request.uri().path().to_owned();
        let query = request.uri().query().map(str::to_owned);
        if raw == "*" {
            return (StatusCode::BAD_REQUEST, [(header::CONNECTION, "close")]).into_response();
        }
        let escaped = escaped_path(&raw);
        let path = if method == Method::CONNECT {
            escaped.clone()
        } else {
            clean_path(&escaped)
        };
        let segments = parts(&path);
        let found = self.find(&method, &segments);
        if !found.is_some_and(|route| route.exact(&path)) && !path.ends_with('/') {
            let slashed = format!("{path}/");
            let redirected = self
                .find(&method, &parts(&slashed))
                .is_some_and(|route| route.exact(&slashed));
            if redirected {
                let decoded = unescape(&raw).unwrap_or_else(|| raw.as_bytes().to_vec());
                let target = format!(
                    "{}/",
                    escape_path(&clean_path(&String::from_utf8_lossy(&decoded)))
                );
                return redirect(&method, target, query.as_deref());
            }
        }
        if path != escaped {
            return redirect(&method, escape_path(&path), query.as_deref());
        }
        let Some(route) = found else {
            let allowed = self.allowed_methods(&path);
            if allowed.is_empty() {
                return plain_error(StatusCode::NOT_FOUND, "404 page not found\n");
            }
            let mut response = plain_error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed\n");
            if let Ok(value) = HeaderValue::from_str(&allowed.join(", ")) {
                response.headers_mut().insert(header::ALLOW, value);
            }
            return response;
        };
        if !route.is_subtree() {
            let forwarded = route.forwarded_path(&segments);
            if forwarded != raw {
                let target = match &query {
                    Some(query) => format!("{forwarded}?{query}"),
                    None => forwarded,
                };
                match target.parse::<Uri>() {
                    Ok(uri) => *request.uri_mut() = uri,
                    Err(_) => return plain_error(StatusCode::NOT_FOUND, "404 page not found\n"),
                }
            }
        }
        match route.router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }
}

pub fn plain_error(status: StatusCode, body: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}

fn redirect(method: &Method, mut location: String, query: Option<&str>) -> Response {
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        location.push('?');
        location.push_str(query);
    }
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::TEMPORARY_REDIRECT;
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    if method == Method::GET || method == Method::HEAD {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    if method == Method::GET {
        *response.body_mut() = Body::from(format!(
            "<a href=\"{}\">Temporary Redirect</a>.\n\n",
            escape_html(&location)
        ));
    }
    response
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

pub fn unescape(text: &str) -> Option<Vec<u8>> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let high = hex_value(bytes.next()?)?;
        let low = hex_value(bytes.next()?)?;
        decoded.push(high << 4 | low);
    }
    Some(decoded)
}

fn kept_in_path(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-_.~$&+,/:;=@".contains(&byte)
}

fn escape_bytes(bytes: &[u8]) -> String {
    let mut escaped = String::with_capacity(bytes.len());
    for &byte in bytes {
        if kept_in_path(byte) {
            escaped.push(char::from(byte));
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

fn escape_path(path: &str) -> String {
    escape_bytes(path.as_bytes())
}

fn escaped_path(raw: &str) -> String {
    let valid = raw
        .bytes()
        .all(|byte| kept_in_path(byte) || b"!'()*[]%".contains(&byte));
    if valid {
        return raw.to_owned();
    }
    unescape(raw).map_or_else(|| raw.to_owned(), |decoded| escape_bytes(&decoded))
}

fn clean_path(path: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                kept.pop();
            }
            segment => kept.push(segment),
        }
    }
    let mut cleaned = format!("/{}", kept.join("/"));
    if path.ends_with('/') && cleaned != "/" {
        cleaned.push('/');
    }
    cleaned
}

#[cfg(test)]
mod tests;
