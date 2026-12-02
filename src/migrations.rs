//! Translating PHP migrations (Laravel's `Schema` and `Blueprint`) into Laravel for Rust ones, and
//! replaying them into the final shape of every table.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tree_sitter::{Node, Parser};

use crate::naming::{rust_string, snake};

/// A PHP value written as a migration argument.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Str(String),
    Int(String),
    Float(String),
    Bool(bool),
    Null,
    List(Vec<Arg>),
    ClassConst(String),
    Raw(String),
}

impl Arg {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Arg::Str(s) => Some(s),
            _ => None,
        }
    }

    fn rust(&self) -> String {
        match self {
            Arg::Str(s) => rust_string(s),
            Arg::Int(s) | Arg::Float(s) => s.clone(),
            Arg::Bool(b) => b.to_string(),
            Arg::Null => "None::<&str>".to_owned(),
            Arg::List(items) => format!(
                "[{}]",
                items.iter().map(Arg::rust).collect::<Vec<_>>().join(", ")
            ),
            Arg::ClassConst(class) => rust_string(class),
            Arg::Raw(code) => format!("/* {code} */"),
        }
    }

    fn strings(&self) -> Vec<String> {
        match self {
            Arg::Str(s) => vec![s.clone()],
            Arg::List(items) => items
                .iter()
                .filter_map(|i| i.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Call {
    pub name: String,
    pub args: Vec<Arg>,
}

/// One `$table->...->...;` statement.
pub type Chain = Vec<Call>;

#[derive(Debug, Clone)]
pub enum Op {
    Create { table: String, chains: Vec<Chain> },
    Alter { table: String, chains: Vec<Chain> },
    Drop { table: String, if_exists: bool },
    Rename { from: String, to: String },
    Unsupported { php: String },
}

#[derive(Debug, Clone)]
pub struct Migration {
    pub name: String,
    pub ops: Vec<Op>,
}

impl Migration {
    pub fn is_framework_default(&self) -> bool {
        matches!(
            self.name.as_str(),
            "0001_01_01_000000_create_users_table"
                | "0001_01_01_000001_create_cache_table"
                | "0001_01_01_000002_create_jobs_table"
        )
    }

    pub fn has_unsupported(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, Op::Unsupported { .. }))
    }
}

pub fn load_all(app: &Path) -> Result<Vec<Migration>> {
    let dir = app.join("database/migrations");
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "php"))
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort();
    files.iter().map(|path| parse_file(path)).collect()
}

pub fn parse_file(path: &Path) -> Result<Migration> {
    let code =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    Ok(Migration {
        name,
        ops: parse(&code),
    })
}

pub fn parse(code: &str) -> Vec<Op> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_php::LANGUAGE_PHP.into())
        .expect("PHP grammar");
    let Some(tree) = parser.parse(code, None) else {
        return vec![Op::Unsupported {
            php: "unparseable file".into(),
        }];
    };
    let src = code.as_bytes();
    let Some(up) = find_method(tree.root_node(), src, "up") else {
        return vec![Op::Unsupported {
            php: "no up() method".into(),
        }];
    };
    let Some(body) = up.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut ops = Vec::new();
    for statement in named_children(body) {
        statement_ops(statement, src, &mut ops);
    }
    ops
}

fn statement_ops(statement: Node, src: &[u8], ops: &mut Vec<Op>) {
    if statement.kind() == "comment" {
        return;
    }
    let expression = if statement.kind() == "expression_statement" {
        statement.named_child(0)
    } else {
        None
    };
    if let Some(call) = expression.filter(|e| e.kind() == "scoped_call_expression")
        && text(call.child_by_field_name("scope"), src) == "Schema"
    {
        let method = text(call.child_by_field_name("name"), src);
        let args = call
            .child_by_field_name("arguments")
            .map(|a| arguments(a))
            .unwrap_or_default();
        let first = args
            .first()
            .map(|a| value(*a, src))
            .and_then(|a| a.as_str().map(str::to_owned));
        match (method.as_str(), first) {
            ("create" | "table", Some(table)) => {
                let chains = args
                    .get(1)
                    .map(|closure| closure_chains(*closure, src))
                    .unwrap_or_default();
                ops.push(if method == "create" {
                    Op::Create { table, chains }
                } else {
                    Op::Alter { table, chains }
                });
                return;
            }
            ("dropIfExists" | "drop", Some(table)) => {
                ops.push(Op::Drop {
                    table,
                    if_exists: method == "dropIfExists",
                });
                return;
            }
            ("rename", Some(from)) => {
                if let Some(to) = args
                    .get(1)
                    .map(|a| value(*a, src))
                    .and_then(|a| a.as_str().map(str::to_owned))
                {
                    ops.push(Op::Rename { from, to });
                    return;
                }
            }
            _ => {}
        }
    }
    ops.push(Op::Unsupported {
        php: text(Some(statement), src),
    });
}

fn closure_chains(closure: Node, src: &[u8]) -> Vec<Chain> {
    let closure = unwrap_argument(closure);
    let Some(body) = closure.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut chains = Vec::new();
    for statement in named_children(body) {
        if statement.kind() == "comment" {
            continue;
        }
        let chain = statement.named_child(0).and_then(|e| flatten_chain(e, src));
        match chain {
            Some(chain) => chains.push(chain),
            None => chains.push(vec![Call {
                name: "__unsupported".into(),
                args: vec![Arg::Raw(text(Some(statement), src))],
            }]),
        }
    }
    chains
}

/// `$table->a(1)->b()` as `[a(1), b()]`; `None` when it doesn't start at a variable.
fn flatten_chain(node: Node, src: &[u8]) -> Option<Chain> {
    match node.kind() {
        "member_call_expression" | "nullsafe_member_call_expression" => {
            let mut chain = flatten_chain(node.child_by_field_name("object")?, src)?;
            let name = text(node.child_by_field_name("name"), src);
            let args = node
                .child_by_field_name("arguments")
                .map(|a| arguments(a).into_iter().map(|a| value(a, src)).collect())
                .unwrap_or_default();
            chain.push(Call { name, args });
            Some(chain)
        }
        "variable_name" => Some(Vec::new()),
        _ => None,
    }
}

fn arguments(node: Node) -> Vec<Node> {
    named_children(node)
        .into_iter()
        .filter(|n| n.kind() == "argument")
        .collect()
}

fn unwrap_argument(node: Node) -> Node {
    if node.kind() == "argument" {
        node.named_child(node.named_child_count().saturating_sub(1) as u32)
            .unwrap_or(node)
    } else {
        node
    }
}

fn value(node: Node, src: &[u8]) -> Arg {
    let node = unwrap_argument(node);
    match node.kind() {
        "string" | "encapsed_string" => {
            let raw = text(Some(node), src);
            let inner = raw.get(1..raw.len().saturating_sub(1)).unwrap_or_default();
            if node.kind() == "encapsed_string" && inner.contains('$') {
                Arg::Raw(raw)
            } else {
                Arg::Str(inner.replace("\\'", "'").replace("\\\\", "\\"))
            }
        }
        "integer" => Arg::Int(text(Some(node), src)),
        "float" => Arg::Float(text(Some(node), src)),
        "boolean" => Arg::Bool(text(Some(node), src).eq_ignore_ascii_case("true")),
        "null" => Arg::Null,
        "unary_op_expression" => {
            let raw = text(Some(node), src);
            if raw
                .trim_start_matches('-')
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.')
            {
                Arg::Int(raw)
            } else {
                Arg::Raw(raw)
            }
        }
        "array_creation_expression" => Arg::List(
            named_children(node)
                .into_iter()
                .filter(|n| n.kind() == "array_element_initializer")
                .map(|n| n.named_child(0).map_or(Arg::Null, |v| value(v, src)))
                .collect(),
        ),
        "class_constant_access_expression" => {
            let raw = text(Some(node), src);
            Arg::ClassConst(
                raw.trim_end_matches("::class")
                    .rsplit('\\')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            )
        }
        _ => Arg::Raw(text(Some(node), src)),
    }
}

fn find_method<'a>(node: Node<'a>, src: &[u8], name: &str) -> Option<Node<'a>> {
    if node.kind() == "method_declaration" && text(node.child_by_field_name("name"), src) == name {
        return Some(node);
    }
    named_children(node)
        .into_iter()
        .find_map(|child| find_method(child, src, name))
}

fn named_children(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

fn text(node: Option<Node>, src: &[u8]) -> String {
    node.and_then(|n| n.utf8_text(src).ok())
        .unwrap_or_default()
        .to_owned()
}

// ---- translation ----------------------------------------------------------------------------

/// Column types whose PHP method takes the column name and maps 1:1 onto a Rust method.
const COLUMN_TYPES: &[&str] = &[
    "bigIncrements",
    "increments",
    "mediumIncrements",
    "smallIncrements",
    "tinyIncrements",
    "bigInteger",
    "integer",
    "mediumInteger",
    "smallInteger",
    "tinyInteger",
    "float",
    "double",
    "decimal",
    "boolean",
    "char",
    "string",
    "tinyText",
    "text",
    "mediumText",
    "longText",
    "enum",
    "set",
    "json",
    "jsonb",
    "date",
    "time",
    "timeTz",
    "dateTime",
    "dateTimeTz",
    "timestamp",
    "timestampTz",
    "year",
    "binary",
    "uuid",
    "ulid",
    "foreignId",
    "foreignUuid",
    "foreignUlid",
    "ipAddress",
    "macAddress",
    "geometry",
    "geography",
    "vector",
    "unsignedBigInteger",
    "unsignedInteger",
    "unsignedMediumInteger",
    "unsignedSmallInteger",
    "unsignedTinyInteger",
    "unsignedDecimal",
    "foreignIdFor",
    "softDeletes",
    "softDeletesTz",
];

/// The Rust statement for one chain, plus a note when part of it needs a person.
pub fn translate_chain(chain: &Chain) -> (String, Option<String>) {
    let Some(first) = chain.first() else {
        return (String::new(), None);
    };
    if first.name == "__unsupported" {
        let php = first.args.first().map(|a| match a {
            Arg::Raw(r) => r.clone(),
            _ => String::new(),
        });
        let php = php.unwrap_or_default();
        return (
            format!("// TODO(lararust): {}", php.replace('\n', " ")),
            Some(php),
        );
    }
    let mut out = String::from("table");
    let mut note = None;
    let mut pending_reference: Option<(Vec<String>, Option<String>)> = None;
    for call in chain {
        let name = call.name.as_str();
        let args = &call.args;
        let column = args.first().and_then(Arg::as_str).map(rust_string);
        let rendered = match name {
            "id" => match args.first().and_then(Arg::as_str) {
                Some(c) if c != "id" => format!(".big_increments({})", rust_string(c)),
                _ => ".id()".to_owned(),
            },
            "enum" => format!(
                ".enumeration({}, {})",
                column.clone().unwrap_or_default(),
                args.get(1).map(Arg::rust).unwrap_or("[]".into())
            ),
            "string" | "char" if args.len() > 1 => format!(
                ".{}({}).length({})",
                name,
                column.clone().unwrap_or_default(),
                args[1].rust()
            ),
            "float" | "double" => format!(".{}({})", name, column.clone().unwrap_or_default()),
            "timestampTz" | "timestamp" if column.is_some() => {
                format!(".timestamp({})", column.clone().unwrap_or_default())
            }
            "dateTimeTz" => format!(".date_time({})", column.clone().unwrap_or_default()),
            "timestamps" | "timestampsTz" | "nullableTimestamps" => ".timestamps()".to_owned(),
            "softDeletes" | "softDeletesTz" => match column.as_deref() {
                Some(c) if c != "\"deleted_at\"" => format!(".timestamp({c}).nullable()"),
                _ => ".soft_deletes()".to_owned(),
            },
            "unsignedBigInteger"
            | "unsignedInteger"
            | "unsignedMediumInteger"
            | "unsignedSmallInteger"
            | "unsignedTinyInteger" => {
                let base = snake(name.trim_start_matches("unsigned"));
                format!(".{base}({}).unsigned()", column.clone().unwrap_or_default())
            }
            "unsignedDecimal" => format!(
                ".decimal({}).unsigned()",
                args.iter().map(Arg::rust).collect::<Vec<_>>().join(", ")
            ),
            "foreignIdFor" => {
                let model = match args.first() {
                    Some(Arg::ClassConst(class)) => snake(class),
                    _ => "model".to_owned(),
                };
                let col = args
                    .get(1)
                    .and_then(Arg::as_str)
                    .map(str::to_owned)
                    .unwrap_or(format!("{model}_id"));
                format!(".foreign_id({})", rust_string(&col))
            }
            "constrained" => {
                let table = args.first().and_then(Arg::as_str);
                let col = args.get(1).and_then(Arg::as_str);
                match (table, col) {
                    (Some(t), Some(c)) => {
                        format!(".references({}).column({})", rust_string(t), rust_string(c))
                    }
                    (Some(t), None) => format!(".references({})", rust_string(t)),
                    _ => ".constrained()".to_owned(),
                }
            }
            "foreign" => {
                pending_reference =
                    Some((args.first().map(Arg::strings).unwrap_or_default(), None));
                let cols = args.first().map(Arg::strings).unwrap_or_default();
                format!(
                    ".foreign([{}])",
                    cols.iter()
                        .map(|c| rust_string(c))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            "references" if pending_reference.is_some() => {
                if let Some(reference) = pending_reference.as_mut() {
                    reference.1 =
                        Some(args.first().map(Arg::strings).unwrap_or_default().join(","));
                }
                continue;
            }
            "on" if pending_reference.is_some() => {
                let referenced = pending_reference
                    .take()
                    .and_then(|r| r.1)
                    .unwrap_or_else(|| "id".to_owned());
                let cols: Vec<String> = referenced.split(',').map(rust_string).collect();
                format!(
                    ".references({}, [{}])",
                    column.clone().unwrap_or_default(),
                    cols.join(", ")
                )
            }
            "onDelete" | "onUpdate" => {
                let action = match args
                    .first()
                    .and_then(Arg::as_str)
                    .unwrap_or_default()
                    .to_lowercase()
                    .as_str()
                {
                    "cascade" => "cascade",
                    "set null" => "null",
                    "restrict" => "restrict",
                    _ => "no_action",
                };
                format!(
                    ".{action}_on_{}()",
                    if name == "onDelete" {
                        "delete"
                    } else {
                        "update"
                    }
                )
            }
            "default" => match args.first() {
                Some(Arg::Raw(raw))
                    if raw.contains("DB::raw") || raw.contains("new Expression") =>
                {
                    let inner = raw.split(['\'', '"']).nth(1).unwrap_or_default().to_owned();
                    format!(".default(laravel::db::raw!({}))", rust_string(&inner))
                }
                Some(Arg::Raw(raw)) => {
                    note = Some(format!("default value `{raw}`"));
                    format!(".default(/* TODO(lararust): {raw} */)")
                }
                Some(arg) => format!(".default({})", arg.rust()),
                None => ".default()".to_owned(),
            },
            "useCurrent" => ".use_current()".to_owned(),
            "dropColumn" | "dropColumns" => {
                let cols: Vec<String> = args.iter().flat_map(Arg::strings).collect();
                cols.iter()
                    .map(|c| format!(".drop_column({})", rust_string(c)))
                    .collect::<Vec<_>>()
                    .join(";\n            table")
            }
            "dropTimestamps" => {
                ".drop_column(\"created_at\");\n            table.drop_column(\"updated_at\")"
                    .to_owned()
            }
            "dropSoftDeletes" => ".drop_column(\"deleted_at\")".to_owned(),
            _ if COLUMN_TYPES.contains(&name) => {
                let rest: Vec<String> = args.iter().map(Arg::rust).collect();
                format!(".{}({})", snake(name), rest.join(", "))
            }
            _ => {
                let rest: Vec<String> = args.iter().map(Arg::rust).collect();
                if args.iter().any(|a| matches!(a, Arg::Raw(_))) {
                    note = Some(format!("arguments of `{name}`"));
                }
                format!(".{}({})", snake(name), rest.join(", "))
            }
        };
        out.push_str(&rendered);
    }
    out.push(';');
    (out, note)
}

/// The Rust migration file for a PHP migration, and the notes for anything it couldn't translate.
pub fn to_rust(migration: &Migration) -> (String, Vec<String>) {
    let mut notes = Vec::new();
    let mut blocks = Vec::new();
    for op in &migration.ops {
        match op {
            Op::Create { table, chains } | Op::Alter { table, chains } => {
                let method = if matches!(op, Op::Create { .. }) {
                    "create"
                } else {
                    "alter"
                };
                let mut lines = Vec::new();
                for chain in chains {
                    let (line, note) = translate_chain(chain);
                    if let Some(note) = note {
                        notes.push(format!("{table}: {note}"));
                    }
                    lines.push(format!("            {line}"));
                }
                blocks.push(format!(
                    "    tx.schema()\n        .{method}({}, |table| {{\n{}\n        }})\n        .await",
                    rust_string(table),
                    lines.join("\n")
                ));
            }
            Op::Drop { table, if_exists } => {
                let method = if *if_exists { "drop_if_exists" } else { "drop" };
                blocks.push(format!(
                    "    tx.schema().{method}({}).await",
                    rust_string(table)
                ));
            }
            Op::Rename { from, to } => {
                blocks.push(format!(
                    "    tx.schema().rename({}, {}).await",
                    rust_string(from),
                    rust_string(to)
                ));
            }
            Op::Unsupported { php } => {
                notes.push(format!(
                    "statement needs porting by hand: {}",
                    php.lines().next().unwrap_or_default()
                ));
                let commented: Vec<String> = php.lines().map(|l| format!("    // {l}")).collect();
                blocks.push(format!("    // TODO(lararust): port this statement by hand.\n{}\n    let _ = &tx;\n    Ok::<(), laravel::Error>(())", commented.join("\n")));
            }
        }
    }
    let body = if blocks.is_empty() {
        "    Ok(())".to_owned()
    } else {
        let last = blocks.len() - 1;
        blocks
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if i == last {
                    b.clone()
                } else {
                    format!("{b}?;")
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let code = format!(
        "use laravel::db::AnyTransaction;\n\npub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {{\n{body}\n}}\n"
    );
    (code, notes)
}

// ---- replaying the schema -------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ColumnDef {
    pub name: String,
    /// The PHP column method, such as `string` or `foreignId`.
    pub kind: String,
    pub nullable: bool,
    pub has_default: bool,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TableDef {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    pub primary: Vec<String>,
}

impl TableDef {
    pub fn column(&self, name: &str) -> Option<&ColumnDef> {
        self.columns.iter().find(|c| c.name == name)
    }
}

/// The tables after running every migration in order.
pub fn replay(migrations: &[Migration]) -> BTreeMap<String, TableDef> {
    let mut tables: BTreeMap<String, TableDef> = BTreeMap::new();
    for migration in migrations {
        for op in &migration.ops {
            match op {
                Op::Create { table, chains } => {
                    let mut def = TableDef {
                        name: table.clone(),
                        ..Default::default()
                    };
                    for chain in chains {
                        apply(&mut def, chain);
                    }
                    tables.insert(table.clone(), def);
                }
                Op::Alter { table, chains } => {
                    let def = tables.entry(table.clone()).or_insert_with(|| TableDef {
                        name: table.clone(),
                        ..Default::default()
                    });
                    for chain in chains {
                        apply(def, chain);
                    }
                }
                Op::Drop { table, .. } => {
                    tables.remove(table);
                }
                Op::Rename { from, to } => {
                    if let Some(mut def) = tables.remove(from) {
                        def.name = to.clone();
                        tables.insert(to.clone(), def);
                    }
                }
                Op::Unsupported { .. } => {}
            }
        }
    }
    tables
}

fn apply(table: &mut TableDef, chain: &Chain) {
    let Some(first) = chain.first() else { return };
    let name = first.name.as_str();
    let column = first.args.first().and_then(Arg::as_str).map(str::to_owned);
    let modifiers = &chain[1..];
    let has = |m: &str| modifiers.iter().any(|c| c.name == m);
    let push =
        |table: &mut TableDef, name: String, kind: &str, nullable: bool, has_default: bool| {
            let values = if kind == "enum" {
                first.args.get(1).map(Arg::strings).unwrap_or_default()
            } else {
                Vec::new()
            };
            if has("change") {
                table.columns.retain(|c| c.name != name);
            }
            table.columns.push(ColumnDef {
                name,
                kind: kind.to_owned(),
                nullable,
                has_default,
                values,
            });
        };
    let nullable = has("nullable")
        && !modifiers
            .iter()
            .any(|c| c.name == "nullable" && c.args.first() == Some(&Arg::Bool(false)));
    let has_default = has("default") || has("useCurrent");
    match name {
        "id" => {
            let col = column.unwrap_or_else(|| "id".to_owned());
            table.primary = vec![col.clone()];
            push(table, col, "id", false, false);
        }
        "increments" | "bigIncrements" | "mediumIncrements" | "smallIncrements"
        | "tinyIncrements" => {
            let col = column.unwrap_or_else(|| "id".to_owned());
            table.primary = vec![col.clone()];
            push(table, col, "id", false, false);
        }
        "timestamps" | "timestampsTz" | "nullableTimestamps" => {
            push(table, "created_at".into(), "timestamp", true, false);
            push(table, "updated_at".into(), "timestamp", true, false);
        }
        "softDeletes" | "softDeletesTz" => push(
            table,
            column.unwrap_or_else(|| "deleted_at".into()),
            "timestamp",
            true,
            false,
        ),
        "rememberToken" => push(table, "remember_token".into(), "rememberToken", true, false),
        "morphs" | "nullableMorphs" | "uuidMorphs" | "ulidMorphs" => {
            if let Some(col) = column {
                let id_kind = if name.starts_with("uuid") {
                    "uuid"
                } else if name.starts_with("ulid") {
                    "ulid"
                } else {
                    "bigInteger"
                };
                let nullable = name.starts_with("nullable");
                push(table, format!("{col}_type"), "string", nullable, false);
                push(table, format!("{col}_id"), id_kind, nullable, false);
            }
        }
        "foreignIdFor" => {
            let model = match first.args.first() {
                Some(Arg::ClassConst(class)) => snake(class),
                _ => "model".to_owned(),
            };
            let col = first
                .args
                .get(1)
                .and_then(Arg::as_str)
                .map(str::to_owned)
                .unwrap_or(format!("{model}_id"));
            push(table, col, "foreignId", nullable, has_default);
        }
        "primary" => table.primary = first.args.first().map(Arg::strings).unwrap_or_default(),
        "dropColumn" | "dropColumns" => {
            let cols: Vec<String> = first.args.iter().flat_map(Arg::strings).collect();
            table.columns.retain(|c| !cols.contains(&c.name));
        }
        "dropTimestamps" => table
            .columns
            .retain(|c| c.name != "created_at" && c.name != "updated_at"),
        "dropSoftDeletes" => table.columns.retain(|c| c.name != "deleted_at"),
        "renameColumn" => {
            if let (Some(from), Some(to)) = (column, first.args.get(1).and_then(Arg::as_str)) {
                for c in &mut table.columns {
                    if c.name == from {
                        c.name = to.to_owned();
                    }
                }
            }
        }
        _ if COLUMN_TYPES.contains(&name) => {
            if let Some(col) = column {
                let kind = name.trim_start_matches("unsigned");
                let kind = if kind.is_empty() { name } else { kind };
                let kind = if name.starts_with("unsigned") {
                    lower_first(kind)
                } else {
                    name.to_owned()
                };
                push(table, col, &kind, nullable, has_default);
            }
        }
        _ => {}
    }
}

fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_lowercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOG: &str = r#"<?php
return new class extends Migration {
    public function up(): void
    {
        Schema::create('posts', function (Blueprint $table) {
            $table->id();
            $table->foreignId('user_id')->constrained()->cascadeOnDelete();
            $table->foreignId('category_id')->nullable()->constrained('categories')->nullOnDelete();
            $table->string('title', 120);
            $table->enum('status', ['draft', 'published'])->default('draft');
            $table->unsignedInteger('views')->default(0);
            $table->timestamps();
            $table->index(['status', 'created_at']);
            $table->foreign('editor_id')->references('id')->on('users')->onDelete('cascade');
        });
        Schema::table('posts', function (Blueprint $table) {
            $table->string('excerpt')->nullable()->after('title');
        });
        DB::table('posts')->insert(['title' => 'x']);
    }
};"#;

    #[test]
    fn translates_blueprint_calls() {
        let ops = parse(BLOG);
        assert_eq!(ops.len(), 3);
        let migration = Migration {
            name: "x".into(),
            ops,
        };
        let (code, notes) = to_rust(&migration);
        assert!(
            code.contains("table.foreign_id(\"user_id\").constrained().cascade_on_delete();"),
            "{code}"
        );
        assert!(code.contains("table.foreign_id(\"category_id\").nullable().references(\"categories\").null_on_delete();"), "{code}");
        assert!(
            code.contains("table.string(\"title\").length(120);"),
            "{code}"
        );
        assert!(
            code.contains(
                "table.enumeration(\"status\", [\"draft\", \"published\"]).default(\"draft\");"
            ),
            "{code}"
        );
        assert!(
            code.contains("table.integer(\"views\").unsigned().default(0);"),
            "{code}"
        );
        assert!(
            code.contains("table.index([\"status\", \"created_at\"]);"),
            "{code}"
        );
        assert!(code.contains("table.foreign([\"editor_id\"]).references(\"users\", [\"id\"]).cascade_on_delete();"), "{code}");
        assert!(code.contains(".alter(\"posts\""), "{code}");
        assert_eq!(notes.len(), 1);

        let tables = replay(&[migration]);
        let posts = &tables["posts"];
        assert!(posts.column("excerpt").unwrap().nullable);
        assert!(posts.column("category_id").unwrap().nullable);
        assert!(posts.column("status").unwrap().has_default);
        assert_eq!(posts.column("views").unwrap().kind, "integer");
        assert_eq!(
            posts.column("status").unwrap().values,
            vec!["draft", "published"]
        );
        assert!(posts.column("created_at").unwrap().nullable);
    }
}
