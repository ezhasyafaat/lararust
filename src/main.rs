//! lararust: port a Laravel PHP app to Laravel for Rust, route by route, checked against the
//! original's recorded behavior.

mod analyze;
mod cases;
mod codegen;
mod db;
mod gate;
mod migrations;
mod models_gen;
mod naming;
mod php;
mod port;
mod probe;
mod record;
mod rules;
mod state;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use crate::probe::Probe;
use crate::record::{Recording, Workspace};
use crate::state::{State, Status};

#[derive(Parser)]
#[command(
    version,
    about = "Port a Laravel PHP app to Laravel for Rust, checked against the original's recorded behavior."
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Inspect a Laravel PHP app and write a port plan (PLAN.md and plan.json).
    Analyze {
        php_app: PathBuf,
        #[arg(long, default_value = "lararust-plan")]
        out: PathBuf,
    },
    /// Generate a Laravel for Rust app: migrations, models, inputs, routes, and forwarding handler stubs.
    Scaffold {
        php_app: PathBuf,
        rust_app: PathBuf,
        /// A laravel/rust skeleton checkout (cloned from GitHub when omitted).
        #[arg(long)]
        skeleton: Option<PathBuf>,
    },
    /// Run the PHP app on a freshly seeded SQLite database and record how it answers each request.
    Record {
        rust_app: PathBuf,
        /// Extra requests as JSON: [{"name", "method", "path", "headers", "body"}].
        #[arg(long)]
        cases: Option<PathBuf>,
    },
    /// Replay the recordings against the Rust app (which forwards unported routes to PHP) and compare.
    Gate {
        rust_app: PathBuf,
        /// Only this route (`GET api/posts/{post}`) or handler (`posts::show`).
        #[arg(long)]
        unit: Option<String>,
        #[arg(long, short)]
        verbose: bool,
    },
    /// Port pending routes with an AI agent, looping until the gate passes.
    Port {
        rust_app: PathBuf,
        /// The route or handler to port; the next pending one when omitted.
        #[arg(long)]
        unit: Option<String>,
        /// Port every pending route.
        #[arg(long)]
        all: bool,
        /// The agent command; the prompt is appended as its last argument unless it contains {prompt} or {prompt_file}.
        #[arg(long, default_value = "claude -p --dangerously-skip-permissions")]
        agent: String,
        #[arg(long, default_value_t = 5)]
        rounds: u32,
        /// Print the prompt instead of running the agent.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show each route and whether it is pending, ported, or passing.
    Status { rust_app: PathBuf },
    /// Add a rule every future agent prompt includes, or list them.
    Rules {
        rust_app: PathBuf,
        rule: Option<String>,
    },
    /// Stop the gate comparing a response value (a JSON path such as `$.message`), or list those paths.
    Ignore {
        rust_app: PathBuf,
        path: Option<String>,
        /// Only for responses with this status.
        #[arg(long)]
        status: Option<u16>,
    },
    /// Serve the Rust app in front of the PHP app: ported routes run in Rust, the rest go to PHP.
    Serve {
        rust_app: PathBuf,
        #[arg(long, default_value_t = 8000)]
        port: u16,
        /// The PHP app's URL; started on a free port with the recorded database when omitted.
        #[arg(long)]
        php_url: Option<String>,
    },
    /// Check that PHP, Composer, and Cargo are available.
    Doctor,
}

fn main() {
    if let Err(error) = run(Cli::parse()) {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Cmd::Analyze { php_app, out } => {
            let php_app = existing(&php_app)?;
            let probe = Probe::run(
                &php_app,
                &std::env::temp_dir()
                    .join(format!("lararust-analyze-{}.sqlite", std::process::id())),
            )?;
            let plan = analyze::plan(&php_app, &probe)?;
            std::fs::create_dir_all(&out)?;
            std::fs::write(out.join("plan.json"), serde_json::to_string_pretty(&plan)?)?;
            std::fs::write(
                out.join("probe.json"),
                serde_json::to_string_pretty(&probe)?,
            )?;
            let md = analyze::markdown(&plan, &php_app);
            std::fs::write(out.join("PLAN.md"), &md)?;
            print!("{md}");
            println!(
                "\nWrote {}/PLAN.md, plan.json and probe.json",
                out.display()
            );
        }
        Cmd::Scaffold {
            php_app,
            rust_app,
            skeleton,
        } => {
            let php_app = existing(&php_app)?;
            let skeleton = match skeleton {
                Some(path) => existing(&path)?,
                None => fetch_skeleton()?,
            };
            let probe = Probe::run(
                &php_app,
                &std::env::temp_dir()
                    .join(format!("lararust-scaffold-{}.sqlite", std::process::id())),
            )?;
            let report = codegen::scaffold(&php_app, &rust_app, &skeleton, &probe)?;
            println!(
                "Generated {} files in {}",
                report.files.len(),
                rust_app.display()
            );
            if !report.notes.is_empty() {
                println!("\nNeeds attention:");
                for note in &report.notes {
                    println!("  - {note}");
                }
            }
            println!(
                "\nNext: lararust record {0} && lararust gate {0}",
                rust_app.display()
            );
        }
        Cmd::Record { rust_app, cases } => record(&rust_app, cases.as_deref())?,
        Cmd::Gate {
            rust_app,
            unit,
            verbose,
        } => {
            let report = gate::run(&rust_app, unit.as_deref())?;
            for result in &report.results {
                let mark = if result.passed { "PASS" } else { "FAIL" };
                let via = if result.native { "rust" } else { "php " };
                println!("{mark} [{via}] {}", result.name);
                if !result.passed || verbose {
                    for difference in &result.differences {
                        println!("       {difference}");
                    }
                }
            }
            let failed = report.failures().count();
            let native = report.results.iter().filter(|r| r.native).count();
            println!(
                "\n{} of {} recordings match ({} handled natively by Rust, {} forwarded to PHP)",
                report.results.len() - failed,
                report.results.len(),
                native,
                report.results.len() - native
            );
            if failed > 0 {
                bail!("{failed} recordings differ");
            }
        }
        Cmd::Port {
            rust_app,
            unit,
            all,
            agent,
            rounds,
            dry_run,
        } => {
            port::run(
                &rust_app,
                &port::Options {
                    agent,
                    rounds,
                    unit,
                    all,
                    dry_run,
                },
            )?;
        }
        Cmd::Status { rust_app } => {
            let state = State::load(&rust_app)?;
            let native = gate::native_units(&rust_app, &state);
            for unit in &state.units {
                let status = match (unit.status, native.get(&unit.key).copied().unwrap_or(false)) {
                    (Status::Passing, _) => "passing",
                    (_, true) => "ported (not gated)",
                    _ => "pending (forwarded to PHP)",
                };
                println!("{status:<28} {:<40} {}", unit.key, unit.handler);
            }
            let passing = state
                .units
                .iter()
                .filter(|u| u.status == Status::Passing)
                .count();
            println!(
                "\n{passing}/{} routes ported and passing",
                state.units.len()
            );
        }
        Cmd::Rules { rust_app, rule } => {
            let mut state = State::load(&rust_app)?;
            if let Some(rule) = rule {
                state.rules.push(rule);
                state.save(&rust_app)?;
            }
            for (i, rule) in state.rules.iter().enumerate() {
                println!("{}. {rule}", i + 1);
            }
        }
        Cmd::Ignore {
            rust_app,
            path,
            status,
        } => {
            let mut state = State::load(&rust_app)?;
            if let Some(path) = path {
                state.ignore.push(state::Ignore { path, status });
                state.save(&rust_app)?;
            }
            for rule in &state.ignore {
                match rule.status {
                    Some(status) => println!("{} (status {status})", rule.path),
                    None => println!("{}", rule.path),
                }
            }
        }
        Cmd::Serve {
            rust_app,
            port,
            php_url,
        } => serve(&rust_app, port, php_url)?,
        Cmd::Doctor => doctor()?,
    }
    Ok(())
}

fn existing(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("{} doesn't exist", path.display()))
}

fn fetch_skeleton() -> Result<PathBuf> {
    let path = codegen::default_skeleton();
    if !path.join("Cargo.toml").exists() {
        println!("Cloning the laravel/rust skeleton into {}", path.display());
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let status = Command::new("git")
            .args(["clone", "--depth", "1", "https://github.com/laravel/rust"])
            .arg(&path)
            .status()?;
        if !status.success() {
            bail!("cloning laravel/rust failed; pass --skeleton");
        }
    }
    Ok(path)
}

fn record(rust_app: &Path, extra: Option<&Path>) -> Result<()> {
    let state = State::load(rust_app)?;
    let workspace = Workspace::new(rust_app)?;
    println!(
        "Migrating and seeding a fresh database for {}",
        state.php_app.display()
    );
    let probe = Probe::run(&state.php_app, &workspace.seed())?;
    std::fs::write(workspace.probe(), serde_json::to_string_pretty(&probe)?)?;
    let mut cases = cases::generate(&probe, &workspace.seed());
    let default_cases = state.php_app.join("lararust.cases.json");
    for file in extra
        .map(Path::to_owned)
        .into_iter()
        .chain(default_cases.exists().then_some(default_cases))
    {
        cases.extend(cases::from_file(&file, &probe)?);
    }
    let database = workspace.database();
    db::restore(&workspace.seed(), &database)?;
    let server = php::serve(&state.php_app, &database, php::free_port()?)?;
    let mut recordings = Vec::new();
    for case in cases {
        let expected = record::run(&server.url, &case.request, &workspace.seed(), &database)?;
        println!(
            "{} {:<40} {}",
            expected.status,
            case.name,
            if expected.db.is_empty() {
                String::new()
            } else {
                format!(
                    "(writes {})",
                    expected.db.keys().cloned().collect::<Vec<_>>().join(", ")
                )
            }
        );
        recordings.push(Recording { case, expected });
    }
    std::fs::write(
        workspace.recordings(),
        serde_json::to_string_pretty(&recordings)?,
    )?;
    println!(
        "\nRecorded {} requests in {}",
        recordings.len(),
        workspace.recordings().display()
    );
    Ok(())
}

fn serve(rust_app: &Path, port: u16, php_url: Option<String>) -> Result<()> {
    let state = State::load(rust_app)?;
    let workspace = Workspace::new(rust_app)?;
    let output = gate::build(rust_app)?;
    if !output.status.success() {
        bail!(
            "cargo build failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut _php = None;
    let php_url = match php_url {
        Some(url) => url,
        None => {
            if !workspace.database().exists() {
                db::restore(&workspace.seed(), &workspace.database())?;
            }
            let server = php::serve(&state.php_app, &workspace.database(), php::free_port()?)?;
            let url = server.url.clone();
            _php = Some(server);
            url
        }
    };
    println!("PHP app: {php_url}\nRust front door: http://127.0.0.1:{port} (Ctrl-C to stop)");
    let status = Command::new(gate::binary(rust_app)?)
        .current_dir(rust_app)
        .arg("serve")
        .env("SERVER_PORT", port.to_string())
        .env("DB_CONNECTION", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}?mode=rwc", workspace.database().display()),
        )
        .env("LARAVEL_PHP_URL", &php_url)
        .status()?;
    if !status.success() {
        bail!("the Rust app exited with {status}");
    }
    Ok(())
}

fn doctor() -> Result<()> {
    let mut ok = true;
    for (name, args) in [
        (php::php_binary(), vec!["-v"]),
        ("composer".into(), vec!["-V"]),
        ("cargo".into(), vec!["-V"]),
        ("git".into(), vec!["--version"]),
    ] {
        match Command::new(&name).args(&args).output() {
            Ok(output) if output.status.success() => {
                println!(
                    "ok   {name}: {}",
                    String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .next()
                        .unwrap_or_default()
                );
            }
            _ => {
                ok = false;
                println!("MISSING {name}");
            }
        }
    }
    if !ok {
        bail!("install the missing tools (PHP 8.2+ via https://php.new)");
    }
    Ok(())
}
