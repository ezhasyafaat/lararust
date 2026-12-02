//! Running the original PHP application: artisan, a fresh SQLite database, and a server.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

pub fn php_binary() -> String {
    std::env::var("LARARUST_PHP").unwrap_or_else(|_| "php".to_owned())
}

/// A `php` command in the app's folder, pointed at `database` and kept away from external services.
pub fn command(app: &Path, database: &Path) -> Command {
    let mut command = Command::new(php_binary());
    command.current_dir(app);
    for (key, value) in env(database) {
        command.env(key, value);
    }
    command
}

pub fn env(database: &Path) -> Vec<(&'static str, String)> {
    let database = std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf());
    vec![
        ("APP_ENV", "local".to_owned()),
        ("APP_DEBUG", "false".to_owned()),
        ("DB_CONNECTION", "sqlite".to_owned()),
        ("DB_DATABASE", database.display().to_string()),
        ("DB_URL", String::new()),
        ("CACHE_STORE", "array".to_owned()),
        ("SESSION_DRIVER", "array".to_owned()),
        ("QUEUE_CONNECTION", "sync".to_owned()),
        ("MAIL_MAILER", "array".to_owned()),
        ("BROADCAST_CONNECTION", "null".to_owned()),
        ("LOG_CHANNEL", "stderr".to_owned()),
        ("OCTANE_SERVER", String::new()),
    ]
}

pub fn artisan(app: &Path, database: &Path, args: &[&str]) -> Result<String> {
    let output = command(app, database)
        .arg("artisan")
        .args(args)
        .output()
        .context("running php artisan")?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        bail!(
            "php artisan {} failed:\n{}{}",
            args.join(" "),
            stdout,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(stdout)
}

/// Create `database` from scratch with the app's migrations, and seed it when `seed` is set.
pub fn fresh_database(app: &Path, database: &Path, seed: bool) -> Result<()> {
    if let Some(parent) = database.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(database);
    std::fs::write(database, b"")?;
    ensure_app_key(app)?;
    let mut args = vec!["migrate:fresh", "--force", "--no-interaction"];
    if seed && app.join("database/seeders/DatabaseSeeder.php").exists() {
        args.push("--seed");
    }
    artisan(app, database, &args)?;
    Ok(())
}

fn ensure_app_key(app: &Path) -> Result<()> {
    let env = app.join(".env");
    if !env.exists() {
        let example = app.join(".env.example");
        if example.exists() {
            std::fs::copy(&example, &env)?;
        } else {
            std::fs::write(&env, "APP_KEY=\n")?;
        }
    }
    let text = std::fs::read_to_string(&env)?;
    let has_key = text
        .lines()
        .any(|line| line.starts_with("APP_KEY=") && line.len() > "APP_KEY=".len());
    if !has_key {
        let status = Command::new(php_binary())
            .current_dir(app)
            .args(["artisan", "key:generate", "--force", "--no-interaction"])
            .stdout(Stdio::null())
            .status()?;
        if !status.success() {
            bail!("php artisan key:generate failed");
        }
    }
    Ok(())
}

/// A running server that is stopped when dropped.
pub struct Server {
    child: Child,
    pub url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    pub fn spawn(mut command: Command, port: u16) -> Result<Self> {
        let log = log_file(port)?;
        command
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .stdin(Stdio::null());
        let child = command.spawn().context("starting the server")?;
        let server = Server {
            child,
            url: format!("http://127.0.0.1:{port}"),
        };
        server.wait_until_ready(port)?;
        Ok(server)
    }

    fn wait_until_ready(&self, port: u16) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!(
            "the server on port {port} did not start; see {}",
            log_path(port).display()
        )
    }
}

pub fn log_path(port: u16) -> PathBuf {
    std::env::temp_dir().join(format!("lararust-server-{port}.log"))
}

fn log_file(port: u16) -> Result<std::fs::File> {
    Ok(std::fs::File::create(log_path(port))?)
}

/// Serve the PHP app with PHP's built-in server, which (unlike `artisan serve`) keeps our environment.
pub fn serve(app: &Path, database: &Path, port: u16) -> Result<Server> {
    let router =
        app.join("vendor/laravel/framework/src/Illuminate/Foundation/resources/server.php");
    let mut command = command(app, database);
    command
        .current_dir(app.join("public"))
        .env("PHP_CLI_SERVER_WORKERS", "4")
        .arg("-S")
        .arg(format!("127.0.0.1:{port}"))
        .arg(router);
    Server::spawn(command, port)
}

pub fn free_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}
