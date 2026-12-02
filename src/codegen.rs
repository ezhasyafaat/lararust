//! `scaffold`: a Laravel for Rust app generated from a Laravel PHP one, with every route pending
//! behind the front door until it is ported.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::migrations::{self, TableDef};
use crate::models_gen;
use crate::naming::{class_basename, ident, rust_string, snake};
use crate::probe::{Probe, Route};
use crate::rules;
use crate::state::{State, Status, Unit};

pub const FRONT_DOOR: &str = include_str!("../assets/front_door.rs");
pub const PENDING: &str = "// lararust: pending";

pub struct Report {
    pub files: Vec<String>,
    pub notes: Vec<String>,
}

pub fn scaffold(php_app: &Path, rust_app: &Path, skeleton: &Path, probe: &Probe) -> Result<Report> {
    if rust_app.join("Cargo.toml").exists() {
        bail!("{} already holds a Cargo project", rust_app.display());
    }
    copy_dir(skeleton, rust_app)?;
    let mut report = Report {
        files: Vec::new(),
        notes: Vec::new(),
    };
    patch_project(php_app, rust_app)?;

    let migrations = migrations::load_all(php_app)?;
    let tables = migrations::replay(&migrations);
    for migration in migrations.iter().filter(|m| !m.is_framework_default()) {
        let (code, notes) = migrations::to_rust(migration);
        let file = format!("database/migrations/{}.rs", migration.name);
        write(rust_app, &file, &code, &mut report)?;
        report
            .notes
            .extend(notes.into_iter().map(|n| format!("{file}: {n}")));
    }

    let mut model_mods = Vec::new();
    for model in &probe.models {
        if model.authenticatable && model.short == "User" {
            report.notes.push("User: kept the skeleton's User model; port extra columns and relationships by hand".into());
            continue;
        }
        let generated = models_gen::generate(model, probe, &tables);
        write(rust_app, &generated.file, &generated.code, &mut report)?;
        report.notes.extend(generated.notes);
        model_mods.push(models_gen::module_name(model));
    }
    let mut mods = String::from("mod user;\n");
    for m in &model_mods {
        let _ = writeln!(mods, "mod {m};");
    }
    let _ = writeln!(mods, "\npub use user::{{User, UserFactory}};");
    for (m, model) in model_mods.iter().zip(
        probe
            .models
            .iter()
            .filter(|m| !(m.authenticatable && m.short == "User")),
    ) {
        let _ = writeln!(mods, "pub use {m}::{};", model.short);
    }
    write(rust_app, "src/models/mod.rs", &mods, &mut report)?;

    let inputs = inputs(probe, &tables, &mut report.notes);
    write(rust_app, "src/http/inputs.rs", &inputs, &mut report)?;
    write(rust_app, "src/http/front_door.rs", FRONT_DOOR, &mut report)?;
    write(
        rust_app,
        "src/http/mod.rs",
        "pub mod front_door;\npub mod handlers;\npub mod inputs;\npub mod middleware;\n",
        &mut report,
    )?;

    let units = units(probe);
    let mut handler_files: BTreeMap<String, Vec<&Unit>> = BTreeMap::new();
    for unit in &units {
        handler_files
            .entry(unit.file.clone())
            .or_default()
            .push(unit);
    }
    let mut handler_mods = vec!["welcome".to_owned()];
    for (file, units) in &handler_files {
        let mut code = String::from("use laravel::prelude::*;\n");
        let mut seen = Vec::new();
        for unit in units {
            let function = unit.handler.rsplit("::").next().unwrap_or_default();
            if seen.contains(&function) {
                continue;
            }
            seen.push(function);
            code.push('\n');
            code.push_str(&pending_handler(function, unit.php_source.as_deref()));
        }
        write(rust_app, file, &code, &mut report)?;
        let module = Path::new(file)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !handler_mods.contains(&module) {
            handler_mods.push(module);
        }
    }
    handler_mods.sort();
    let handlers_mod: String = handler_mods
        .iter()
        .map(|m| format!("pub mod {m};\n"))
        .collect();
    write(
        rust_app,
        "src/http/handlers/mod.rs",
        &handlers_mod,
        &mut report,
    )?;
    write(
        rust_app,
        "src/routes/api.rs",
        &routes(&units, true),
        &mut report,
    )?;
    write(
        rust_app,
        "src/routes/web.rs",
        &routes(&units, false),
        &mut report,
    )?;

    for route in probe.app_routes() {
        if route.uri.contains('?') {
            report.notes.push(format!(
                "{}: optional route parameters need two Rust routes",
                route.key()
            ));
        }
        if route.domain.is_some() {
            report.notes.push(format!(
                "{}: domain routing needs porting by hand",
                route.key()
            ));
        }
    }
    for (kind, classes) in [
        ("job", &probe.jobs),
        ("mail", &probe.mails),
        ("notification", &probe.notifications),
        ("event", &probe.events),
        ("listener", &probe.listeners),
        ("policy", &probe.policies),
        ("command", &probe.commands),
    ] {
        for class in classes {
            report.notes.push(format!(
                "{kind} {}: port with the agent (`lararust port`) or by hand",
                class.short
            ));
        }
    }

    let state = State {
        php_app: php_app.canonicalize()?,
        units,
        rules: Vec::new(),
        ignore: crate::state::Ignore::defaults(),
    };
    state.save(rust_app)?;
    report.files.push(crate::state::FILE.to_owned());
    Ok(report)
}

fn write(root: &Path, file: &str, code: &str, report: &mut Report) -> Result<()> {
    let path = root.join(file);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, code).with_context(|| format!("writing {}", path.display()))?;
    report.files.push(file.to_owned());
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    for entry in walkdir::WalkDir::new(from).into_iter().filter_entry(|e| {
        let name = e.file_name().to_string_lossy();
        !(e.depth() > 0
            && matches!(
                name.as_ref(),
                ".git" | "target" | "node_modules" | "vendor" | ".env"
            ))
    }) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(from)?;
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn patch_project(php_app: &Path, rust_app: &Path) -> Result<()> {
    let cargo = rust_app.join("Cargo.toml");
    let mut text = std::fs::read_to_string(&cargo)?;
    let name = php_app
        .canonicalize()?
        .file_name()
        .map(|n| snake(&n.to_string_lossy()).replace('_', "-"))
        .unwrap_or_else(|| "app".into());
    text = regex::Regex::new(r#"(?m)^name = ".*"$"#)?
        .replacen(&text, 1, format!("name = \"{name}\""))
        .into_owned();
    if !text.contains("database-sqlite") {
        text = text.replacen(
            "\"database-postgres\"",
            "\"database-postgres\", \"database-sqlite\"",
            1,
        );
    }
    std::fs::write(&cargo, text)?;

    let database = rust_app.join("src/config/database.rs");
    if database.exists() {
        let text = std::fs::read_to_string(&database)?;
        let text = regex::Regex::new(r#"ConnectionConfig::new\("postgres[^"]*"\)"#)?
            .replace(
                &text,
                "ConnectionConfig::new(\"sqlite://storage/app/database.sqlite?mode=rwc\")",
            )
            .replace("\"postgres\",", "\"sqlite\",");
        std::fs::write(&database, text)?;
    }

    let example = rust_app.join(".env.example");
    let mut env = std::fs::read_to_string(&example).unwrap_or_default();
    let set = |env: &mut String, key: &str, value: &str| {
        let re = regex::Regex::new(&format!(r"(?m)^{key}=.*$")).expect("valid regex");
        if re.is_match(env) {
            *env = re.replace(env, format!("{key}={value}")).into_owned();
        } else {
            env.push_str(&format!("\n{key}={value}\n"));
        }
    };
    set(&mut env, "DB_CONNECTION", "sqlite");
    set(
        &mut env,
        "DATABASE_URL",
        "sqlite://storage/app/database.sqlite?mode=rwc",
    );
    set(&mut env, "LARAVEL_PHP_URL", "http://127.0.0.1:8001");
    if !regex::Regex::new(r"(?m)^APP_KEY=\S+")?.is_match(&env) {
        set(&mut env, "APP_KEY", &app_key()?);
    }
    std::fs::write(&example, &env)?;
    std::fs::write(rust_app.join(".env"), &env)?;
    std::fs::create_dir_all(rust_app.join("storage/app"))?;
    for test in ["tests/welcome.rs", "tests/api.rs"] {
        let _ = std::fs::remove_file(rust_app.join(test));
    }
    Ok(())
}

fn app_key() -> Result<String> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
    Ok(format!(
        "base64:{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// One unit per application route, each with its handler file and function.
pub fn units(probe: &Probe) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut closures = 0;
    for route in probe.app_routes() {
        if route.action == "other" && route.source.is_none() {
            continue;
        }
        let (file, function) = match (route.controller.as_deref(), route.method.as_deref()) {
            (Some(controller), Some(method)) => {
                let resource = snake(class_basename(controller).trim_end_matches("Controller"));
                let resource = if resource.is_empty() {
                    "home".to_owned()
                } else {
                    crate::naming::plural(&resource)
                };
                let function = if method == "__invoke" {
                    "show".to_owned()
                } else {
                    ident(method)
                };
                (format!("src/http/handlers/{resource}.rs"), function)
            }
            _ => {
                closures += 1;
                let path: Vec<&str> = route
                    .uri
                    .split('/')
                    .filter(|s| !s.is_empty() && !s.starts_with('{') && *s != "api")
                    .collect();
                let base = if path.is_empty() {
                    "home".to_owned()
                } else {
                    snake(&path.join("_"))
                };
                let verb = route
                    .verbs()
                    .first()
                    .map(|v| v.to_lowercase())
                    .unwrap_or_default();
                let _ = closures;
                (
                    "src/http/handlers/closures.rs".to_owned(),
                    ident(&format!("{verb}_{base}")),
                )
            }
        };
        let module = Path::new(&file)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        units.push(Unit {
            key: route.key(),
            methods: route.verbs().iter().map(|s| s.to_string()).collect(),
            uri: route.uri.clone(),
            rust_path: rust_path(route),
            handler: format!("{module}::{function}"),
            file,
            php_source: route
                .source
                .as_ref()
                .map(|s| format!("{}:{}-{}", s.file, s.start, s.end)),
            status: Status::Pending,
        });
    }
    units
}

fn rust_path(route: &Route) -> String {
    let uri = route.uri.trim_start_matches('/');
    let uri = if route.is_api() {
        uri.strip_prefix("api").unwrap_or(uri)
    } else {
        uri
    };
    let uri = uri.replace('?', "");
    format!("/{}", uri.trim_start_matches('/'))
}

fn pending_handler(function: &str, php_source: Option<&str>) -> String {
    let source = php_source
        .map(|s| format!("// Ported from {s}\n"))
        .unwrap_or_default();
    format!(
        "{source}pub async fn {function}(request: Request) -> laravel::Result<Response> {{\n    {PENDING}\n    crate::http::front_door::forward(request).await\n}}\n"
    )
}

fn routes(units: &[Unit], api: bool) -> String {
    let mut body = String::new();
    let mut imports = std::collections::BTreeSet::new();
    let mut needs_csrf = false;
    for unit in units {
        let is_api = unit.uri == "api" || unit.uri.starts_with("api/");
        if is_api != api {
            continue;
        }
        imports.insert(
            unit.handler
                .split("::")
                .next()
                .unwrap_or_default()
                .to_owned(),
        );
        for method in &unit.methods {
            let verb = method.to_lowercase();
            let verb = if verb == "any" {
                "any".to_owned()
            } else {
                verb
            };
            let line = format!(
                "    route.{verb}({}, {})",
                rust_string(&unit.rust_path),
                unit.handler
            );
            if !api && method != "GET" {
                needs_csrf = true;
                let _ = writeln!(
                    body,
                    "{line}\n        .without_middleware::<PreventRequestForgery>();"
                );
            } else {
                let _ = writeln!(body, "{line};");
            }
        }
    }
    let mut code = String::new();
    if !api {
        code.push_str("use laravel::http::middleware::PreventRequestForgery;\n");
    }
    code.push_str("use laravel::prelude::*;\n");
    if !imports.is_empty() {
        let list: Vec<String> = imports.into_iter().collect();
        let _ = writeln!(
            code,
            "\nuse crate::http::handlers::{{{}}};",
            list.join(", ")
        );
    }
    let _ = needs_csrf;
    let fallback = if api {
        "    route.fallback(crate::http::front_door::forward);\n".to_owned()
    } else {
        "    route\n        .fallback(crate::http::front_door::forward)\n        .without_middleware::<PreventRequestForgery>();\n".to_owned()
    };
    let _ = write!(
        code,
        "\npub fn routes(route: &mut Router) {{\n{body}\n{fallback}}}\n"
    );
    code
}

fn inputs(probe: &Probe, tables: &BTreeMap<String, TableDef>, notes: &mut Vec<String>) -> String {
    let mut code = String::from("#![allow(dead_code)]\n");
    let mut uses = std::collections::BTreeSet::new();
    let mut structs = String::new();
    for request in &probe.form_requests {
        let name = request.short.trim_end_matches("Request").to_owned();
        let model = guess_model(&name, probe);
        let types = model
            .map(|m| models_gen::field_types(m, tables))
            .unwrap_or_default();
        let fills = model.filter(|_| request.rules.keys().all(|field| types.contains_key(field)));
        let mut fields = String::new();
        for (field, rules) in &request.rules {
            if field.contains('.') || field.contains('*') {
                notes.push(format!(
                    "{}: nested field `{field}` needs a nested input struct",
                    request.short
                ));
                continue;
            }
            let column = types
                .get(field)
                .filter(|(t, _)| !t.contains("PasswordHash"))
                .map(|(t, n)| (t.as_str(), *n));
            let translated = rules::field(field, rules, probe, column);
            for note in &translated.notes {
                notes.push(format!("{}: {note}", request.short));
            }
            for attr in &translated.attrs {
                for model in probe
                    .models
                    .iter()
                    .filter(|m| attr.contains(&format!("({}::", m.short)))
                {
                    uses.insert(model.short.clone());
                }
            }
            if !translated.attrs.is_empty() {
                let _ = writeln!(fields, "    #[validate({})]", translated.attrs.join(", "));
            }
            if translated.rust_name.trim_start_matches("r#") != field {
                let _ = writeln!(fields, "    #[serde(rename = {})]", rust_string(field));
            }
            let _ = writeln!(
                fields,
                "    pub {}: {},",
                translated.rust_name,
                translated
                    .ty
                    .replace("Sometimes<", "laravel::validation::Sometimes<")
            );
        }
        let authorize = request.authorize.as_deref().unwrap_or("return true;");
        let authorization = if authorize.contains("return true") {
            "anyone"
        } else if authorize.contains("auth()") || authorize.contains("user()") {
            "authenticated"
        } else {
            "anyone"
        };
        if authorization == "anyone" && !authorize.contains("return true") {
            notes.push(format!(
                "{}: authorize() needs porting into ValidatesRequest",
                request.short
            ));
        }
        let input = match fills {
            Some(model) => {
                uses.insert(model.short.clone());
                format!("#[laravel::input(fills = {})]", model.short)
            }
            None => "#[laravel::input]".to_owned(),
        };
        let _ = write!(
            structs,
            "\n/// Ported from {}.\n{input}\n#[validate({authorization})]\npub struct {name} {{\n{fields}}}\n",
            request.class
        );
    }
    if !uses.is_empty() {
        let _ = writeln!(
            code,
            "\nuse crate::models::{{{}}};",
            uses.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    code.push_str(&structs);
    code
}

fn guess_model<'a>(input: &str, probe: &'a Probe) -> Option<&'a crate::probe::Model> {
    let mut best: Option<&crate::probe::Model> = None;
    for model in &probe.models {
        if input.ends_with(&model.short) && best.is_none_or(|b| model.short.len() > b.short.len()) {
            best = Some(model);
        }
    }
    best
}

pub fn default_skeleton() -> PathBuf {
    std::env::var("LARARUST_SKELETON")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_default();
            PathBuf::from(home).join(".cache/lararust/skeleton")
        })
}
