//! `gate`: replay every recording against the Rust app and compare it with what PHP did.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::codegen::PENDING;
use crate::php::{self, Server};
use crate::record::{self, Outcome, Recording, Workspace};
use crate::state::{Ignore, State, Status};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaseResult {
    pub name: String,
    pub unit: String,
    pub passed: bool,
    /// Whether the Rust app handled it itself rather than forwarding it to PHP.
    pub native: bool,
    pub differences: Vec<String>,
    pub actual: Option<Outcome>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    pub results: Vec<CaseResult>,
}

impl Report {
    pub fn failures(&self) -> impl Iterator<Item = &CaseResult> {
        self.results.iter().filter(|r| !r.passed)
    }
}

/// Both apps, sharing one SQLite database; the Rust app forwards unported routes to PHP.
pub struct Apps {
    _php: Server,
    rust: Server,
}

pub fn build(rust_app: &Path) -> Result<std::process::Output> {
    Command::new("cargo")
        .arg("build")
        .arg("--quiet")
        .current_dir(rust_app)
        .output()
        .context("running cargo build")
}

pub fn binary(rust_app: &Path) -> Result<PathBuf> {
    let manifest = std::fs::read_to_string(rust_app.join("Cargo.toml"))?;
    let name = regex::Regex::new(r#"(?m)^name = "([^"]+)""#)?
        .captures(&manifest)
        .map(|c| c[1].to_owned())
        .context("no package name in Cargo.toml")?;
    let target = std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| rust_app.join("target"));
    Ok(target.join("debug").join(name))
}

pub fn start(rust_app: &Path, state: &State, workspace: &Workspace) -> Result<Apps> {
    let database = std::path::absolute(workspace.database())?;
    db_restore(workspace)?;
    let php_port = php::free_port()?;
    let php = php::serve(&state.php_app, &database, php_port)?;
    let rust_port = php::free_port()?;
    let mut command = Command::new(binary(rust_app)?);
    command
        .current_dir(rust_app)
        .arg("serve")
        .env("SERVER_PORT", rust_port.to_string())
        .env("SERVER_HOST", "127.0.0.1")
        .env("APP_ENV", "local")
        .env("DB_CONNECTION", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}?mode=rwc", database.display()),
        )
        .env("DB_DATABASE", &database)
        .env("LARAVEL_PHP_URL", &php.url)
        .env("CACHE_STORE", "memory")
        .env("QUEUE_CONNECTION", "sync");
    let rust = Server::spawn(command, rust_port)?;
    Ok(Apps { _php: php, rust })
}

fn db_restore(workspace: &Workspace) -> Result<()> {
    crate::db::restore(&workspace.seed(), &workspace.database())
}

/// Replay the recordings (only `unit`'s when given) and write the report to the workspace.
pub fn run(rust_app: &Path, unit: Option<&str>) -> Result<Report> {
    let mut state = State::load(rust_app)?;
    let workspace = Workspace::new(rust_app)?;
    let recordings = workspace.load_recordings()?;
    let output = build(rust_app)?;
    if !output.status.success() {
        bail!(
            "cargo build failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let native = native_units(rust_app, &state);
    let apps = start(rust_app, &state, &workspace)?;
    let mut report = Report::default();
    for recording in recordings.iter().filter(|r| {
        unit.is_none_or(|u| r.case.unit == u || handler_of(&state, &r.case.unit) == Some(u))
    }) {
        report.results.push(check(
            &apps,
            recording,
            &workspace,
            &state.ignore,
            native.get(&recording.case.unit).copied().unwrap_or(false),
        ));
    }
    for unit in &mut state.units {
        let results: Vec<&CaseResult> = report
            .results
            .iter()
            .filter(|r| r.unit == unit.key)
            .collect();
        if results.is_empty() {
            continue;
        }
        let is_native = native.get(&unit.key).copied().unwrap_or(false);
        unit.status = match (is_native, results.iter().all(|r| r.passed)) {
            (true, true) => Status::Passing,
            (true, false) => Status::Ported,
            (false, _) => Status::Pending,
        };
    }
    state.save(rust_app)?;
    std::fs::write(workspace.gate(), serde_json::to_string_pretty(&report)?)?;
    Ok(report)
}

fn handler_of<'a>(state: &'a State, key: &str) -> Option<&'a str> {
    state
        .units
        .iter()
        .find(|u| u.key == key)
        .map(|u| u.handler.as_str())
}

/// Which units have a real handler rather than the generated forwarding stub.
pub fn native_units(rust_app: &Path, state: &State) -> BTreeMap<String, bool> {
    state
        .units
        .iter()
        .map(|unit| {
            let function = unit.handler.rsplit("::").next().unwrap_or_default();
            let code = std::fs::read_to_string(rust_app.join(&unit.file)).unwrap_or_default();
            (unit.key.clone(), !is_pending(&code, function))
        })
        .collect()
}

pub fn is_pending(code: &str, function: &str) -> bool {
    let Some(start) = code.find(&format!("pub async fn {function}(")) else {
        return true;
    };
    let rest = &code[start..];
    let end = rest[1..]
        .find("pub async fn ")
        .map_or(rest.len(), |e| e + 1);
    rest[..end].contains(PENDING)
}

fn check(
    apps: &Apps,
    recording: &Recording,
    workspace: &Workspace,
    ignore: &[Ignore],
    native: bool,
) -> CaseResult {
    let actual = record::run(
        &apps.rust.url,
        &recording.case.request,
        &workspace.seed(),
        &workspace.database(),
    );
    let (differences, actual) = match actual {
        Ok(actual) => (compare(&recording.expected, &actual, ignore), Some(actual)),
        Err(error) => (vec![format!("request failed: {error}")], None),
    };
    CaseResult {
        name: recording.case.name.clone(),
        unit: recording.case.unit.clone(),
        passed: differences.is_empty(),
        native,
        differences,
        actual,
    }
}

/// What differs between two outcomes, after normalizing values that change on every run.
pub fn compare(expected: &Outcome, actual: &Outcome, ignore: &[Ignore]) -> Vec<String> {
    let mut out = Vec::new();
    if expected.status != actual.status {
        out.push(format!(
            "status: expected {}, got {}",
            expected.status, actual.status
        ));
    }
    if expected.content_type != actual.content_type {
        out.push(format!(
            "content-type: expected {:?}, got {:?}",
            expected.content_type, actual.content_type
        ));
    }
    if expected.location != actual.location {
        out.push(format!(
            "location: expected {:?}, got {:?}",
            expected.location, actual.location
        ));
    }
    if expected.status < 500 {
        let (mut e, mut a) = (normalize(&expected.body), normalize(&actual.body));
        for rule in ignore
            .iter()
            .filter(|r| r.status.is_none_or(|s| s == expected.status))
        {
            let segments = path_segments(&rule.path);
            remove_path(&mut e, &segments);
            remove_path(&mut a, &segments);
        }
        if e != a {
            out.push(format!("body: {}", value_diff(&e, &a, "$")));
        }
    }
    let (e, a) = (
        normalize(&serde_json::to_value(&expected.db).unwrap_or_default()),
        normalize(&serde_json::to_value(&actual.db).unwrap_or_default()),
    );
    if e != a {
        out.push(format!("database: {}", value_diff(&e, &a, "db")));
    }
    out
}

fn path_segments(path: &str) -> Vec<String> {
    path.trim_start_matches('$')
        .replace("[*]", ".*")
        .split('.')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn remove_path(value: &mut Value, segments: &[String]) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    match value {
        Value::Object(map) if rest.is_empty() => {
            map.remove(first);
        }
        Value::Object(map) => {
            if let Some(child) = map.get_mut(first) {
                remove_path(child, rest);
            }
        }
        Value::Array(items) if first == "*" => {
            for item in items {
                remove_path(item, rest);
            }
        }
        _ => {}
    }
}

pub fn normalize(value: &Value) -> Value {
    let time = regex::Regex::new(
        r"^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:?\d{2})?$",
    )
    .expect("valid regex");
    match value {
        Value::String(s) if time.is_match(s) => Value::String("<time>".into()),
        Value::String(s) if s.contains('<') => Value::String(normalize_html(&normalize_origin(s))),
        Value::String(s) if s.contains("://") => Value::String(normalize_origin(s)),
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), normalize(v))).collect())
        }
        other => other.clone(),
    }
}

/// The apps run on random local ports, so absolute URLs to them differ only by origin.
fn normalize_origin(text: &str) -> String {
    let origin = regex::Regex::new(r"https?://(127\.0\.0\.1|localhost|\[::1\])(:\d+)?")
        .expect("valid regex");
    origin.replace_all(text, "<origin>").into_owned()
}

fn normalize_html(html: &str) -> String {
    let token = regex::Regex::new(r#"(name="_token" value="|name="csrf-token" content=")[^"]*""#)
        .expect("valid regex");
    let space = regex::Regex::new(r"\s+").expect("valid regex");
    space
        .replace_all(&token.replace_all(html, "$1<token>\""), " ")
        .trim()
        .to_owned()
}

/// The first place two JSON values differ, as `path: expected X, got Y`.
pub fn value_diff(expected: &Value, actual: &Value, path: &str) -> String {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => {
            for (key, value) in e {
                match a.get(key) {
                    None => return format!("{path}.{key} missing (expected {})", short(value)),
                    Some(other) if other != value => {
                        return value_diff(value, other, &format!("{path}.{key}"));
                    }
                    _ => {}
                }
            }
            if let Some(key) = a.keys().find(|k| !e.contains_key(*k)) {
                return format!("{path}.{key} unexpected ({})", short(&a[key]));
            }
            format!("{path} differs")
        }
        (Value::Array(e), Value::Array(a)) => {
            if e.len() != a.len() {
                return format!("{path} has {} items, expected {}", a.len(), e.len());
            }
            for (i, (x, y)) in e.iter().zip(a).enumerate() {
                if x != y {
                    return value_diff(x, y, &format!("{path}[{i}]"));
                }
            }
            format!("{path} differs")
        }
        _ => format!(
            "{path}: expected {}, got {}",
            short(expected),
            short(actual)
        ),
    }
}

fn short(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 200 {
        format!("{}…", text.chars().take(200).collect::<String>())
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn outcome(status: u16, body: Value) -> Outcome {
        Outcome {
            status,
            content_type: Some("application/json".into()),
            body,
            ..Default::default()
        }
    }

    #[test]
    fn ignores_times_origins_and_configured_paths() {
        let expected = outcome(
            200,
            json!({"created_at": "2026-01-01T00:00:00.000000Z", "url": "http://127.0.0.1:4000/api/x?page=1"}),
        );
        let actual = outcome(
            200,
            json!({"created_at": "2026-12-02T03:04:05Z", "url": "http://127.0.0.1:5000/api/x?page=1"}),
        );
        assert!(compare(&expected, &actual, &[]).is_empty());

        let expected = outcome(
            404,
            json!({"message": "No query results for model [App\\Models\\Chirp] 9"}),
        );
        let actual = outcome(404, json!({"message": "Not Found"}));
        assert_eq!(compare(&expected, &actual, &[]).len(), 1);
        assert!(compare(&expected, &actual, &Ignore::defaults()).is_empty());

        let ignore = [Ignore {
            path: "$.data[*].secret".into(),
            status: None,
        }];
        let expected = outcome(200, json!({"data": [{"id": 1, "secret": "a"}]}));
        let actual = outcome(200, json!({"data": [{"id": 1, "secret": "b"}]}));
        assert!(compare(&expected, &actual, &ignore).is_empty());
        let actual = outcome(200, json!({"data": [{"id": 2, "secret": "b"}]}));
        assert_eq!(
            compare(&expected, &actual, &ignore),
            vec!["body: $.data[0].id: expected 1, got 2"]
        );
    }
}
