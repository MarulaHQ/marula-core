//! Authorization coverage ratchets.
//!
//! Two cheap checks that the expensive matrix cannot make on its own:
//!
//! 1. **Fail-closed handlers.** Walk `src/routes/**/*.rs`, find async handlers
//!    that resolve a principal (`authed::<`), and require each to carry one of
//!    the recognized permission calls. Handlers that do not are compared with
//!    `fixtures/authz_unguarded_baseline.txt`: a new one fails, and a listed one
//!    that disappeared also fails (so the baseline cannot rot).
//!
//! 2. **Matrix coverage.** Every `Module` variant must be exercised by at least
//!    one matrix row, and every row's path must exist in the pinned OpenAPI
//!    document. A new endpoint that no row touches still needs a row before the
//!    suite will let it merge.
//!
//! This is a heuristic ratchet, not a proof. Its value is that forgetting a
//! permission check on a new handler turns the build red, which is the failure
//! mode that actually happens.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const ROUTES_DIR: &str = "src/routes";
const BASELINE: &str = include_str!("fixtures/authz_unguarded_baseline.txt");
const MATRIX: &str = include_str!("fixtures/authz_matrix.json");
const OPENAPI: &str = include_str!("../../../fixtures/openapi/v1/openapi.json");

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("routes dir readable") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Index of the closing brace for the block that starts at `start` (a `{`),
/// skipping string, char and comment contents so a brace in a message does not
/// end the function early.
fn block_end(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    let mut line_comment = false;
    let mut block_comment = false;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment {
            if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                line_comment = true;
                i += 2;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                block_comment = true;
                i += 2;
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'\'' => {
                // A char literal, or a lifetime. Only skip when it closes on
                // the next few bytes; a lifetime is harmless either way.
                let mut j = i + 1;
                if j < bytes.len() && bytes[j] == b'\\' {
                    j += 2;
                } else {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'\'') {
                    i = j + 1;
                } else {
                    i += 1;
                }
            }
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// `(name, body)` for every `async fn` in the file.
fn async_fns(src: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut search = 0;
    while let Some(found) = src[search..].find("async fn ") {
        let start = search + found + "async fn ".len();
        let rest = &src[start..];
        let name_end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        let Some(brace) = src[start..].find('{') else {
            break;
        };
        let brace = start + brace;
        let Some(end) = block_end(src, brace) else {
            break;
        };
        out.push((name, &src[brace..=end]));
        search = end + 1;
    }
    out
}

/// The permission calls the scanner recognizes. A handler may use any of them.
fn has_permission_call(body: &str) -> bool {
    const MARKERS: [&str; 10] = [
        "require_permission",
        "require_manager",
        "require_audit_read",
        "check_any",
        "org_permission_for",
        "check_portal",
        "permissions",
        "require_",
        "has_permission",
        "deny_unless",
    ];
    MARKERS.iter().any(|marker| body.contains(marker))
}

fn unguarded_handlers() -> BTreeSet<String> {
    let mut files = Vec::new();
    walk(Path::new(ROUTES_DIR), &mut files);
    let mut found = BTreeSet::new();
    for file in files {
        let src = fs::read_to_string(&file).expect("route file readable");
        let relative = file
            .strip_prefix(ROUTES_DIR)
            .expect("inside routes")
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string();
        for (name, body) in async_fns(&src) {
            if body.contains("authed::<") && !has_permission_call(body) {
                found.insert(format!("{relative}:{name}"));
            }
        }
    }
    found
}

fn baseline_entries() -> BTreeSet<String> {
    BASELINE
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

#[test]
fn a_new_handler_without_a_permission_call_fails() {
    let found = unguarded_handlers();
    let baseline = baseline_entries();
    let new: Vec<_> = found.difference(&baseline).collect();
    assert!(
        new.is_empty(),
        "handlers resolve a principal without a recognized permission call, and are not in {}:\n{}\n\
         Add the check, or add the handler to the baseline with a reason.",
        "tests/fixtures/authz_unguarded_baseline.txt",
        new.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
    let stale: Vec<_> = baseline.difference(&found).collect();
    assert!(
        stale.is_empty(),
        "baseline entries no longer match an unguarded handler (fixed, renamed or moved); remove them:\n{}",
        stale.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
}

#[derive(serde::Deserialize)]
struct MatrixFile {
    rows: Vec<MatrixRow>,
}

#[derive(serde::Deserialize)]
struct MatrixRow {
    path: String,
    #[serde(default)]
    modules: Vec<String>,
}

fn matrix() -> MatrixFile {
    serde_json::from_str(MATRIX).expect("authz_matrix.json parses")
}

#[test]
fn every_module_variant_is_exercised() {
    let mut covered: BTreeSet<String> = BTreeSet::new();
    for row in matrix().rows {
        covered.extend(row.modules);
    }
    let missing: Vec<_> = core_domain::policy::Module::ALL
        .iter()
        .map(|module| module.as_str())
        .filter(|name| !covered.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "matrix rows do not exercise these modules: {missing:?}"
    );
}

#[test]
fn every_matrix_path_exists_in_the_pinned_openapi() {
    let document: serde_json::Value = serde_json::from_str(OPENAPI).expect("openapi fixture parses");
    let paths = document["paths"]
        .as_object()
        .expect("openapi has a paths object");
    let mut missing = Vec::new();
    for row in matrix().rows {
        let normalized = row
            .path
            .split('?')
            .next()
            .unwrap_or(&row.path)
            .to_string();
        // A placeholder row names a seeded record; the document names the
        // template. Both canonicalize to the same documented path.
        let normalized = normalize_placeholders(&normalized);
        if !paths.contains_key(&normalized) {
            missing.push(format!("{} -> {}", row.path, normalized));
        }
    }
    assert!(
        missing.is_empty(),
        "matrix paths absent from fixtures/openapi/v1/openapi.json:\n{}",
        missing.join("\n")
    );
}

fn normalize_placeholders(path: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    let mut placeholder = String::new();
    for c in path.chars() {
        match c {
            '{' => {
                depth += 1;
                if depth == 1 {
                    placeholder.clear();
                }
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    out.push_str(&format!("{{{}}}", documented_param(&placeholder)));
                }
            }
            _ if depth > 0 => placeholder.push(c),
            _ => out.push(c),
        }
    }
    out
}

/// Seeded placeholders (`own_client`, `foreign_ticket`) map to the documented
/// parameter name (`id`), which is what the OpenAPI template uses.
fn documented_param(placeholder: &str) -> &'static str {
    if placeholder.contains("ticket") {
        "id"
    } else if placeholder.contains("project") {
        "id"
    } else if placeholder.contains("client") {
        "id"
    } else {
        "id"
    }
}
