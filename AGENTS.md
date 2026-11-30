# Baton: start here

Any coding agent should read this first. Last checked 2026-11-29.

## What this is

Baton is a command-line tool, written in Rust, that checks work (often an AI agent's output) before it counts as done. You list checks in one config file, `baton.toml`: shell scripts, questions put to a language model, or a person's sign-off. Baton picks the input files (named on the command line, taken from a `git diff`, or declared in the config), runs each check on the files it applies to, prints one pass or fail result, and saves every run in a local SQLite database you can query with `baton history`.

## Where it stands (2026-11-29)

- Released: v0.7.2 (GitHub release, 2026-04-02); `install.sh` installs the latest release.
- Default branch `master`, commit `bb59a9b` ("Version bump"), plus this file's own doc commit.
- `master` fails `cargo clippy` on Rust 1.99.1 (one `sort_by_key` lint); pull request #1 fixes it. Tests pass.
- Seven open pull requests, none merged, all with green CI. They are stacked: #1 targets `master`; #2, #4, #6, #7 target #1's branch; #3 and #5 target #2's branch.
  - [apierron/baton#1](https://github.com/apierron/baton/pull/1) `overnight/file-collector`: `--diff` works when run from a subdirectory; clippy passes on Rust 1.99.
  - [apierron/baton#2](https://github.com/apierron/baton/pull/2) `overnight/history-input-files`: history records which files each check saw, so `history --file` and `--hash` find runs. Carries an open question (below).
  - [apierron/baton#3](https://github.com/apierron/baton/pull/3) `fix/own-rules`: the repo passes its own rules (fixed run order, no `unwrap` in `run_gate`, a missing history test).
  - [apierron/baton#4](https://github.com/apierron/baton/pull/4) `feat/footprint-validator`: a script check that fails a diff larger than the size limit its work item declares.
  - [apierron/baton#5](https://github.com/apierron/baton/pull/5) `fix/history-exact-match`: `history --file`/`--hash` match exactly; `--diff` keeps file names git quotes.
  - [apierron/baton#6](https://github.com/apierron/baton/pull/6) `feat/hygiene-validators`: eight one-line checks added to the `ci` gate in `baton.toml`.
  - [apierron/baton#7](https://github.com/apierron/baton/pull/7) `fix/only-gate-name`: `check --only <gate>` runs that gate instead of skipping everything and passing.
- All seven merged together (in the order #1, #2, #3, #5, #7, #4, #6, as merge commits) had no conflicts and passed fmt, clippy and `cargo test` (650 unit, 166 CLI, 18 end-to-end, 4 doc tests), checked locally 2026-11-29.
- Not yet implemented: timeouts on script checks, Ctrl-C/SIGTERM handling, writing log files (history goes only to SQLite), choosing `--format` by whether output is a terminal.

## Run it, check it

Run on `master` 2026-11-29 with Rust 1.99.1:

```bash
cargo build                                 # builds
cargo fmt --check                           # passes
cargo test                                  # passes: 637 unit, 160 CLI, 18 end-to-end, 4 doc; 2 smoke ignored
cargo clippy --all-targets -- -D warnings   # FAILS on master today (fixed by #1); must pass with zero warnings
```

Narrower test runs: `cargo test config::tests` (one module), `cargo test config::tests::test_name` (one test).

Not run today:
- `make smoke` and `make smoke-api`: smoke tests call a real model (the `claude` CLI or a paid API), so they were skipped. They are `#[ignore]`d in `cargo test`; CI runs them only on a manual trigger. Settings: `BATON_SMOKE_RUNTIME` (`claude-code` or `api`), `BATON_SMOKE_BASE_URL`, `BATON_SMOKE_MODEL`, `BATON_SMOKE_API_KEY_ENV`, `BATON_SMOKE_TIMEOUT`.
- `baton check` with the repo's own `baton.toml` (gates `ci`, `deep`, `release`): its `ci` gate runs clippy, which fails on `master` until #1 is merged.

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

- Merge the seven pull requests in the order #1, #2, #3, #5, #7, #4, #6 with "Create a merge commit"; after each base merges, its stacked pull requests must be pointed at `master` (deleting the merged branch on GitHub does this automatically).
- History rows ([#2](https://github.com/apierron/baton/pull/2)): one row per check (what #2 does) or one per invocation of a check on each file? The spec says both.
- `--only <name that matches no gate>` ([#7](https://github.com/apierron/baton/pull/7)) prints "No gates to run." and exits 0; make it an error (exit 2)? Existing tests pin today's behaviour.

## Good next steps

1. After #1 merges: confirm clippy passes on `master` and update "Where it stands".
2. Run `baton check` with the repo's own `baton.toml` (`ci` gate) on `master` once #1 and #6 are in, and record the result here.
3. Close remaining spec gaps: `grep -r "UNTESTED" spec/` and `bash validators/spec-test-refs-exist.sh`; write the missing tests (spec first).
4. Implement a timeout for script checks (listed as not implemented), spec first.

## Where the records are

- Each pull request's description: what changed, how it was checked, "Where I interpreted the spec", and a "Second review (Codex, read-only)" section listing outside-review findings and their fixes.
- `spec/*.md`: one behaviour spec per module (`types`, `config`, `prompt`, `placeholder`, `verdict_parser`, `exec`, `history`, `runtime`, `provider`, `main`).
- `docs/ARCHITECTURE.md` (modules, run pipeline, design reasons), `docs/CONVENTIONS.md`, `docs/STYLE.md`, `docs/TESTING.md`, `docs/BOUNDARIES.md`, `docs/DOCS.md`, `docs/SPEC.md`.
- `README.md`: user-facing install and usage. `baton.toml`: the repo's own checks.
