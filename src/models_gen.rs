//! Generating Laravel for Rust models from Eloquent models and the replayed schema.

use std::collections::{BTreeMap, BTreeSet};

use crate::migrations::{ColumnDef, TableDef};
use crate::naming::{class_basename, default_table, ident, rust_string, snake};
use crate::probe::{Model, Probe};

/// The Rust type of a column, without the `Option` a nullable column adds.
pub fn column_type(column: &ColumnDef, cast: Option<&str>) -> String {
    if let Some(cast) = cast {
        let cast = cast.split(':').next().unwrap_or(cast);
        match cast {
            "bool" | "boolean" => return "bool".into(),
            "int" | "integer" => return "i64".into(),
            "float" | "double" | "real" => return "f64".into(),
            "decimal" => return "laravel::numeric::Decimal".into(),
            "array" | "json" | "object" | "collection" | "encrypted:array" => {
                return "serde_json::Value".into();
            }
            "datetime" | "immutable_datetime" | "timestamp" => return "Timestamp".into(),
            "date" | "immutable_date" => return "laravel::time::civil::Date".into(),
            "hashed" => return "laravel::hash::PasswordHash".into(),
            _ => {}
        }
    }
    match column.kind.as_str() {
        "id" | "bigInteger" | "integer" | "mediumInteger" | "smallInteger" | "tinyInteger"
        | "foreignId" => "i64",
        "float" | "double" => "f64",
        "decimal" => "laravel::numeric::Decimal",
        "boolean" => "bool",
        "json" | "jsonb" => "serde_json::Value",
        "date" => "laravel::time::civil::Date",
        "time" | "timeTz" => "laravel::time::civil::Time",
        "dateTime" | "dateTimeTz" => "laravel::time::civil::DateTime",
        "timestamp" | "timestampTz" | "softDeletes" => "Timestamp",
        "year" => "i32",
        "binary" => "Vec<u8>",
        "uuid" | "foreignUuid" => "laravel::str::Uuid",
        "ulid" | "foreignUlid" => "laravel::str::Ulid",
        "ipAddress" => "std::net::IpAddr",
        "rememberToken" => "laravel::auth::RememberToken",
        _ => "String",
    }
    .to_owned()
}

pub struct Generated {
    pub file: String,
    pub code: String,
    pub notes: Vec<String>,
}

/// The fields of `model`'s columns, with their Rust types, for fill structs to match.
pub fn field_types(
    model: &Model,
    tables: &BTreeMap<String, TableDef>,
) -> BTreeMap<String, (String, bool)> {
    let Some(table) = tables.get(&model.table) else {
        return BTreeMap::new();
    };
    table
        .columns
        .iter()
        .map(|c| {
            (
                c.name.clone(),
                (
                    column_type(c, model.casts.get(&c.name).map(String::as_str)),
                    c.nullable,
                ),
            )
        })
        .collect()
}

pub fn generate(model: &Model, probe: &Probe, tables: &BTreeMap<String, TableDef>) -> Generated {
    let mut notes = Vec::new();
    let name = model.short.clone();
    let mut uses: BTreeSet<String> = BTreeSet::from(["laravel::model::model".to_owned()]);
    let mut attrs = Vec::new();
    if model.table != default_table(&name) {
        attrs.push(format!("table = {}", rust_string(&model.table)));
    }
    if model.route_key != model.key && !model.route_key.is_empty() {
        attrs.push(format!("route_key = {}", rust_string(&model.route_key)));
    }
    let mut lines = Vec::new();
    match tables.get(&model.table) {
        Some(table) => {
            for column in &table.columns {
                let mut ty = column_type(column, model.casts.get(&column.name).map(String::as_str));
                if ty == "Timestamp" {
                    uses.insert("laravel::time::Timestamp".into());
                }
                if column.nullable {
                    ty = format!("Option<{ty}>");
                }
                if column.name == model.key && model.key != "id" {
                    lines.push("    #[key]".to_owned());
                }
                if !column.values.is_empty() {
                    let values: Vec<String> =
                        column.values.iter().map(|v| rust_string(v)).collect();
                    lines.push(format!("    /// One of {}.", values.join(", ")));
                }
                if column.has_default {
                    lines.push("    #[default]".to_owned());
                }
                if model.hidden.contains(&column.name) {
                    lines.push("    #[serde(skip)]".to_owned());
                }
                let field = ident(&column.name);
                if field.starts_with("r#")
                    || ["query", "find", "create", "update", "delete"].contains(&field.as_str())
                {
                    lines.push(format!("    #[column({})]", rust_string(&column.name)));
                    lines.push(format!("    pub {}_column: {ty},", column.name));
                } else {
                    lines.push(format!("    pub {field}: {ty},"));
                }
            }
        }
        None => notes.push(format!(
            "{name}: no migration creates table `{}`; add its fields by hand",
            model.table
        )),
    }
    for relation in &model.relations {
        let related = class_basename(&relation.related).to_owned();
        if probe.model(&relation.related).is_none() {
            notes.push(format!(
                "{name}::{}: related model {related} isn't in app/Models",
                relation.name
            ));
            continue;
        }
        let field = ident(&snake(&relation.name));
        let (attr, wrapper, args) = match relation.kind.as_str() {
            "BelongsTo" => {
                let fk = relation.foreign_key.clone().unwrap_or_default();
                let nullable = tables
                    .get(&model.table)
                    .and_then(|t| t.column(&fk))
                    .is_some_and(|c| c.nullable);
                let mut args = Vec::new();
                if fk != format!("{}_id", snake(&relation.name)) {
                    args.push(format!("foreign_key = {}", rust_string(&fk)));
                }
                if relation.owner_key.as_deref().is_some_and(|k| k != "id") {
                    args.push(format!(
                        "owner_key = {}",
                        rust_string(relation.owner_key.as_deref().unwrap_or_default())
                    ));
                }
                let ty = if nullable {
                    format!("BelongsTo<Option<{related}>>")
                } else {
                    format!("BelongsTo<{related}>")
                };
                ("belongs_to", ty, args)
            }
            "HasMany" | "HasOne" => {
                let fk = relation.foreign_key.clone().unwrap_or_default();
                let mut args = Vec::new();
                if fk != format!("{}_id", snake(&name)) {
                    args.push(format!("foreign_key = {}", rust_string(&fk)));
                }
                if relation.local_key.as_deref().is_some_and(|k| k != "id") {
                    args.push(format!(
                        "local_key = {}",
                        rust_string(relation.local_key.as_deref().unwrap_or_default())
                    ));
                }
                if relation.kind == "HasMany" {
                    ("has_many", format!("HasMany<{related}>"), args)
                } else {
                    ("has_one", format!("HasOne<Option<{related}>>"), args)
                }
            }
            "BelongsToMany" => {
                let mut pair = [snake(&name), snake(&related)];
                pair.sort();
                let mut args = Vec::new();
                let table = relation.pivot_table.clone().unwrap_or_default();
                if table != pair.join("_") {
                    args.push(format!("table = {}", rust_string(&table)));
                }
                if relation
                    .foreign_pivot_key
                    .as_deref()
                    .is_some_and(|k| k != format!("{}_id", snake(&name)))
                {
                    args.push(format!(
                        "foreign_join_key = {}",
                        rust_string(relation.foreign_pivot_key.as_deref().unwrap_or_default())
                    ));
                }
                if relation
                    .related_pivot_key
                    .as_deref()
                    .is_some_and(|k| k != format!("{}_id", snake(&related)))
                {
                    args.push(format!(
                        "related_join_key = {}",
                        rust_string(relation.related_pivot_key.as_deref().unwrap_or_default())
                    ));
                }
                ("belongs_to_many", format!("BelongsToMany<{related}>"), args)
            }
            other => {
                notes.push(format!(
                    "{name}::{}: {other} relationships need porting by hand",
                    relation.name
                ));
                continue;
            }
        };
        let wrapper_name = wrapper.split('<').next().unwrap_or_default().to_owned();
        uses.insert(format!("laravel::model::{wrapper_name}"));
        if related != name {
            uses.insert(format!("super::{related}"));
        }
        lines.push(String::new());
        lines.push(if args.is_empty() {
            format!("    #[{attr}]")
        } else {
            format!("    #[{attr}({})]", args.join(", "))
        });
        lines.push(format!("    pub {field}: {wrapper},"));
    }
    for cast in model.casts.values() {
        if cast.contains('\\') {
            notes.push(format!(
                "{name}: cast `{cast}` needs a #[derive(Enum)] or db::Json type"
            ));
        }
    }
    if !model.appends.is_empty() {
        notes.push(format!(
            "{name}: appended attributes {:?} need porting by hand",
            model.appends
        ));
    }
    if !model.with.is_empty() {
        notes.push(format!(
            "{name}: $with {:?} eager loads by default; add .with(..) where it's queried",
            model.with
        ));
    }
    let mut model_uses: Vec<String> = Vec::new();
    let laravel_model: Vec<String> = uses
        .iter()
        .filter_map(|u| u.strip_prefix("laravel::model::").map(str::to_owned))
        .collect();
    model_uses.push(format!(
        "use laravel::model::{{{}}};",
        laravel_model.join(", ")
    ));
    for u in uses.iter().filter(|u| !u.starts_with("laravel::model::")) {
        model_uses.push(format!("use {u};"));
    }
    let header = if attrs.is_empty() {
        "#[model]".to_owned()
    } else {
        format!("#[model({})]", attrs.join(", "))
    };
    let code = format!(
        "{}\n\n{header}\npub struct {name} {{\n{}\n}}\n",
        model_uses.join("\n"),
        lines.join("\n")
    );
    Generated {
        file: format!("src/models/{}.rs", snake(&name)),
        code,
        notes,
    }
}

pub fn module_name(model: &Model) -> String {
    snake(&model.short)
}
