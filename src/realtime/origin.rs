use crate::agent_oauth::go_url::GoUrl;

pub(super) fn origin_hosts(origins: &[String]) -> Vec<String> {
    origins
        .iter()
        .filter_map(|origin| GoUrl::parse(origin))
        .filter(|url| !url.host.is_empty())
        .map(|url| String::from_utf8_lossy(&url.host).into_owned())
        .collect()
}

pub(super) fn authenticate_origin(
    origin: &str,
    request_host: &str,
    patterns: &[String],
) -> Result<(), String> {
    if origin.is_empty() {
        return Ok(());
    }
    let url =
        GoUrl::parse(origin).ok_or_else(|| format!("failed to parse Origin header {origin:?}"))?;
    let host = String::from_utf8_lossy(&url.host).into_owned();
    if request_host.to_lowercase() == host.to_lowercase() {
        return Ok(());
    }
    for pattern in patterns {
        let target = if pattern.contains("://") {
            format!("{}://{host}", url.scheme)
        } else {
            host.clone()
        };
        match glob_match(&pattern.to_lowercase(), &target.to_lowercase()) {
            Some(true) => return Ok(()),
            Some(false) => {}
            None => return Err("Forbidden".to_owned()),
        }
    }
    if host.is_empty() {
        return Err(format!(
            "request Origin {origin:?} is not a valid URL with a host"
        ));
    }
    Err(format!(
        "request Origin {host:?} is not authorized for Host {request_host:?}"
    ))
}

enum Token {
    AnyRun,
    AnyOne,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

fn class_member(characters: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<char> {
    match characters.next()? {
        '-' | ']' => None,
        '\\' => characters.next(),
        character => Some(character),
    }
}

fn compile(pattern: &str) -> Option<Vec<Token>> {
    let mut characters = pattern.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(character) = characters.next() {
        tokens.push(match character {
            '*' => Token::AnyRun,
            '?' => Token::AnyOne,
            '\\' => Token::Literal(characters.next()?),
            '[' => {
                let negated = characters.next_if_eq(&'^').is_some();
                let mut ranges = Vec::new();
                loop {
                    if !ranges.is_empty() && characters.next_if_eq(&']').is_some() {
                        break;
                    }
                    let low = class_member(&mut characters)?;
                    let high = match characters.next_if_eq(&'-') {
                        Some(_) => class_member(&mut characters)?,
                        None => low,
                    };
                    ranges.push((low, high));
                }
                Token::Class { negated, ranges }
            }
            literal => Token::Literal(literal),
        });
    }
    Some(tokens)
}

fn matches(tokens: &[Token], name: &[char]) -> bool {
    let Some((token, rest)) = tokens.split_first() else {
        return name.is_empty();
    };
    if let Token::AnyRun = token {
        let longest = name
            .iter()
            .position(|&character| character == '/')
            .unwrap_or(name.len());
        return (0..=longest).any(|skipped| matches(rest, &name[skipped..]));
    }
    let Some((&first, remaining)) = name.split_first() else {
        return false;
    };
    let fits = match token {
        Token::AnyRun => false,
        Token::AnyOne => first != '/',
        Token::Literal(literal) => *literal == first,
        Token::Class { negated, ranges } => {
            ranges
                .iter()
                .any(|&(low, high)| (low..=high).contains(&first))
                != *negated
        }
    };
    fits && matches(rest, remaining)
}

pub(super) fn glob_match(pattern: &str, name: &str) -> Option<bool> {
    let tokens = compile(pattern)?;
    let name: Vec<char> = name.chars().collect();
    Some(matches(&tokens, &name))
}
