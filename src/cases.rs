//! Requests to record: generated from the app's routes and FormRequests, plus any the user writes.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db;
use crate::probe::{Probe, Route};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub method: String,
    pub path: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Case {
    pub name: String,
    /// The route key (`GET api/posts/{post}`) this request exercises.
    pub unit: String,
    pub request: Request,
}

/// Cases for every application route, using values from the seeded `database`.
pub fn generate(probe: &Probe, database: &Path) -> Vec<Case> {
    let mut cases = Vec::new();
    for route in probe.app_routes() {
        let verbs = route.verbs();
        let Some(method) = verbs.first().map(|m| m.to_string()) else {
            continue;
        };
        let method = if method == "ANY" {
            "GET".to_owned()
        } else {
            method
        };
        let headers = headers(route, method != "GET");
        let path = fill_path(route, probe, database, false);
        let request_class = route
            .params
            .iter()
            .find(|p| p.kind == "form_request")
            .and_then(|p| p.types.first());
        let base = format!("{} {}", method, route.uri);
        if let Some(class) = request_class.and_then(|c| probe.form_request(c)) {
            cases.push(case(
                &format!("{base} invalid"),
                route,
                &method,
                &path,
                &headers,
                Some(json!({})),
            ));
            let body = valid_body(&class.rules, probe, database);
            cases.push(case(
                &format!("{base} valid"),
                route,
                &method,
                &path,
                &headers,
                Some(Value::Object(body)),
            ));
        } else if method == "GET" || method == "DELETE" {
            cases.push(case(&base, route, &method, &path, &headers, None));
            let source = route
                .source
                .as_ref()
                .map(|s| s.code.as_str())
                .unwrap_or_default();
            if method == "GET" && source.contains("paginate") {
                cases.push(case(
                    &format!("{base} page 2"),
                    route,
                    &method,
                    &format!("{path}?page=2"),
                    &headers,
                    None,
                ));
            }
        } else {
            cases.push(case(
                &base,
                route,
                &method,
                &path,
                &headers,
                Some(json!({})),
            ));
        }
        if route.params.iter().any(|p| p.kind == "model") {
            let missing = fill_path(route, probe, database, true);
            cases.push(case(
                &format!("{base} missing"),
                route,
                &method,
                &missing,
                &headers,
                None,
            ));
        }
    }
    cases
}

/// Cases from a JSON file: `[{"name", "method", "path", "headers", "body"}]`.
pub fn from_file(path: &Path, probe: &Probe) -> anyhow::Result<Vec<Case>> {
    let text = std::fs::read_to_string(path)?;
    let requests: Vec<Value> = serde_json::from_str(&text)?;
    let mut cases = Vec::new();
    for (i, value) in requests.into_iter().enumerate() {
        let request: Request = serde_json::from_value(value.clone())?;
        let unit = match_route(probe, &request.method, &request.path)
            .map(Route::key)
            .unwrap_or_default();
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or(format!("custom {i}"));
        cases.push(Case {
            name,
            unit,
            request,
        });
    }
    Ok(cases)
}

/// The application route that `method` and `path` would reach.
pub fn match_route<'a>(probe: &'a Probe, method: &str, path: &str) -> Option<&'a Route> {
    let path = path.split('?').next().unwrap_or_default().trim_matches('/');
    let segments: Vec<&str> = path.split('/').collect();
    probe.app_routes().find(|route| {
        let method_matches = route
            .methods
            .iter()
            .any(|m| m.eq_ignore_ascii_case(method) || m == "ANY");
        let pattern: Vec<&str> = route.uri.trim_matches('/').split('/').collect();
        method_matches
            && pattern.len() == segments.len()
            && pattern
                .iter()
                .zip(&segments)
                .all(|(p, s)| (p.starts_with('{') && !s.is_empty()) || p == s)
    })
}

fn case(
    name: &str,
    route: &Route,
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    body: Option<Value>,
) -> Case {
    Case {
        name: name.to_owned(),
        unit: route.key(),
        request: Request {
            method: method.to_owned(),
            path: path.to_owned(),
            headers: headers.clone(),
            body,
        },
    }
}

fn headers(route: &Route, has_body: bool) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if route.is_api() || has_body {
        headers.insert("accept".into(), "application/json".into());
    }
    if has_body {
        headers.insert("content-type".into(), "application/json".into());
    }
    headers
}

fn fill_path(route: &Route, probe: &Probe, database: &Path, missing: bool) -> String {
    let mut path = format!("/{}", route.uri.trim_start_matches('/'));
    for name in &route.parameters {
        let param = route.params.iter().find(|p| &p.name == name);
        let model = param
            .filter(|p| p.kind == "model")
            .and_then(|p| p.types.first())
            .and_then(|c| probe.model(c));
        let value = match model {
            Some(_) if missing => "999999".to_owned(),
            Some(model) => {
                let column = route
                    .binding_fields
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| model.route_key.clone());
                db::first_value(database, &model.table, &column)
                    .map(|v| plain(&v))
                    .unwrap_or_else(|| "1".into())
            }
            None => "1".to_owned(),
        };
        let re = regex::Regex::new(&format!(r"\{{{}(:[^}}]*)?\??\}}", regex::escape(name)))
            .expect("valid regex");
        path = re.replace(&path, value.as_str()).into_owned();
    }
    path
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A request body that should pass `rules`.
pub fn valid_body(
    rules: &indexmap::IndexMap<String, Vec<String>>,
    probe: &Probe,
    database: &Path,
) -> Map<String, Value> {
    let mut body = Map::new();
    for (field, rules) in rules {
        if field.contains('.') {
            continue;
        }
        let has = |r: &str| {
            rules
                .iter()
                .any(|x| x == r || x.starts_with(&format!("{r}:")))
        };
        let param = |r: &str| {
            rules
                .iter()
                .find_map(|x| x.strip_prefix(&format!("{r}:")))
                .map(str::to_owned)
        };
        let numeric = has("integer") || has("numeric");
        let value = if let Some(values) = param("in") {
            Value::String(
                values
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_owned(),
            )
        } else if let Some(exists) = param("exists") {
            let mut parts = exists.split(',');
            let table = parts
                .next()
                .unwrap_or_default()
                .rsplit('.')
                .next()
                .unwrap_or_default()
                .to_owned();
            let column = parts.next().unwrap_or("id").to_owned();
            db::first_value(database, &table, &column).unwrap_or(Value::from(1))
        } else if has("boolean") || has("accepted") {
            Value::Bool(true)
        } else if numeric {
            let min = param("min")
                .and_then(|m| m.parse::<f64>().ok())
                .unwrap_or(1.0)
                .max(1.0);
            Value::from(min as i64)
        } else if has("email") {
            Value::String(format!("{}@example.com", field.replace('_', ".")))
        } else if has("url") {
            Value::String("https://example.com".into())
        } else if has("date") {
            Value::String("2026-01-15".into())
        } else if has("array") {
            Value::Array(Vec::new())
        } else {
            let min = param("min")
                .and_then(|m| m.parse::<usize>().ok())
                .unwrap_or(0);
            let max = param("max")
                .and_then(|m| m.parse::<usize>().ok())
                .unwrap_or(255);
            let mut text = if has("alpha_dash") || has("unique") && !has("email") {
                format!("sample-{}-lararust", field.replace('_', "-"))
            } else {
                format!("Sample {} from lararust", field.replace('_', " "))
            };
            while text.len() < min {
                text.push_str(" more");
            }
            text.truncate(max.max(min).max(1));
            Value::String(text)
        };
        if has("confirmed") {
            body.insert(format!("{field}_confirmation"), value.clone());
        }
        let _ = probe;
        body.insert(field.clone(), value);
    }
    body
}
