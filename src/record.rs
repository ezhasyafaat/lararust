//! Running requests against an app and capturing what it does: the response and the database changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cases::{Case, Request};
use crate::db;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Outcome {
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub body: Value,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub db: db::Changes,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Recording {
    #[serde(flatten)]
    pub case: Case,
    pub expected: Outcome,
}

/// Where a Rust app keeps what `record` and `gate` produce.
pub struct Workspace {
    pub dir: PathBuf,
}

impl Workspace {
    pub fn new(rust_app: &Path) -> Result<Self> {
        let dir = rust_app.join(".lararust");
        std::fs::create_dir_all(&dir)?;
        Ok(Workspace { dir })
    }
    pub fn seed(&self) -> PathBuf {
        self.dir.join("seed.sqlite")
    }
    pub fn database(&self) -> PathBuf {
        self.dir.join("database.sqlite")
    }
    pub fn recordings(&self) -> PathBuf {
        self.dir.join("recordings.json")
    }
    pub fn probe(&self) -> PathBuf {
        self.dir.join("probe.json")
    }
    pub fn gate(&self) -> PathBuf {
        self.dir.join("gate.json")
    }

    pub fn load_recordings(&self) -> Result<Vec<Recording>> {
        let text = std::fs::read_to_string(self.recordings())
            .map_err(|_| anyhow::anyhow!("no recordings yet; run `lararust record` first"))?;
        Ok(serde_json::from_str(&text)?)
    }
}

/// Restore the seeded database, send `request` to `base`, and capture the outcome.
pub fn run(base: &str, request: &Request, seed: &Path, database: &Path) -> Result<Outcome> {
    db::restore(seed, database)?;
    let before = db::snapshot(database)?;
    let mut outcome = send(base, request)?;
    let after = db::snapshot(database)?;
    outcome.db = db::changes(&before, &after);
    Ok(outcome)
}

pub fn send(base: &str, request: &Request) -> Result<Outcome> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(60))
        .build();
    let mut call = agent.request(&request.method, &format!("{base}{}", request.path));
    for (name, value) in &request.headers {
        call = call.set(name, value);
    }
    let result = match &request.body {
        Some(body) => call.send_string(&body.to_string()),
        None => call.call(),
    };
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => return Err(error.into()),
    };
    let status = response.status();
    let content_type = response
        .header("content-type")
        .map(|v| v.split(';').next().unwrap_or(v).trim().to_owned());
    let location = response.header("location").map(|l| strip_origin(l, base));
    let text = response.into_string().unwrap_or_default();
    let body = if content_type.as_deref().is_some_and(|c| c.contains("json")) {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    } else {
        Value::String(text)
    };
    Ok(Outcome {
        status,
        content_type,
        location,
        body,
        db: db::Changes::new(),
    })
}

fn strip_origin(location: &str, base: &str) -> String {
    let re = regex::Regex::new(r"^https?://[^/]+").expect("valid regex");
    let _ = base;
    re.replace(location, "").into_owned()
}
