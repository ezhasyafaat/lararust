//! SQLite snapshots of an app's tables and the changes between two of them.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::types::ValueRef;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Tables that belong to framework plumbing rather than the app's data.
const IGNORED: &[&str] = &[
    "migrations",
    "sqlite_sequence",
    "cache",
    "cache_locks",
    "jobs",
    "job_batches",
    "failed_jobs",
    "sessions",
    "password_reset_tokens",
    "_sqlx_migrations",
];

pub type Snapshot = BTreeMap<String, BTreeMap<i64, Map<String, Value>>>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TableChanges {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inserted: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<Value>,
}

pub type Changes = BTreeMap<String, TableChanges>;

pub fn snapshot(database: &Path) -> Result<Snapshot> {
    let conn = rusqlite::Connection::open(database)?;
    let mut tables = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let name = row?;
            if !IGNORED.contains(&name.as_str()) {
                tables.push(name);
            }
        }
    }
    let mut out = Snapshot::new();
    for table in tables {
        let mut stmt = match conn.prepare(&format!("SELECT rowid AS __rowid, * FROM \"{table}\"")) {
            Ok(stmt) => stmt,
            Err(_) => continue,
        };
        let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let mut rows = stmt.query([])?;
        let mut map = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let rowid: i64 = row.get(0)?;
            let mut object = Map::new();
            for (i, name) in names.iter().enumerate().skip(1) {
                object.insert(name.clone(), sql_value(row.get_ref(i)?));
            }
            map.insert(rowid, object);
        }
        out.insert(table, map);
    }
    Ok(out)
}

fn sql_value(value: ValueRef) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => Value::from(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::String(format!("<{} bytes>", b.len())),
    }
}

pub fn changes(before: &Snapshot, after: &Snapshot) -> Changes {
    let mut out = Changes::new();
    let empty = BTreeMap::new();
    let tables: std::collections::BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for table in tables {
        let old = before.get(table).unwrap_or(&empty);
        let new = after.get(table).unwrap_or(&empty);
        let mut change = TableChanges::default();
        for (id, row) in new {
            match old.get(id) {
                None => change.inserted.push(Value::Object(row.clone())),
                Some(previous) if previous != row => {
                    let mut diff = Map::new();
                    for (column, value) in row {
                        if previous.get(column) != Some(value) {
                            diff.insert(column.clone(), value.clone());
                        }
                    }
                    let key = row.get("id").cloned().unwrap_or(Value::from(*id));
                    change
                        .updated
                        .push(serde_json::json!({ "id": key, "set": diff }));
                }
                _ => {}
            }
        }
        for (id, row) in old {
            if !new.contains_key(id) {
                change.deleted.push(Value::Object(row.clone()));
            }
        }
        if change != TableChanges::default() {
            out.insert(table.clone(), change);
        }
    }
    out
}

/// Replace `target` with a copy of `seed`, dropping any journal files left beside it.
pub fn restore(seed: &Path, target: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", target.display()));
    }
    std::fs::copy(seed, target)?;
    Ok(())
}

/// The first value of `column` in `table`, to fill a route parameter or an `exists` rule.
pub fn first_value(database: &Path, table: &str, column: &str) -> Option<Value> {
    let conn = rusqlite::Connection::open(database).ok()?;
    let sql = format!("SELECT \"{column}\" FROM \"{table}\" ORDER BY rowid LIMIT 1");
    conn.query_row(&sql, [], |row| Ok(sql_value(row.get_ref(0)?)))
        .ok()
}
