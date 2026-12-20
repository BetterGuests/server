use std::path::Path;
use std::process::Command;

const GOOSE_DIRECTIVE: &[u8] = b"-- +goose";
const SHEBANG: &str = "#!";

#[derive(Clone, Copy)]
enum Syntax {
    Rust,
    Sql,
    Hash,
}

fn syntax_of(path: &str) -> Option<Syntax> {
    match Path::new(path).extension()?.to_str()? {
        "rs" => Some(Syntax::Rust),
        "sql" => Some(Syntax::Sql),
        "sh" | "toml" | "yml" | "yaml" => Some(Syntax::Hash),
        _ => None,
    }
}

fn comment_lines(syntax: Syntax, source: &str) -> Vec<usize> {
    match syntax {
        Syntax::Rust => line_numbers(source, &rust_comment_offsets(source)),
        Syntax::Sql => line_numbers(source, &sql_comment_offsets(source.as_bytes())),
        Syntax::Hash => hash_comment_lines(source),
    }
}

fn line_numbers(source: &str, offsets: &[usize]) -> Vec<usize> {
    offsets
        .iter()
        .map(|offset| {
            1 + source.as_bytes()[..*offset]
                .iter()
                .filter(|byte| **byte == b'\n')
                .count()
        })
        .collect()
}

fn rust_comment_offsets(source: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        at = match (bytes[at], bytes.get(at + 1)) {
            (b'/', Some(b'/')) => {
                found.push(at);
                after(bytes, at, b"\n")
            }
            (b'/', Some(b'*')) => {
                found.push(at);
                after(bytes, at + 2, b"*/")
            }
            (b'"', _) => after_quoted(bytes, at, Some(b'\\')),
            (b'r', _) => after_raw_string(bytes, at).unwrap_or(at + 1),
            (b'\'', _) => after_character_or_lifetime(source, at),
            _ => at + 1,
        };
    }
    found
}

fn sql_comment_offsets(bytes: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        at = match (bytes[at], bytes.get(at + 1)) {
            (b'-', Some(b'-')) => {
                if !bytes[at..].starts_with(GOOSE_DIRECTIVE) {
                    found.push(at);
                }
                after(bytes, at, b"\n")
            }
            (b'/', Some(b'*')) => {
                found.push(at);
                after(bytes, at + 2, b"*/")
            }
            (b'\'' | b'"', _) => after_quoted(bytes, at, None),
            _ => at + 1,
        };
    }
    found
}

fn hash_comment_lines(source: &str) -> Vec<usize> {
    source
        .lines()
        .enumerate()
        .filter(|(index, line)| !(*index == 0 && line.starts_with(SHEBANG)))
        .filter(|(_, line)| has_hash_comment(line.as_bytes()))
        .map(|(index, _)| index + 1)
        .collect()
}

fn has_hash_comment(line: &[u8]) -> bool {
    let mut quote = None;
    let mut at = 0;
    while at < line.len() {
        let byte = line[at];
        match quote {
            Some(b'"') if byte == b'\\' => at += 1,
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'\\' => at += 1,
            None if byte == b'#' && (at == 0 || line[at - 1].is_ascii_whitespace()) => {
                return true;
            }
            None => {}
        }
        at += 1;
    }
    false
}

fn after(bytes: &[u8], from: usize, needle: &[u8]) -> usize {
    bytes[from.min(bytes.len())..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map_or(bytes.len(), |position| from + position + needle.len())
}

fn after_quoted(bytes: &[u8], open: usize, escape: Option<u8>) -> usize {
    let quote = bytes[open];
    let mut at = open + 1;
    while at < bytes.len() {
        if Some(bytes[at]) == escape {
            at += 2;
        } else if bytes[at] == quote {
            return at + 1;
        } else {
            at += 1;
        }
    }
    bytes.len()
}

fn after_raw_string(bytes: &[u8], start: usize) -> Option<usize> {
    let hashes = bytes[start + 1..]
        .iter()
        .take_while(|byte| **byte == b'#')
        .count();
    let open = start + 1 + hashes;
    if bytes.get(open) != Some(&b'"') {
        return None;
    }
    let mut close = vec![b'"'];
    close.resize(1 + hashes, b'#');
    Some(after(bytes, open + 1, &close))
}

fn after_character_or_lifetime(source: &str, open: usize) -> usize {
    let bytes = source.as_bytes();
    if bytes.get(open + 1) == Some(&b'\\') {
        return after(bytes, open + 3, b"'");
    }
    let width = source[open + 1..].chars().next().map_or(0, char::len_utf8);
    if width > 0 && bytes.get(open + 1 + width) == Some(&b'\'') {
        open + width + 2
    } else {
        open + 1
    }
}

fn tracked_files(root: &Path) -> Vec<String> {
    let listing = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git lists the tracked files");
    assert!(listing.status.success(), "git ls-files failed");
    String::from_utf8(listing.stdout)
        .expect("tracked paths are UTF-8")
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn no_tracked_source_file_carries_a_comment() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut scanned = 0;
    let mut found = Vec::new();
    for path in tracked_files(root) {
        let Some(syntax) = syntax_of(&path) else {
            continue;
        };
        let Ok(source) = std::fs::read_to_string(root.join(&path)) else {
            continue;
        };
        scanned += 1;
        found.extend(
            comment_lines(syntax, &source)
                .into_iter()
                .map(|line| format!("{path}:{line}")),
        );
    }
    assert!(scanned > 0, "no source file was scanned");
    assert!(
        found.is_empty(),
        "comments are banned in every file type; name things so the code explains itself and put the why in the commit message:\n{}",
        found.join("\n")
    );
}

#[test]
fn rust_comments_are_found_but_text_inside_literals_is_not() {
    let source = [
        "let address = \"https://example.test/*\";",
        "let raw = r#\"a \" // b\"#;",
        "let slash = ['/', '\\'', '\"']; fn borrowed<'a>(text: &'a str) {}",
        "let total = 1; // line",
        "/// documented",
        "/* block",
        "   still block */ let next = 2;",
    ]
    .join("\n");
    assert_eq!(comment_lines(Syntax::Rust, &source), [4, 5, 6]);
}

#[test]
fn sql_comments_are_found_but_goose_directives_and_literals_are_not() {
    let source = [
        "-- +goose Up",
        "-- +goose StatementBegin",
        "SELECT '-- text', \"odd--name\" FROM listings; -- trailing",
        "/* block */",
        "-- plain",
        "-- +goose Down",
    ]
    .join("\n");
    assert_eq!(comment_lines(Syntax::Sql, &source), [3, 4, 5]);
}

#[test]
fn hash_comments_are_found_but_shebangs_and_literals_are_not() {
    let source = [
        "#!/usr/bin/env bash",
        "count=$# name=\"${value#prefix} # quoted\" color='#fff'",
        "# plain",
        "  key: value # trailing",
        "#!/not/a/shebang/on/line/four",
    ]
    .join("\n");
    assert_eq!(comment_lines(Syntax::Hash, &source), [3, 4, 5]);
}
