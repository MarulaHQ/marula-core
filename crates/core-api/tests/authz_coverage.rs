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
//!    document. This does NOT claim per-endpoint completeness: a new endpoint
//!    inside an already-covered module passes these checks, and the handler
//!    ratchet is what catches it. A reverse endpoint-to-matrix ratchet would
//!    need its own exclusion ledger; that is not this suite.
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

/// If a raw string starts at `i` (`r"…"`, `r#"…"#`, `br#"…"#`), return the
/// index just past its closing delimiter.
fn raw_string_end(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 {
        let prev = bytes[i - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let mut j = i;
    if bytes.get(j) == Some(&b'b') && bytes.get(j + 1) == Some(&b'r') {
        j += 2;
    } else if bytes.get(j) == Some(&b'r') {
        j += 1;
    } else {
        return None;
    }
    let mut hashes = 0;
    while bytes.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    j += 1;
    while j < bytes.len() {
        if bytes[j] == b'"' {
            let mut k = j + 1;
            let mut seen = 0;
            while seen < hashes && bytes.get(k) == Some(&b'#') {
                seen += 1;
                k += 1;
            }
            if seen == hashes {
                return Some(k);
            }
        }
        j += 1;
    }
    Some(bytes.len())
}

/// If a character literal starts at `i` (a `'`), return the index just past
/// its closing quote. A lifetime (`'a`, `'static`) is not a literal and returns
/// `None`, so the scan can tell `'"'` from a borrow.
fn char_literal_end(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) != Some(&b'\'') {
        return None;
    }
    let mut j = i + 1;
    match bytes.get(j)? {
        b'\\' => {
            j += 1;
            match bytes.get(j)? {
                b'u' if bytes.get(j + 1) == Some(&b'{') => {
                    j += 2;
                    while j < bytes.len() && bytes[j] != b'}' {
                        j += 1;
                    }
                    if bytes.get(j) != Some(&b'}') {
                        return None;
                    }
                    j += 1;
                }
                b'x' => j += 3,
                _ => j += 1,
            }
        }
        b'\'' | b'\n' => return None,
        _ => j += 1,
    }
    if bytes.get(j) == Some(&b'\'') {
        Some(j + 1)
    } else {
        None
    }
}

/// `src` with comments and string/char literals blanked, so a marker inside
/// prose or a test string is not mistaken for a call.
fn code_only(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut line_comment = false;
    let mut block_depth = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
                out.push(c);
            } else {
                out.push(b' ');
            }
            i += 1;
            continue;
        }
        if block_depth > 0 {
            if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
                block_depth += 1;
                out.extend_from_slice(b"  ");
                i += 2;
                continue;
            }
            if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                block_depth -= 1;
                out.extend_from_slice(b"  ");
                i += 2;
                continue;
            }
            out.push(if c == b'\n' { b'\n' } else { b' ' });
            i += 1;
            continue;
        }
        if let Some(end) = raw_string_end(bytes, i) {
            for _ in i..end {
                out.push(b' ');
            }
            i = end;
            continue;
        }
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                line_comment = true;
                out.extend_from_slice(b"  ");
                i += 2;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                block_depth = 1;
                out.extend_from_slice(b"  ");
                i += 2;
            }
            b'\'' => {
                if let Some(end) = char_literal_end(bytes, i) {
                    for _ in i..end {
                        out.push(b' ');
                    }
                    i = end;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            b'"' => {
                out.push(b' ');
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        out.extend_from_slice(b"  ");
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        out.push(b' ');
                        i += 1;
                        break;
                    }
                    out.push(b' ');
                    i += 1;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Index of the closing brace for the block that starts at `start` (a `{`),
/// skipping string, char and comment contents so a brace in a message does not
/// end the function early.
fn block_end(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    let mut line_comment = false;
    let mut block_depth = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if line_comment {
            if c == b'\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_depth > 0 {
            if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
                block_depth += 1;
                i += 2;
                continue;
            }
            if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                block_depth -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(end) = raw_string_end(bytes, i) {
            i = end;
            continue;
        }
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                line_comment = true;
                i += 2;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                block_depth = 1;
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
                // A character literal is a value; a lifetime is not. The helper
                // tells them apart so `'"'` cannot start a string.
                i = char_literal_end(bytes, i).unwrap_or(i + 1);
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

/// `(name, body)` for every `async fn` in the file, scanned over the filtered
/// source so a literal that looks like a declaration cannot hide the handlers
/// after it. The filter preserves byte positions, so the spans still address
/// the original text.
fn async_fns(src: &str) -> Vec<(String, String)> {
    let code = code_only(src);
    let mut out = Vec::new();
    let mut search = 0;
    while let Some(found) = code[search..].find("async fn ") {
        let start = search + found + "async fn ".len();
        let rest = &code[start..];
        let name_end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let name = rest[..name_end].to_string();
        let Some(brace) = code[start..].find('{') else {
            break;
        };
        let brace = start + brace;
        let Some(end) = block_end(&code, brace) else {
            break;
        };
        out.push((name, code[brace..=end].to_string()));
        search = end + 1;
    }
    out
}

/// Helpers that share the `require_` prefix but validate input, not authority.
const NOT_PERMISSION: [&str; 7] = [
    "require_currency",
    "require_draft_status",
    "require_mailbox",
    "require_max_len",
    "require_pos",
    "require_reason",
    "require_token",
];

/// True when `code` contains `marker` as a complete identifier in a form that
/// actually reads or checks permissions. A call marker must be followed by
/// `(`, so a local named `is_admin` is not a check. `permissions` is a field
/// read and must be preceded by `.`. A marker ending in `_` is a prefix
/// (`require_` covers `require_ticket_visible` and friends); the identifier it
/// starts must still be called.
fn contains_marker(code: &str, marker: &str) -> bool {
    let bytes = code.as_bytes();
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let prefix = marker.ends_with('_');
    let mut from = 0;
    while let Some(found) = code[from..].find(marker) {
        let at = from + found;
        let end = at + marker.len();
        let before_ok = at == 0 || !ident(bytes[at - 1]);
        let mut after = end;
        if prefix {
            while after < bytes.len() && ident(bytes[after]) {
                after += 1;
            }
            if NOT_PERMISSION.contains(&&code[at..after]) {
                from = after;
                if from >= code.len() {
                    break;
                }
                continue;
            }
        }
        while after < bytes.len() && (bytes[after] == b' ' || bytes[after] == b'\n') {
            after += 1;
        }
        let called = bytes.get(after) == Some(&b'(');
        let after_ident = bytes.get(end).is_some_and(|b| ident(*b));
        let matches = if marker == "permissions" {
            // A direct permissions read: `principal.permissions`, but not a
            // field that merely starts with the word.
            before_ok && at > 0 && bytes[at - 1] == b'.' && !after_ident
        } else {
            before_ok && called
        };
        if matches {
            return true;
        }
        from = end;
        if from >= code.len() {
            break;
        }
    }
    false
}

/// The permission calls the scanner recognizes. A handler may use any of them.
fn has_permission_call(body: &str) -> bool {
    let code = code_only(body);
    const MARKERS: [&str; 13] = [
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
        "is_owner_or_admin",
        "is_admin",
        "is_manager",
    ];
    MARKERS.iter().any(|marker| contains_marker(&code, marker))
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
            if body.contains("authed::<") && !has_permission_call(&body) {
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
    let document: serde_json::Value =
        serde_json::from_str(OPENAPI).expect("openapi fixture parses");
    let paths = document["paths"]
        .as_object()
        .expect("openapi has a paths object");
    let mut missing = Vec::new();
    for row in matrix().rows {
        let normalized = row.path.split('?').next().unwrap_or(&row.path).to_string();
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
    if placeholder == "kind" {
        "kind"
    } else {
        "id"
    }
}

#[test]
fn a_raw_string_does_not_end_the_function_scan() {
    let source = r##"
pub async fn handler() {
    let note = r#"a } b"#;
    let _ = authed::<AuthedUser>(&extensions)?;
}
"##;
    let functions = async_fns(source);
    assert_eq!(functions.len(), 1);
    assert!(functions[0].1.contains("authed::<"), "{}", functions[0].1);
}

#[test]
fn a_comment_does_not_count_as_a_permission_call() {
    assert!(!has_permission_call("let x = 1; // require_permission\n"));
    assert!(!has_permission_call("/* require_permission */ let x = 1;"));
    assert!(has_permission_call(
        "require_permission(&principal, required)?;"
    ));
}

#[test]
fn an_identifier_that_contains_a_marker_is_not_a_permission_check() {
    assert!(!has_permission_call("let _is_admin = false;"));
    assert!(!has_permission_call("let is_admin = false;"));
    assert!(!has_permission_call("let permissions = Vec::new();"));
    assert!(!has_permission_call("if settings.permissions_enabled {}"));
    assert!(!has_permission_call("fn not_require_permission() {}"));
    assert!(has_permission_call("if principal.is_admin() {"));
    assert!(has_permission_call("let p = principal.permissions;"));
    assert!(!has_permission_call(
        "require_max_len(&name, 40, \"name\")?;"
    ));
    assert!(!has_permission_call("require_currency(&req.currency)?;"));
    assert!(has_permission_call("require_money_write(&principal)?;"));
    assert!(has_permission_call(
        "require_permission(&principal, required)?;"
    ));
}

#[test]
fn nested_block_comments_hide_markers_and_braces() {
    assert!(!has_permission_call(
        "/* outer /* inner */ require_permission */"
    ));
    let source = "async fn handler() {\n    /* outer /* inner */ } */\n    let x = 1;\n}\n";
    let functions = async_fns(source);
    assert_eq!(functions.len(), 1);
    assert!(functions[0].1.contains("let x = 1;"), "{}", functions[0].1);
}

#[test]
fn a_char_literal_does_not_hide_the_permission_call() {
    assert!(has_permission_call(
        "let quote = '\"'; require_permission(&principal, required)?;"
    ));
}

#[test]
fn a_literal_that_looks_like_a_handler_does_not_hide_the_real_one() {
    let source = "const EXAMPLE: &str = \"async fn example() {\";\nasync fn handler() {\n    let _ = authed::<AuthedUser>(&extensions)?;\n}\n";
    let functions = async_fns(source);
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0].0, "handler");
}
