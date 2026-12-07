use std::fs;
use std::path::{Path, PathBuf};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("read source directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read source file")
}

fn all_sources() -> Vec<PathBuf> {
    let mut found = Vec::new();
    sources(&root().join("src"), &mut found);
    found
}

#[test]
fn the_main_api_never_links_face_comparison() {
    let used = [
        ["face_match", "::"].concat(),
        ["crate::", "face_match"].concat(),
    ];
    for path in all_sources() {
        let relative = path.strip_prefix(root().join("src")).expect("inside src");
        let allowed = relative.starts_with("face_match")
            || relative.starts_with("face_match.rs")
            || relative == Path::new("bin/identity.rs")
            || relative == Path::new("bin/facemodels.rs");
        if allowed {
            continue;
        }
        let source = read(&path);
        for reference in &used {
            assert!(
                !source.contains(reference),
                "{} uses face comparison; it belongs only in the identity service",
                relative.display()
            );
        }
    }
    let identity = read(&root().join("src/bin/identity.rs"));
    assert!(
        identity.contains(&used[0]),
        "the identity service no longer uses face comparison, so this check proves nothing"
    );
}

#[test]
fn routes_are_registered_only_in_the_routes_file() {
    let registration = [".handle", "(\""].concat();
    let mut files = Vec::new();
    sources(&root().join("src/server"), &mut files);
    files.push(root().join("src/main.rs"));
    for path in files {
        let name = path.strip_prefix(root().join("src")).expect("inside src");
        if name == Path::new("server/routes.rs") || name.components().any(is_test_part) {
            continue;
        }
        let source: String = read(&path).split_whitespace().collect();
        assert!(
            !source.contains(&registration),
            "{} registers a route; routes belong in routes.rs",
            name.display()
        );
    }
}

fn is_test_part(part: std::path::Component<'_>) -> bool {
    matches!(part.as_os_str().to_str(), Some("tests" | "tests.rs"))
}

#[test]
fn the_main_file_declares_only_main_and_run_and_imports_no_domain_modules() {
    let source = read(&root().join("src/main.rs"));
    let functions: Vec<&str> = source
        .lines()
        .filter_map(|line| line.split_once("fn "))
        .filter_map(|(_, rest)| rest.split(['(', '<']).next())
        .collect();
    assert_eq!(functions, ["main", "run"]);
    let allowed = ["server", "db", "deployment", "logging", "monitoring"];
    for import in source
        .lines()
        .filter(|line| line.starts_with("use betterguests::"))
    {
        let named = import
            .trim_start_matches("use betterguests::")
            .trim_end_matches(';');
        let modules: Vec<&str> = match named.strip_prefix('{') {
            Some(list) => list.trim_end_matches('}').split(", ").collect(),
            None => vec![named.split("::").next().unwrap_or(named)],
        };
        for module in modules {
            assert!(
                allowed.contains(&module),
                "main.rs imports {module}; wiring belongs in the server module"
            );
        }
    }
}
