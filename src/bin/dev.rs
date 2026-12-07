use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, ExitCode};

use anyhow::Context;
use betterguests::logging;

const USAGE: &str = "usage: cargo run --bin dev -- {setup|migrate|migration-status|test|run}";
const SERVER_BINARY: &str = "betterguests";

const TEST_COMPOSE_FILE: &str = "compose.test.yaml";
const TEST_COMPOSE_ENV_FILE: &str = "compose.test.env";
const TEST_DATABASE_URL: &str = "postgres://betterguests_app:betterguests_app_test@127.0.0.1:55432/betterguests_test?sslmode=disable";
const TEST_MIGRATION_DATABASE_URL: &str = "postgres://betterguests_migrator:betterguests_migrator_test@127.0.0.1:55432/betterguests_test?sslmode=disable";
const TEST_SUPERUSER_DATABASE_URL: &str =
    "postgres://postgres:local_test_admin@127.0.0.1:55432/betterguests_test?sslmode=disable";

const TEST_ENVIRONMENT: [(&str, &str); 8] = [
    ("DATABASE_URL", TEST_DATABASE_URL),
    ("MIGRATION_DATABASE_URL", TEST_MIGRATION_DATABASE_URL),
    ("TEST_DATABASE_URL", TEST_DATABASE_URL),
    ("TEST_MIGRATION_DATABASE_URL", TEST_MIGRATION_DATABASE_URL),
    ("TEST_SUPERUSER_DATABASE_URL", TEST_SUPERUSER_DATABASE_URL),
    ("DB_EXPECTED_ROLE", "betterguests_app"),
    ("DB_EXPECTED_MIGRATOR_ROLE", "betterguests_migrator"),
    ("MIGRATE_TARGET", "127.0.0.1:55432/betterguests_test"),
];

type Environment = Vec<(OsString, OsString)>;

fn main() -> ExitCode {
    logging::configure(None);
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = format!("{error:#}"), "Developer command failed");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[String]) -> anyhow::Result<()> {
    let [command] = arguments else {
        anyhow::bail!(USAGE);
    };
    match command.as_str() {
        "setup" => setup(),
        "migrate" => execute_with_env_file(&["run", "--bin", "migrate", "--", "up"]),
        "migration-status" => execute_with_env_file(&["run", "--bin", "migrate", "--", "status"]),
        "test" => test(),
        "run" => execute_with_env_file(&["run", "--bin", SERVER_BINARY]),
        _ => anyhow::bail!(USAGE),
    }
}

fn setup() -> anyhow::Result<()> {
    create_env_file(Path::new(".env.example"), Path::new(".env"))?;
    execute("cargo", &["fetch", "--locked"])
}

fn test() -> anyhow::Result<()> {
    let compose = |arguments: &[&str]| {
        let mut all = vec![
            "compose",
            "--env-file",
            TEST_COMPOSE_ENV_FILE,
            "-f",
            TEST_COMPOSE_FILE,
        ];
        all.extend_from_slice(arguments);
        execute("docker", &all)
    };
    let remove = || compose(&["down", "--volumes", "--remove-orphans"]);

    remove()?;
    let outcome = compose(&["up", "--detach", "--wait"])
        .and_then(|()| {
            compose(&[
                "exec",
                "-T",
                "postgres",
                "psql",
                "--username",
                "postgres",
                "--dbname",
                "betterguests_test",
                "--set",
                "ON_ERROR_STOP=1",
                "--file",
                "/betterguests/db/test/001_local_roles.sql",
            ])
        })
        .and_then(|()| {
            execute_with_overrides(
                &TEST_ENVIRONMENT,
                "cargo",
                &["run", "--locked", "--bin", "migrate", "--", "up"],
            )
        })
        .and_then(|()| {
            execute_with_overrides(
                &TEST_ENVIRONMENT,
                "cargo",
                &["test", "--locked", "--", "--test-threads=1"],
            )
        });
    let cleanup = remove();
    outcome.and(cleanup)
}

fn execute_with_env_file(arguments: &[&str]) -> anyhow::Result<()> {
    let values = load_env_file(Path::new(".env"))?;
    let added = unset_values(&values, |key| std::env::var_os(key).is_some());
    execute_with_overrides(&added, "cargo", arguments)
}

fn unset_values(
    values: &BTreeMap<String, String>,
    already_set: impl Fn(&str) -> bool,
) -> Vec<(&str, &str)> {
    values
        .iter()
        .filter(|(key, _)| !already_set(key))
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect()
}

fn create_env_file(example: &Path, destination: &Path) -> anyhow::Result<()> {
    if destination.try_exists().context("check .env")? {
        println!("Kept existing .env");
        return Ok(());
    }
    let contents = std::fs::read(example).context("open .env.example")?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)
        .context("create .env")?
        .write_all(&contents)
        .context("write .env")?;
    println!("Created .env; add the database URLs supplied by the project owner");
    Ok(())
}

fn load_env_file(path: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    let name = path.display();
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("missing {name}; run cargo run --bin dev -- setup")
        }
        Err(error) => return Err(error).with_context(|| format!("open {name}")),
    };
    parse_env(&contents).with_context(|| format!("parse {name}"))
}

fn parse_env(contents: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let normalized = contents.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut values = BTreeMap::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim();
        if line.is_empty() || line.starts_with('#') {
            index += 1;
            continue;
        }

        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, raw_value)) = line.split_once('=') else {
            anyhow::bail!("line {} must use KEY=VALUE", index + 1);
        };
        let key = key.trim();
        anyhow::ensure!(!key.is_empty(), "line {} has an empty key", index + 1);

        let (value, end) = parse_env_value(raw_value.trim(), &lines, index)?;
        values.insert(key.to_owned(), value);
        index = end + 1;
    }
    Ok(values)
}

fn parse_env_value(value: &str, lines: &[&str], start: usize) -> anyhow::Result<(String, usize)> {
    let Some(quote @ (b'\'' | b'"')) = value.bytes().next() else {
        return Ok((value.to_owned(), start));
    };
    let (literal, end) = read_quoted(value, lines, start, quote)?;
    let inner = &literal[1..literal.len() - 1];
    if quote == b'\'' {
        return Ok((inner.to_owned(), end));
    }
    let unquoted = unescape(&inner.replace('\n', "\\n"))
        .with_context(|| format!("line {} has an invalid quoted value", start + 1))?;
    Ok((unquoted, end))
}

fn read_quoted(
    value: &str,
    lines: &[&str],
    start: usize,
    quote: u8,
) -> anyhow::Result<(String, usize)> {
    let mut literal = value.to_owned();
    let mut line = start;
    loop {
        if let Some(index) = closing_quote(&literal, quote) {
            let trailing = literal[index + 1..].trim();
            anyhow::ensure!(
                trailing.is_empty() || trailing.starts_with('#'),
                "line {} has unexpected text after the closing quote",
                line + 1
            );
            literal.truncate(index + 1);
            return Ok((literal, line));
        }

        line += 1;
        let Some(next) = lines.get(line) else {
            anyhow::bail!("line {} has an unterminated quoted value", start + 1);
        };
        literal.push('\n');
        literal.push_str(next);
    }
}

fn closing_quote(value: &str, quote: u8) -> Option<usize> {
    let mut escaped = false;
    for (index, byte) in value.bytes().enumerate().skip(1) {
        if escaped {
            escaped = false;
        } else if quote == b'"' && byte == b'\\' {
            escaped = true;
        } else if byte == quote {
            return Some(index);
        }
    }
    None
}

fn unescape(escaped: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(escaped.len());
    let mut characters = escaped.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            push_character(&mut bytes, character);
            continue;
        }
        match characters.next()? {
            'a' => bytes.push(0x07),
            'b' => bytes.push(0x08),
            'f' => bytes.push(0x0c),
            'n' => bytes.push(b'\n'),
            'r' => bytes.push(b'\r'),
            't' => bytes.push(b'\t'),
            'v' => bytes.push(0x0b),
            '\\' => bytes.push(b'\\'),
            '"' => bytes.push(b'"'),
            'x' => bytes.push(u8::try_from(digits(&mut characters, 2, 16)?).ok()?),
            'u' => push_character(&mut bytes, char::from_u32(digits(&mut characters, 4, 16)?)?),
            'U' => push_character(&mut bytes, char::from_u32(digits(&mut characters, 8, 16)?)?),
            first @ '0'..='7' => {
                let rest = digits(&mut characters, 2, 8)?;
                bytes.push(u8::try_from(first.to_digit(8)? * 64 + rest).ok()?);
            }
            _ => return None,
        }
    }
    String::from_utf8(bytes).ok()
}

fn push_character(bytes: &mut Vec<u8>, character: char) {
    bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
}

fn digits(characters: &mut std::str::Chars<'_>, count: usize, radix: u32) -> Option<u32> {
    (0..count).try_fold(0u32, |total, _| {
        let digit = characters.next()?.to_digit(radix)?;
        total.checked_mul(radix)?.checked_add(digit)
    })
}

fn execute(name: &str, arguments: &[&str]) -> anyhow::Result<()> {
    execute_with_overrides(&[], name, arguments)
}

fn execute_with_overrides(
    overrides: &[(&str, &str)],
    name: &str,
    arguments: &[&str],
) -> anyhow::Result<()> {
    let status = Command::new(name)
        .args(arguments)
        .env_clear()
        .envs(environment_with_overrides(std::env::vars_os(), overrides))
        .status()
        .with_context(|| format!("{name} failed"))?;
    anyhow::ensure!(status.success(), "{name} failed: {status}");
    Ok(())
}

fn environment_with_overrides(
    base: impl IntoIterator<Item = (OsString, OsString)>,
    overrides: &[(&str, &str)],
) -> Environment {
    let mut environment: Environment = base
        .into_iter()
        .filter(|(key, _)| !overrides.iter().any(|(name, _)| key == name))
        .collect();
    environment.extend(
        overrides
            .iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value))),
    );
    environment
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn an_env_file_is_parsed() {
        let values = parse_env(
            "\n# comment\nPORT=8080\nBASE_URL=\"https://api.example.test/\"\nexport DB_EXPECTED_ROLE='betterguests_app'\n",
        )
        .unwrap();
        assert_eq!(values["PORT"], "8080");
        assert_eq!(values["BASE_URL"], "https://api.example.test/");
        assert_eq!(values["DB_EXPECTED_ROLE"], "betterguests_app");
    }

    #[test]
    fn a_malformed_line_is_refused() {
        assert!(parse_env("DATABASE_URL").is_err());
        assert!(parse_env("=value").is_err());
        assert!(parse_env("KEY='a' b").is_err());
        assert!(parse_env("KEY=\"\\q\"").is_err());
    }

    #[test]
    fn single_quoted_values_may_span_lines() {
        let credentials = "{\n  \"type\": \"service_account\",\n  \"private_key\": \"-----BEGIN PRIVATE KEY-----\\nMIIB\\n-----END PRIVATE KEY-----\\n\"\n}";
        let values = parse_env(&format!(
            "\nPORT=8080\nSERVICE_ACCOUNT_CREDENTIALS_JSON='{credentials}'\nBASE_URL=\"https://api.example.test/\"\n"
        ))
        .unwrap();
        assert_eq!(values["SERVICE_ACCOUNT_CREDENTIALS_JSON"], credentials);
        assert_eq!(values["PORT"], "8080");
        assert_eq!(values["BASE_URL"], "https://api.example.test/");
    }

    #[test]
    fn double_quoted_values_may_span_lines_and_use_escapes() {
        let values = parse_env("MULTILINE=\"line one\nline two\"\nAFTER=ok\n").unwrap();
        assert_eq!(values["MULTILINE"], "line one\nline two");
        assert_eq!(values["AFTER"], "ok");
        let escaped = parse_env("A=\"[\\\"x\\\"]\\t\\x41\\101\\u00e9\" # note\r\n").unwrap();
        assert_eq!(escaped["A"], "[\"x\"]\tAA\u{e9}");
    }

    #[test]
    fn an_unterminated_quoted_value_is_refused() {
        assert!(parse_env("MULTILINE='never closed\n").is_err());
    }

    #[test]
    fn test_databases_replace_whatever_the_shell_names() {
        let base = [
            ("PATH", "/bin"),
            ("DATABASE_URL", "postgres://production.example/database"),
            ("TEST_DATABASE_URL", "postgres://production.example/test"),
        ]
        .map(|(key, value)| (OsString::from(key), OsString::from(value)));
        let environment = environment_with_overrides(base, &TEST_ENVIRONMENT);
        let value = |name: &str| {
            environment
                .iter()
                .filter(|(key, _)| key == name)
                .map(|(_, value)| value.to_str().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(value("DATABASE_URL"), [TEST_DATABASE_URL]);
        assert_eq!(value("TEST_DATABASE_URL"), [TEST_DATABASE_URL]);
        assert_eq!(value("PATH"), ["/bin"]);
        assert!(
            environment
                .iter()
                .all(|(_, value)| !value.to_string_lossy().contains("production.example"))
        );
    }

    #[test]
    fn the_env_file_never_replaces_what_is_already_set() {
        let values = parse_env("PORT=8080\nDATABASE_URL=file\n").unwrap();
        let added = unset_values(&values, |key| key == "DATABASE_URL");
        assert_eq!(added, [("PORT", "8080")]);
    }

    #[test]
    fn setup_creates_a_private_env_file_and_keeps_an_existing_one() {
        let directory = tempfile::tempdir().unwrap();
        let example = directory.path().join(".env.example");
        let destination = directory.path().join(".env");
        std::fs::write(&example, "PORT=8080\n").unwrap();
        create_env_file(&example, &destination).unwrap();
        let metadata = std::fs::metadata(&destination).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        std::fs::write(&destination, "PORT=9\n").unwrap();
        create_env_file(&example, &destination).unwrap();
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "PORT=9\n");
    }

    #[test]
    fn only_one_known_command_is_accepted() {
        for arguments in [vec![], vec!["deploy"], vec!["test", "run"]] {
            let arguments: Vec<String> = arguments.into_iter().map(str::to_owned).collect();
            assert_eq!(run(&arguments).unwrap_err().to_string(), USAGE);
        }
    }
}
