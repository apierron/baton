# Baton: start here

Any coding agent should read this first. Last checked 2026-12-02.

## What this is

Baton is a command-line tool, written in Rust, that checks work (often an AI agent's output) before it counts as done. You list checks in one config file, `baton.toml`: shell scripts, questions put to a language model, or a person's sign-off. Baton picks the input files (named on the command line, taken from a `git diff`, or declared in the config), runs each check on the files it applies to, prints one pass or fail result, and saves every run in a local SQLite database you can query with `baton history`.

## Where it stands (2026-12-02)

- Released: v0.7.2 (GitHub release, 2026-04-02); `install.sh` installs the latest release. `master` is ahead of it by the six merges below.
- Merged into `master` 2026-12-02 as merge commits, in this order: [apierron/baton#1](https://github.com/apierron/baton/pull/1) (`--diff` from a subdirectory; clippy on Rust 1.99), [apierron/baton#2](https://github.com/apierron/baton/pull/2) (history records the files each check saw), [apierron/baton#3](https://github.com/apierron/baton/pull/3) (fixed run order, no `unwrap` in `run_gate`), [apierron/baton#5](https://github.com/apierron/baton/pull/5) (`history --file`/`--hash` match exactly; `--diff` keeps file names git quotes), [apierron/baton#7](https://github.com/apierron/baton/pull/7) (`check --only <gate>` runs that gate), [apierron/baton#8](https://github.com/apierron/baton/pull/8) (an unknown `--only` selector exits 2).
- Two pull requests are open, both held after review, both now targeting `master`:
  - [apierron/baton#4](https://github.com/apierron/baton/pull/4) `feat/footprint-validator`: a script check that fails a diff larger than the size limit its work item declares. Held: with no `FOOTPRINT_BASE` it compares against `HEAD`, so committed work always passes; and a work-item file kept in the repo counts against its own limit.
  - [apierron/baton#6](https://github.com/apierron/baton/pull/6) `feat/hygiene-validators`: eight one-line checks for the `ci` gate. Held: the commands are POSIX shell, so the `ci` gate would fail on Windows (`cmd /C`); review judged only `cargo fmt --check` and the `dbg!` check worth keeping.
- GitHub CI does not run `baton check`; it calls cargo directly. Nothing runs the repo's own `baton.toml` automatically.
- Not yet implemented: timeouts on script checks, Ctrl-C/SIGTERM handling, writing log files (history goes only to SQLite), choosing `--format` by whether output is a terminal.

## Run it, check it

Run on `master` 2026-12-02 with Rust 1.99.1:

```bash
cargo build                                 # builds
cargo fmt --check                           # passes
cargo test                                  # passes: 650 unit, 165 CLI, 18 end-to-end, 4 doc; 2 smoke ignored
cargo clippy --all-targets -- -D warnings   # passes; must pass with zero warnings
```

Narrower test runs: `cargo test config::tests` (one module), `cargo test config::tests::test_name` (one test).

Not run today:
- `make smoke` and `make smoke-api`: smoke tests call a real model (the `claude` CLI or a paid API), so they were skipped. They are `#[ignore]`d in `cargo test`; CI runs them only on a manual trigger. Settings: `BATON_SMOKE_RUNTIME` (`claude-code` or `api`), `BATON_SMOKE_BASE_URL`, `BATON_SMOKE_MODEL`, `BATON_SMOKE_API_KEY_ENV`, `BATON_SMOKE_TIMEOUT`.
- `baton check` with the repo's own `baton.toml` (gates `ci`, `deep`, `release`).

CI (`.github/workflows/ci.yml`) runs fmt and clippy on Ubuntu, `cargo test` on several systems, and coverage.

## Rules

- Never merge a pull request, push code to `master`, tag, or publish a release: those are the maintainer's. Code changes go on a branch with a pull request. Small doc-only edits to `master` are acceptable.
- Never force-push a shared branch. Stacked branches were updated with merge commits, not rebases; keep doing that.
- Work in this order: edit the spec first (`spec/*.md`, add `SPEC-XX-YY-NNN` assertions marked `UNTESTED`), then write tests and point the spec at them, then write the code. The spec is the authority; if code disagrees with it, fix the code. Format: `docs/SPEC.md`. Find gaps with `grep -r "UNTESTED" spec/`.
- `cargo fmt --check`, clippy with `-D warnings`, and `cargo test` must pass before a pull request.
- Modules import only downward: `main.rs` → `commands/*` → `exec`, `config`, `history`, `runtime`, `provider`, `types`; `error` imports nothing. Full table: `docs/ARCHITECTURE.md`.
- Use `BTreeMap`, not `HashMap`, for anything that reaches output or a hash (fixed ordering).
- Load file content lazily (`InputFile` reads on first access through `OnceCell`).
- Keep config parsing (`parse_config()`) and checking (`validate_config()`) separate.
- No `unwrap()` outside tests unless a comment explains why it cannot fail. Error messages name the offending value.
- Tests live in `#[cfg(test)] mod tests` at the bottom of each module and use `tempfile` for real files; never mock the filesystem. New session adapters invoke the `session_adapter_tests!` macro in `session_common.rs`.
- Never put input file content in error messages (files may hold secrets). `${VAR}` in config must never run shell commands.
- No new dependencies without a reason `std` or an existing crate cannot cover.
- The version lives only in `Cargo.toml` `[package].version`; code reads it with `env!("CARGO_PKG_VERSION")`.
- More: `docs/BOUNDARIES.md` (what not to do), `docs/CONVENTIONS.md`.

## Decisions waiting for Aaron

- [apierron/baton#4](https://github.com/apierron/baton/pull/4) and [apierron/baton#6](https://github.com/apierron/baton/pull/6): fix and merge, trim, or close (reasons above).
- History rows: one row per check (what `master` does since #2) or one per invocation of a check on each file? The spec says both (SPEC-EX-PL-003 and SPEC-HI-ID-004 against SPEC-EX-RG-033 and SPEC-HI-SI-004). Switching later is a code change in `run_gate`, not a data migration.

## Good next steps

1. Run `baton check` with the repo's own `baton.toml` (`ci` gate) on `master` and record the result here.
2. Close remaining spec gaps: `grep -r "UNTESTED" spec/` and `bash validators/spec-test-refs-exist.sh`; write the missing tests (spec first). `spec/cli.md` does not yet describe the `--only` gate-name rule (#7) or the unknown-selector error (#8).
3. Implement a timeout for script checks (listed as not implemented), spec first.

## Where the records are

- Each pull request's description: what changed, how it was checked, "Where I interpreted the spec", and a "Second review (Codex, read-only)" section listing outside-review findings and their fixes.
- `spec/*.md`: one behaviour spec per module (`types`, `config`, `prompt`, `placeholder`, `verdict_parser`, `exec`, `history`, `runtime`, `provider`, `main`).
- `docs/ARCHITECTURE.md` (modules, run pipeline, design reasons), `docs/CONVENTIONS.md`, `docs/STYLE.md`, `docs/TESTING.md`, `docs/BOUNDARIES.md`, `docs/DOCS.md`, `docs/SPEC.md`.
- `README.md`: user-facing install and usage. `baton.toml`: the repo's own checks.
