//! `lararust.json`: the PHP app a Rust app is ported from, and where each route stands.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const FILE: &str = "lararust.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub php_app: PathBuf,
    pub units: Vec<Unit>,
    pub rules: Vec<String>,
    /// Response values the gate doesn't compare, such as framework-worded error messages.
    pub ignore: Vec<Ignore>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Ignore {
    /// A JSON path such as `$.message` or `$.data[*].excerpt`.
    pub path: String,
    /// Only for responses with this status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl Ignore {
    /// Laravel PHP and Laravel for Rust word their own 404 and 405 errors differently.
    pub fn defaults() -> Vec<Self> {
        [404, 405]
            .into_iter()
            .map(|status| Ignore {
                path: "$.message".into(),
                status: Some(status),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Unit {
    /// `GET api/posts/{post}`
    pub key: String,
    pub methods: Vec<String>,
    pub uri: String,
    pub rust_path: String,
    /// `posts::show`
    pub handler: String,
    pub file: String,
    pub php_source: Option<String>,
    pub status: Status,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Pending,
    Ported,
    Passing,
}

impl State {
    pub fn load(rust_app: &Path) -> Result<Self> {
        let path = rust_app.join(FILE);
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!("reading {} (run `lararust scaffold` first)", path.display())
        })?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save(&self, rust_app: &Path) -> Result<()> {
        std::fs::write(
            rust_app.join(FILE),
            serde_json::to_string_pretty(self)? + "\n",
        )?;
        Ok(())
    }
}
