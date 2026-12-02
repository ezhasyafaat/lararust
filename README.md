<p align="center"><img src="docs/banner.gif" alt="lararust: migrate Laravel PHP to Laravel for Rust" width="100%"></p>

# Lararust

[![crates.io](https://img.shields.io/crates/v/lararust.svg)](https://crates.io/crates/lararust)

Migrate a **Laravel PHP** application to **[Laravel for Rust](https://github.com/laravel/rust)**, the official Laravel framework for Rust, route by route, and check that it still behaves the same.

This is not a generic PHP-to-Rust translator. The output is a Laravel for Rust app: `#[model]` structs and relationships, `#[laravel::input]` validated inputs, Laravel for Rust migrations, routes, and handlers.

It works like [rust-anything](https://github.com/erkamyaman/rust-anything), but it understands Laravel: routes, controllers, Eloquent models, migrations, and FormRequests. The finish line is behavior, not code: every request recorded against the PHP app has to get the same answer from the Rust app.

## How it works

```
analyze ─▶ scaffold ─▶ record ─▶ gate ─▶ port (AI agent loop) ─▶ gate ─▶ ...
```

| Command | What it does |
|---|---|
| `analyze <php-app>` | Boots the PHP app, introspects it (routes, models, relationships, casts, migrations, FormRequests, jobs, mail, ...), and writes `PLAN.md` and `plan.json`: what is generated, what the agent ports, what needs a person. |
| `scaffold <php-app> <rust-app>` | Generates a Laravel for Rust app from the `laravel/rust` skeleton: migrations (`Schema`/`Blueprint` → schema builder), `#[model]` structs with relationships, FormRequest rules → `#[laravel::input]` + `#[validate]`, routes, and one handler stub per route. Every stub forwards to the PHP app, so the Rust app works from day one. |
| `record <rust-app>` | Migrates and seeds a fresh SQLite database with the PHP app's own migrations and seeders, generates requests for every route (valid/invalid bodies from the FormRequest rules, missing models, pagination), plus any you add, and records each response and the database rows it changed. |
| `gate <rust-app>` | Builds and starts the Rust app in front of the PHP app, both on a fresh copy of the seeded database, replays every recording, and compares status, content type, redirects, body, and database changes. Timestamps and local origins are normalized. |
| `port <rust-app>` | Gives the next pending route to an AI agent with the PHP source, the Rust stub, the recordings, the docs, and the project rules; then builds, gates, and feeds failures back, for `--rounds` rounds. `--all` ports every pending route. |
| `serve <rust-app>` | Runs the Rust app as the front door: ported routes run in Rust, the rest are proxied to PHP. |
| `status`, `rules`, `ignore`, `doctor` | Progress per route, rules every agent prompt includes, response values the gate skips, and a prerequisite check. |

## Install

```sh
cargo install lararust
```

Prebuilt binaries for Linux, macOS, and Windows are on the [releases page](https://github.com/ezhasyafaat/lararust/releases). To install the latest `main`:

```sh
cargo install --git https://github.com/ezhasyafaat/lararust
```

## Quick start

```sh
lararust doctor
lararust analyze ../my-laravel-app
lararust scaffold ../my-laravel-app ../my-rust-app
lararust record ../my-rust-app
lararust gate ../my-rust-app        # all pass: everything is still forwarded to PHP
lararust port ../my-rust-app --all --agent "claude -p --dangerously-skip-permissions"
lararust status ../my-rust-app
```

Requirements: PHP 8.2+ with `pdo_sqlite` (`https://php.new`), Composer dependencies installed in the PHP app, Rust 1.99+, and git (the skeleton is cloned from `github.com/laravel/rust` unless you pass `--skeleton`).

### The agent

`--agent` is any command that edits files in the current directory. The prompt is appended as its last argument, unless the command contains `{prompt}` (replaced by the prompt) or `{prompt_file}` (replaced by its path). The path is also in `LARARUST_PROMPT_FILE`. Examples:

```sh
--agent "claude -p --dangerously-skip-permissions"
--agent "codex exec --full-auto"
--agent "./my-agent.sh {prompt_file}"
```

Prompts are saved in `<rust-app>/.lararust/prompt-*.md`; `--dry-run` prints one without running anything.

### Extra cases

Put requests in `<php-app>/lararust.cases.json` (or pass `--cases`):

```json
[{ "name": "filter drafts", "method": "GET", "path": "/api/posts?status=draft", "headers": { "accept": "application/json" } }]
```

### Files

- `<rust-app>/lararust.json`: the PHP app's path, each route's handler and status, agent rules, ignored paths.
- `<rust-app>/.lararust/`: `seed.sqlite`, `recordings.json`, `probe.json`, `gate.json`, prompts.

## Limits

- Recording and gating use SQLite. Apps relying on MySQL/Postgres-only SQL need those queries checked by hand.
- Generated code covers migrations, models, relationships (`BelongsTo`, `HasOne`, `HasMany`, `BelongsToMany`), FormRequest rules, and routes. Controllers, jobs, mail, notifications, policies, and commands go through the agent; anything the generator can't translate is left as a `TODO(lararust)` and listed by `scaffold`.
- Session-authenticated and CSRF-protected browser flows need user-written cases; generated cases target JSON APIs.
- Laravel for Rust is in beta, so generated code follows the `laravel-rust` 0.1 APIs. It has been tested against `laravel-rust` 0.1.4.
- Blade views are not translated. Routes that render them stay forwarded to PHP by the front door until ported.
- Jobs, mail, notifications, and events are detected by `analyze` but not recorded, so the gate does not check them.
- FormRequest rules without a Laravel for Rust equivalent are listed by `scaffold` instead of generated.
- Laravel for Rust does not serialize `BelongsToMany` pivot data, so responses that include `pivot` won't match until the PHP model hides it or the handler adds it.
- The `port` loop has been tested with a scripted agent only, not yet with Claude Code, Codex, or another real AI agent.

See [docs/STATUS.md](docs/STATUS.md) for what has been verified.

## Contributing

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md).
