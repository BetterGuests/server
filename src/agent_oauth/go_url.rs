use std::net::Ipv6Addr;

const MAX_QUERY_PARAMETERS: usize = 10_000;
const UPPER_HEX: &[u8; 16] = b"0123456789ABCDEF";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Path,
    Host,
    Zone,
    UserPassword,
    QueryComponent,
    Fragment,
}

fn should_escape(byte: u8, part: Part) -> bool {
    if byte.is_ascii_alphanumeric() {
        return false;
    }
    if matches!(part, Part::Host | Part::Zone) && b"!$&'()*+,;=:[]<>\"".contains(&byte) {
        return false;
    }
    match byte {
        b'-' | b'_' | b'.' | b'~' => return false,
        b'$' | b'&' | b'+' | b',' | b'/' | b':' | b';' | b'=' | b'?' | b'@' => match part {
            Part::Path => return byte == b'?',
            Part::UserPassword => return matches!(byte, b'@' | b'/' | b'?' | b':'),
            Part::QueryComponent => return true,
            Part::Fragment => return false,
            Part::Host | Part::Zone => {}
        },
        _ => {}
    }
    !(part == Part::Fragment && b"!()*".contains(&byte))
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

fn escaped_byte(input: &[u8], at: usize) -> Option<u8> {
    let high = hex_value(*input.get(at + 1)?)?;
    let low = hex_value(*input.get(at + 2)?)?;
    Some(high << 4 | low)
}

fn unescape(input: &[u8], part: Part) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len());
    let mut at = 0;
    while at < input.len() {
        match input[at] {
            b'%' => {
                let value = escaped_byte(input, at)?;
                let is_percent = &input[at..at + 3] == b"%25";
                if part == Part::Host && value < 0x80 && !is_percent {
                    return None;
                }
                if part == Part::Zone
                    && !is_percent
                    && value != b' '
                    && should_escape(value, Part::Host)
                {
                    return None;
                }
                output.push(value);
                at += 3;
            }
            b'+' if part == Part::QueryComponent => {
                output.push(b' ');
                at += 1;
            }
            byte => {
                if matches!(part, Part::Host | Part::Zone)
                    && byte.is_ascii()
                    && should_escape(byte, part)
                {
                    return None;
                }
                output.push(byte);
                at += 1;
            }
        }
    }
    Some(output)
}

fn escape(input: &[u8], part: Part) -> String {
    let mut output = String::with_capacity(input.len());
    for &byte in input {
        if byte == b' ' && part == Part::QueryComponent {
            output.push('+');
        } else if should_escape(byte, part) {
            output.push('%');
            output.push(char::from(UPPER_HEX[usize::from(byte >> 4)]));
            output.push(char::from(UPPER_HEX[usize::from(byte & 15)]));
        } else {
            output.push(char::from(byte));
        }
    }
    output
}

pub(crate) fn path_unescape(path: &str) -> String {
    unescape(path.as_bytes(), Part::Path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_else(|| path.to_owned())
}

#[derive(Debug, Default)]
pub(crate) struct GoUrl {
    pub(crate) scheme: String,
    pub(crate) has_user: bool,
    pub(crate) host: Vec<u8>,
    pub(crate) raw_query: String,
    pub(crate) fragment: Vec<u8>,
    opaque: String,
    path: Vec<u8>,
    raw_path: String,
    omit_host: bool,
    force_query: bool,
}

fn split_scheme(raw: &str) -> Option<(&str, &str)> {
    for (at, byte) in raw.bytes().enumerate() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' if at > 0 => {}
            b':' if at == 0 => return None,
            b':' => return Some((&raw[..at], &raw[at + 1..])),
            _ => break,
        }
    }
    Some(("", raw))
}

fn valid_optional_port(port: &[u8]) -> bool {
    match port.split_first() {
        None => true,
        Some((b':', digits)) => digits.iter().all(u8::is_ascii_digit),
        Some(_) => false,
    }
}

fn valid_ipv6(address: &[u8]) -> bool {
    let Ok(address) = std::str::from_utf8(address) else {
        return false;
    };
    let address = match address.split_once('%') {
        Some((_, "")) => return false,
        Some((address, _)) => address,
        None => address,
    };
    address.parse::<Ipv6Addr>().is_ok()
}

fn parse_host(scheme: &str, host: &str) -> Option<Vec<u8>> {
    let bytes = host.as_bytes();
    match host.rfind('[') {
        Some(0) => {
            let close = host.rfind(']')?;
            let port = &bytes[close + 1..];
            if !valid_optional_port(port) {
                return None;
            }
            let port = unescape(port, Part::Host)?;
            let name = &host[1..close];
            let name = match name.find("%25") {
                Some(zone) => {
                    let mut address = unescape(&name.as_bytes()[..zone], Part::Host)?;
                    address.extend(unescape(&name.as_bytes()[zone..], Part::Zone)?);
                    address
                }
                None => unescape(name.as_bytes(), Part::Host)?,
            };
            if !valid_ipv6(&name) {
                return None;
            }
            let mut literal = vec![b'['];
            literal.extend(name);
            literal.push(b']');
            literal.extend(port);
            Some(literal)
        }
        Some(_) => None,
        None => {
            if let Some(first) = host.find(':') {
                let last = host.rfind(':').unwrap_or(first);
                let strict = scheme == "http" || scheme == "https";
                let at = if first != last && !strict {
                    last
                } else {
                    first
                };
                if !valid_optional_port(&bytes[at..]) {
                    return None;
                }
            }
            unescape(bytes, Part::Host)
        }
    }
}

fn valid_userinfo(userinfo: &str) -> bool {
    userinfo
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._:~!$&'()*+,;=%@".contains(&byte))
}

fn valid_encoded_path(path: &str) -> bool {
    path.bytes()
        .all(|byte| b"!$&'()*+,;=:@[]%".contains(&byte) || !should_escape(byte, Part::Path))
}

impl GoUrl {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let (before_fragment, fragment) = raw.split_once('#').unwrap_or((raw, ""));
        let mut url = Self::parse_without_fragment(before_fragment)?;
        url.fragment = unescape(fragment.as_bytes(), Part::Fragment)?;
        Some(url)
    }

    fn parse_without_fragment(raw: &str) -> Option<Self> {
        if raw.bytes().any(|byte| byte < b' ' || byte == 0x7f) {
            return None;
        }
        let mut url = Self::default();
        if raw == "*" {
            url.path = b"*".to_vec();
            return Some(url);
        }
        let (scheme, mut rest) = split_scheme(raw)?;
        url.scheme = scheme.to_ascii_lowercase();
        if rest.ends_with('?') && rest.matches('?').count() == 1 {
            url.force_query = true;
            rest = &rest[..rest.len() - 1];
        } else if let Some((before, query)) = rest.split_once('?') {
            url.raw_query = query.to_owned();
            rest = before;
        }
        if !rest.starts_with('/') {
            if !url.scheme.is_empty() {
                url.opaque = rest.to_owned();
                return Some(url);
            }
            if rest.split('/').next().unwrap_or_default().contains(':') {
                return None;
            }
        }
        if (!url.scheme.is_empty() || !rest.starts_with("///")) && rest.starts_with("//") {
            let mut authority = &rest[2..];
            rest = "";
            if let Some(slash) = authority.find('/') {
                rest = &authority[slash..];
                authority = &authority[..slash];
            }
            let (userinfo, host) = match authority.rsplit_once('@') {
                Some((userinfo, host)) => (Some(userinfo), host),
                None => (None, authority),
            };
            url.host = parse_host(&url.scheme, host)?;
            if let Some(userinfo) = userinfo {
                if !valid_userinfo(userinfo) {
                    return None;
                }
                unescape(userinfo.as_bytes(), Part::UserPassword)?;
                url.has_user = true;
            }
        } else if !url.scheme.is_empty() && rest.starts_with('/') {
            url.omit_host = true;
        }
        url.path = unescape(rest.as_bytes(), Part::Path)?;
        if escape(&url.path, Part::Path) != rest {
            url.raw_path = rest.to_owned();
        }
        Some(url)
    }

    pub(crate) fn hostname(&self) -> &[u8] {
        let mut host = self.host.as_slice();
        if let Some(colon) = host.iter().rposition(|&byte| byte == b':')
            && valid_optional_port(&host[colon..])
        {
            host = &host[..colon];
        }
        host.strip_prefix(b"[")
            .and_then(|inner| inner.strip_suffix(b"]"))
            .unwrap_or(host)
    }

    fn escaped_path(&self) -> String {
        if !self.raw_path.is_empty()
            && valid_encoded_path(&self.raw_path)
            && unescape(self.raw_path.as_bytes(), Part::Path).as_ref() == Some(&self.path)
        {
            return self.raw_path.clone();
        }
        if self.path == b"*" {
            return "*".to_owned();
        }
        escape(&self.path, Part::Path)
    }

    pub(crate) fn without_userinfo_or_fragment(&self) -> String {
        let mut text = String::new();
        if !self.scheme.is_empty() {
            text.push_str(&self.scheme);
            text.push(':');
        }
        if !self.opaque.is_empty() {
            text.push_str(&self.opaque);
        } else {
            let has_authority = !self.scheme.is_empty() || !self.host.is_empty();
            if has_authority && !(self.omit_host && self.host.is_empty()) {
                if !self.host.is_empty() || !self.path.is_empty() {
                    text.push_str("//");
                }
                text.push_str(&escape(&self.host, Part::Host));
            }
            let path = self.escaped_path();
            if !path.is_empty() && !path.starts_with('/') && !self.host.is_empty() {
                text.push('/');
            }
            if text.is_empty() && path.split('/').next().unwrap_or_default().contains(':') {
                text.push_str("./");
            }
            text.push_str(&path);
        }
        if self.force_query || !self.raw_query.is_empty() {
            text.push('?');
            text.push_str(&self.raw_query);
        }
        text
    }
}

#[derive(Debug, Default)]
pub(crate) struct QueryValues(Vec<(Vec<u8>, Vec<u8>)>);

impl QueryValues {
    pub(crate) fn parse(query: &str) -> Self {
        Self::parse_reporting(query).0
    }

    pub(crate) fn parse_strictly(query: &str) -> Option<Self> {
        let (values, clean) = Self::parse_reporting(query);
        clean.then_some(values)
    }

    fn parse_reporting(query: &str) -> (Self, bool) {
        let mut values = Self::default();
        if query.matches('&').count() + 1 > MAX_QUERY_PARAMETERS {
            return (values, false);
        }
        let mut clean = true;
        for pair in query.split('&') {
            if pair.contains(';') {
                clean = false;
                continue;
            }
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match (
                unescape(key.as_bytes(), Part::QueryComponent),
                unescape(value.as_bytes(), Part::QueryComponent),
            ) {
                (Some(key), Some(value)) => values.0.push((key, value)),
                _ => clean = false,
            }
        }
        (values, clean)
    }

    pub(crate) fn get(&self, key: &str) -> String {
        self.0
            .iter()
            .find(|(name, _)| name == key.as_bytes())
            .map(|(_, value)| String::from_utf8_lossy(value).into_owned())
            .unwrap_or_default()
    }

    pub(crate) fn set(&mut self, key: &str, value: &str) {
        self.0.retain(|(name, _)| name != key.as_bytes());
        self.0
            .push((key.as_bytes().to_vec(), value.as_bytes().to_vec()));
    }

    pub(crate) fn encode(&self) -> String {
        let mut pairs: Vec<&(Vec<u8>, Vec<u8>)> = self.0.iter().collect();
        pairs.sort_by(|left, right| left.0.cmp(&right.0));
        pairs
            .into_iter()
            .map(|(key, value)| {
                format!(
                    "{}={}",
                    escape(key, Part::QueryComponent),
                    escape(value, Part::QueryComponent)
                )
            })
            .collect::<Vec<_>>()
            .join("&")
    }
}
