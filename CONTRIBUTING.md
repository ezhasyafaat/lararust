# Contributing to lararust

Thanks for helping. lararust migrates Laravel PHP apps to [Laravel for Rust](https://github.com/laravel/rust), so most useful contributions are about Laravel constructs it does not translate yet, or behavior differences the gate misses.

By participating you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Reporting bugs and requesting features

Open an [issue](https://github.com/ezhasyafaat/lararust/issues) first. For a bug, include:

- `lararust --version` and the output of `lararust doctor`
- the command you ran and its full output
- the smallest piece of the Laravel app that reproduces it (a route, model, migration, or FormRequest)

For larger changes, describe the idea in an issue before writing code so we can agree on the approach.

## Development setup

You need PHP 8.2+ with `pdo_sqlite`, Composer, Rust (edition 2024), and git.

```sh
git clone https://github.com/ezhasyafaat/lararust
cd lararust
cargo build
cargo run -- doctor
```

To try a change end to end, point it at a Laravel app that has had `composer install`:

```sh
cargo run -- analyze ../some-laravel-app
cargo run -- scaffold ../some-laravel-app ../some-rust-app
cargo run -- record ../some-rust-app
cargo run -- gate ../some-rust-app
```

Generated Rust code must target the Laravel for Rust APIs as documented in the installed `laravel-rust` crate. Check those docs rather than guessing from Laravel PHP.

## Pull requests

All changes go through a pull request against `main`; nobody pushes to `main` directly.

1. Fork the repo and create a branch from `main`.
2. Keep the change focused on one thing.
3. Before pushing, run:

   ```sh
   cargo fmt
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```

4. Add or update tests when behavior changes, and update `docs/STATUS.md` when what lararust supports changes.
5. Open the PR with a short description of what changed and how you checked it.

CI runs the same checks on every pull request, and a PR needs CI to pass and a maintainer's approval before it is merged.

Do not bump the version in `Cargo.toml` in a feature PR; that happens when a release is cut.

## Releases

Maintainers release by pushing a `v*` tag. The release workflow builds the binaries, creates the GitHub Release, and publishes the crate to crates.io.

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
