//! `port`: hand one pending route at a time to an AI agent, then build and gate it, feeding the
//! failures back until the route behaves like the PHP original or the rounds run out.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::gate;
use crate::probe::Probe;
use crate::record::{Recording, Workspace};
use crate::state::{State, Status, Unit};

pub struct Options {
    pub agent: String,
    pub rounds: u32,
    pub unit: Option<String>,
    pub all: bool,
    pub dry_run: bool,
}

pub fn run(rust_app: &Path, options: &Options) -> Result<()> {
    let workspace = Workspace::new(rust_app)?;
    let probe: Probe = serde_json::from_str(
        &std::fs::read_to_string(workspace.probe()).context("run `lararust record` first")?,
    )?;
    let recordings = workspace.load_recordings()?;
    let state = State::load(rust_app)?;
    let native = gate::native_units(rust_app, &state);
    let targets: Vec<Unit> = match &options.unit {
        Some(key) => vec![
            state
                .units
                .iter()
                .find(|u| &u.key == key || &u.handler == key)
                .cloned()
                .with_context(|| format!("no unit `{key}`; see `lararust status`"))?,
        ],
        None => {
            let pending = state.units.iter().filter(|u| {
                u.status != Status::Passing && !native.get(&u.key).copied().unwrap_or(false)
            });
            if options.all {
                pending.cloned().collect()
            } else {
                pending.take(1).cloned().collect()
            }
        }
    };
    if targets.is_empty() {
        println!("Nothing to port: every route is native and passing.");
        return Ok(());
    }
    let mut summary = Vec::new();
    for unit in &targets {
        let passed = port_unit(rust_app, &workspace, &probe, &recordings, unit, options)?;
        summary.push((unit.key.clone(), passed));
        if options.dry_run {
            return Ok(());
        }
    }
    println!("\nPort summary:");
    for (key, passed) in &summary {
        println!("  {} {key}", if *passed { "PASS" } else { "FAIL" });
    }
    if summary.iter().any(|(_, passed)| !passed) {
        bail!("some routes still differ from the PHP app");
    }
    Ok(())
}

fn port_unit(
    rust_app: &Path,
    workspace: &Workspace,
    probe: &Probe,
    recordings: &[Recording],
    unit: &Unit,
    options: &Options,
) -> Result<bool> {
    let mut feedback: Option<String> = None;
    for round in 1..=options.rounds {
        let state = State::load(rust_app)?;
        let prompt = prompt(
            rust_app,
            &state,
            probe,
            recordings,
            unit,
            feedback.as_deref(),
        );
        let file = workspace
            .dir
            .join(format!("prompt-{}.md", slug(&unit.handler)));
        std::fs::write(&file, &prompt)?;
        if options.dry_run {
            println!("{prompt}");
            return Ok(false);
        }
        println!(
            "==> {} — round {round}/{}: running the agent",
            unit.key, options.rounds
        );
        invoke(&options.agent, rust_app, &file, &prompt)?;

        let output = gate::build(rust_app)?;
        if !output.status.success() {
            let errors = String::from_utf8_lossy(&output.stderr).into_owned();
            println!("    cargo build failed");
            feedback = Some(format!(
                "`cargo build` failed after your change. Fix these errors:\n\n```\n{}\n```",
                tail(&errors, 12000)
            ));
            continue;
        }
        let code = std::fs::read_to_string(rust_app.join(&unit.file)).unwrap_or_default();
        let function = unit.handler.rsplit("::").next().unwrap_or_default();
        if gate::is_pending(&code, function) {
            println!("    the handler is still the forwarding stub");
            feedback = Some(format!(
                "`{}` in `{}` still contains the `{}` stub. Replace its body with a real implementation.",
                function,
                unit.file,
                crate::codegen::PENDING
            ));
            continue;
        }
        let report = gate::run(rust_app, None)?;
        let failures: Vec<&gate::CaseResult> = report.failures().collect();
        if failures.is_empty() {
            println!("    gate passed ({} recordings)", report.results.len());
            return Ok(true);
        }
        let mine = failures.iter().filter(|f| f.unit == unit.key).count();
        println!(
            "    gate: {} failing ({} for this route, {} elsewhere)",
            failures.len(),
            mine,
            failures.len() - mine
        );
        let mut text = String::from(
            "The behavioral gate failed. Make the Rust app answer exactly like the PHP app:\n",
        );
        for failure in failures {
            let _ = writeln!(text, "\n### {} ({})", failure.name, failure.unit);
            for difference in &failure.differences {
                let _ = writeln!(text, "- {difference}");
            }
            if let Some(actual) = &failure.actual {
                let _ = writeln!(
                    text,
                    "\nThe Rust app answered:\n```json\n{}\n```",
                    tail(
                        &serde_json::to_string_pretty(actual).unwrap_or_default(),
                        3000
                    )
                );
            }
        }
        feedback = Some(text);
    }
    Ok(false)
}

fn invoke(agent: &str, rust_app: &Path, file: &Path, prompt: &str) -> Result<()> {
    let mut words = shell_words::split(agent).context("parsing --agent")?;
    if words.is_empty() {
        bail!("--agent is empty");
    }
    let file_text = file.display().to_string();
    let mut substituted = false;
    for word in &mut words {
        if word.contains("{prompt_file}") {
            *word = word.replace("{prompt_file}", &file_text);
            substituted = true;
        }
        if word.contains("{prompt}") {
            *word = word.replace("{prompt}", prompt);
            substituted = true;
        }
    }
    if !substituted {
        words.push(prompt.to_owned());
    }
    let status = Command::new(&words[0])
        .args(&words[1..])
        .current_dir(rust_app)
        .env("LARARUST_PROMPT_FILE", file)
        .status()
        .with_context(|| format!("running the agent `{}`", words[0]))?;
    if !status.success() {
        println!("    the agent exited with {status}");
    }
    Ok(())
}

pub fn prompt(
    rust_app: &Path,
    state: &State,
    probe: &Probe,
    recordings: &[Recording],
    unit: &Unit,
    feedback: Option<&str>,
) -> String {
    let function = unit.handler.rsplit("::").next().unwrap_or_default();
    let mut p = String::new();
    let _ = writeln!(
        p,
        "# Port `{}` from Laravel PHP to Laravel for Rust\n",
        unit.key
    );
    let _ = writeln!(
        p,
        "You are porting a Laravel PHP application to Laravel for Rust (the `laravel-rust` crate), one route at a time. \
         The Rust app is in the current directory. Routes that aren't ported yet are forwarded to the PHP app, \
         so the Rust app must behave exactly like the PHP one: same status, same JSON (keys, values, nulls, number types), same database writes.\n"
    );
    let _ = writeln!(p, "## Your task\n");
    let _ = writeln!(
        p,
        "Implement `pub async fn {function}` in `{}`. It currently forwards to PHP and is marked `{}`; replace the whole body and \
         remove that marker. The route is already registered as `{} {}` in `src/routes/` — change its handler signature freely \
         (use extractors such as model binding, `Valid<T>`, `Query<T>`, `Authenticated<User>`), but keep the function name and module.",
        unit.file,
        crate::codegen::PENDING,
        unit.methods.join("|"),
        unit.rust_path
    );
    let _ = writeln!(
        p,
        "\nYou may edit `src/models/`, `src/http/inputs.rs`, and add helpers, but don't touch other routes' handlers. \
         Run `cargo build` before you finish. Don't run the app; lararust gates it after you exit.\n"
    );
    if !state.rules.is_empty() {
        let _ = writeln!(p, "## Project rules (from earlier corrections)\n");
        for rule in &state.rules {
            let _ = writeln!(p, "- {rule}");
        }
        p.push('\n');
    }
    let _ = writeln!(p, "## The PHP original\n");
    if let Some(route) = probe.app_routes().find(|r| r.key() == unit.key) {
        if let Some(source) = &route.source {
            let _ = writeln!(
                p,
                "`{}` lines {}-{}:\n\n```php\n{}\n```\n",
                relative(&source.file, &state.php_app),
                source.start,
                source.end,
                source.code.trim_end()
            );
        }
        if !route.middleware.is_empty() {
            let _ = writeln!(p, "Middleware: {}\n", route.middleware.join(", "));
        }
        for param in &route.params {
            for class in &param.types {
                if let Some(request) = probe.form_request(class)
                    && let Some(source) = &request.source
                {
                    let _ = writeln!(
                        p,
                        "FormRequest `{}` (already translated in `src/http/inputs.rs`):\n\n```php\n{}\n```\n",
                        request.short,
                        source.code.trim_end()
                    );
                }
                if let Some(model) = probe.model(class) {
                    let _ = writeln!(
                        p,
                        "Bound model `{}` → `src/models/{}.rs`.\n",
                        model.short,
                        crate::naming::snake(&model.short)
                    );
                }
            }
        }
    }
    let models: Vec<String> = probe
        .models
        .iter()
        .map(|m| format!("`{}` (table `{}`)", m.short, m.table))
        .collect();
    if !models.is_empty() {
        let _ = writeln!(
            p,
            "Models available in `crate::models`: {}.\n",
            models.join(", ")
        );
    }
    let _ = writeln!(
        p,
        "## Current Rust handler file `{}`\n\n```rust\n{}\n```\n",
        unit.file,
        std::fs::read_to_string(rust_app.join(&unit.file))
            .unwrap_or_default()
            .trim_end()
    );
    let _ = writeln!(
        p,
        "## Recorded behavior of the PHP app (the gate replays these against a freshly seeded database)\n"
    );
    for recording in recordings.iter().filter(|r| r.case.unit == unit.key) {
        let request = &recording.case.request;
        let _ = writeln!(
            p,
            "### {}\n\nRequest: `{} {}`",
            recording.case.name, request.method, request.path
        );
        if let Some(body) = &request.body {
            let _ = writeln!(p, " with body `{body}`");
        }
        let _ = writeln!(
            p,
            "\nExpected response:\n```json\n{}\n```\n",
            tail(
                &serde_json::to_string_pretty(&recording.expected).unwrap_or_default(),
                4000
            )
        );
    }
    let _ = writeln!(
        p,
        "Timestamps are compared loosely (any `YYYY-MM-DD HH:MM:SS`-like value matches), everything else exactly.\n"
    );
    let _ = writeln!(p, "## Laravel for Rust documentation\n");
    match docs_dir(rust_app) {
        Some(dir) => {
            let _ = writeln!(
                p,
                "Read the installed framework docs before writing code; never guess APIs from Laravel PHP. They are in `{}`. \
                 Start with handlers.md, routing.md, requests.md, responses.md, validation.md, models.md, queries.md, \
                 model-relationships.md, pagination.md and errors.md. The app's own guidance is in `AGENTS.md` and `.agents/skills/`.\n",
                dir.display()
            );
        }
        None => {
            let _ = writeln!(
                p,
                "Find the docs in the `laravel-rust` crate's `docs/` folder under `~/.cargo/registry/src/`. The app's own guidance is in `AGENTS.md`.\n"
            );
        }
    }
    if let Some(feedback) = feedback {
        let _ = writeln!(p, "## Result of your previous attempt\n\n{feedback}\n");
    }
    p
}

fn docs_dir(rust_app: &Path) -> Option<PathBuf> {
    let lock = std::fs::read_to_string(rust_app.join("Cargo.lock")).ok();
    let version = lock.and_then(|lock| {
        let re = regex::Regex::new(r#"name = "laravel-rust"\nversion = "([^"]+)""#).ok()?;
        re.captures(&lock).map(|c| c[1].to_owned())
    });
    let home = PathBuf::from(std::env::var("HOME").ok()?);
    let registry = std::fs::read_dir(home.join(".cargo/registry/src")).ok()?;
    let mut found = None;
    for index in registry.flatten() {
        for entry in std::fs::read_dir(index.path()).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let matches = match &version {
                Some(v) => name == format!("laravel-rust-{v}"),
                None => name.starts_with("laravel-rust-0"),
            };
            if matches && entry.path().join("docs").exists() {
                found = Some(entry.path().join("docs"));
            }
        }
    }
    found
}

fn relative(file: &str, base: &Path) -> String {
    Path::new(file)
        .strip_prefix(base)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| file.to_owned())
}

fn slug(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect()
}

fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}
