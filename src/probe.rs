//! What `assets/probe.php` reports about a Laravel PHP application.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::php;

pub const PROBE_PHP: &str = include_str!("../assets/probe.php");

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Probe {
    pub laravel_version: String,
    pub php_version: String,
    pub base: String,
    pub routes: Vec<Route>,
    pub models: Vec<Model>,
    pub form_requests: Vec<FormRequest>,
    pub jobs: Vec<Class>,
    pub mails: Vec<Class>,
    pub notifications: Vec<Class>,
    pub events: Vec<Class>,
    pub listeners: Vec<Class>,
    pub policies: Vec<Class>,
    pub commands: Vec<Class>,
    pub other_classes: Vec<Class>,
    pub schema: Vec<Table>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub code: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Route {
    pub methods: Vec<String>,
    pub uri: String,
    pub name: Option<String>,
    pub middleware: Vec<String>,
    pub parameters: Vec<String>,
    pub binding_fields: BTreeMap<String, String>,
    pub domain: Option<String>,
    pub action: String,
    pub controller: Option<String>,
    pub method: Option<String>,
    pub source: Option<Source>,
    pub params: Vec<Param>,
    pub returns: Vec<String>,
    pub vendor: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Param {
    pub name: String,
    pub types: Vec<String>,
    pub kind: String,
    pub optional: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Model {
    pub class: String,
    pub short: String,
    pub table: String,
    pub key: String,
    pub key_type: String,
    pub incrementing: bool,
    pub timestamps: bool,
    pub fillable: Vec<String>,
    pub guarded: Vec<String>,
    pub hidden: Vec<String>,
    pub visible: Vec<String>,
    pub casts: BTreeMap<String, String>,
    pub appends: Vec<String>,
    pub with: Vec<String>,
    pub route_key: String,
    pub traits: Vec<String>,
    pub authenticatable: bool,
    pub relations: Vec<Relation>,
    pub source: Option<Source>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Relation {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub related: String,
    pub related_table: String,
    pub foreign_key: Option<String>,
    pub owner_key: Option<String>,
    pub local_key: Option<String>,
    pub pivot_table: Option<String>,
    pub foreign_pivot_key: Option<String>,
    pub related_pivot_key: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FormRequest {
    pub class: String,
    pub short: String,
    /// In declaration order, which is the order Laravel reports errors in.
    pub rules: indexmap::IndexMap<String, Vec<String>>,
    pub authorize: Option<String>,
    pub messages: BTreeMap<String, String>,
    pub source: Option<Source>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Class {
    pub class: String,
    pub short: String,
    pub signature: Option<String>,
    pub source: Option<Source>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    pub indexes: Vec<Value>,
    pub foreign_keys: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Column {
    pub name: String,
    pub type_name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub nullable: bool,
    pub default: Option<Value>,
    pub auto_increment: bool,
}

impl Probe {
    /// Migrate a scratch SQLite database for the app, then run the probe against it.
    pub fn run(app: &Path, database: &Path) -> Result<Self> {
        php::fresh_database(app, database, true)?;
        let script =
            std::env::temp_dir().join(format!("lararust-probe-{}.php", std::process::id()));
        std::fs::write(&script, PROBE_PHP)?;
        let output = php::command(app, database)
            .arg(&script)
            .arg(app)
            .output()
            .context("running php")?;
        let _ = std::fs::remove_file(&script);
        if !output.status.success() {
            bail!("probe failed:\n{}", String::from_utf8_lossy(&output.stderr));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let json = stdout
            .find('{')
            .map_or(stdout.as_ref(), |start| &stdout[start..]);
        serde_json::from_str(json).context("parsing the probe's JSON")
    }

    pub fn model(&self, class: &str) -> Option<&Model> {
        self.models
            .iter()
            .find(|m| m.class == class || m.short == class)
    }

    pub fn model_for_table(&self, table: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.table == table)
    }

    pub fn form_request(&self, class: &str) -> Option<&FormRequest> {
        self.form_requests.iter().find(|f| f.class == class)
    }

    /// Routes the application defines itself, not ones a package or the framework registers.
    pub fn app_routes(&self) -> impl Iterator<Item = &Route> {
        self.routes.iter().filter(|r| !r.vendor)
    }
}

impl Route {
    /// The route's methods without the `HEAD` Laravel adds to every `GET`.
    pub fn verbs(&self) -> Vec<&str> {
        self.methods
            .iter()
            .map(String::as_str)
            .filter(|m| *m != "HEAD")
            .collect()
    }

    /// A stable identifier such as `GET api/posts/{post}`.
    pub fn key(&self) -> String {
        format!("{} {}", self.verbs().join("|"), self.uri)
    }

    pub fn is_api(&self) -> bool {
        self.middleware.iter().any(|m| m == "api")
            || self.uri == "api"
            || self.uri.starts_with("api/")
    }
}
