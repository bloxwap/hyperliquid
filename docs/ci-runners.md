# CI runners

PR test and security jobs run on self-hosted Apple Silicon Mac minis, while production release publishing (`publish_npm.yml`, `publish_crates.yml`) and documentation builds/deployments (`docs.yml`) run on ephemeral GitHub-hosted `ubuntu-24.04` runners.

```yaml
runs-on: [self-hosted, macOS, ARM64]
```

Rust self-hosted CI jobs additionally require the `rust-native` label with a pre-provisioned Rust toolchain (`rustup`, `cargo`, `rustc`):

```yaml
runs-on: [self-hosted, macOS, ARM64, rust-native]
```

Workflows do not use `apt`, `sudo`, Homebrew, or Docker on the self-hosted Mac minis.

## Ephemeral GitHub-hosted runners for releases and docs

[npm trusted publishing requires a supported cloud-hosted runner](https://docs.npmjs.com/trusted-publishers/).
In `publish_npm.yml`, the self-hosted `security` release scan runs in parallel with the ephemeral `ubuntu-24.04` `build` job
(clean checkout, pinned Bun `1.4.4`, SDK-only install via `bun install --filter @bloxwap/hyperliquid --frozen-lockfile`,
`bun run build`, release-tag version verification, and `npm pack --ignore-scripts`). Once both succeed, the `publish` job
(`needs: [security, build]`) runs on `ubuntu-24.04` in the `npm-release` environment with `id-token: write`, verifies the
tarball SHA-256 against `build` outputs, and publishes via the trusted publisher configured for `bloxwap/hyperliquid` and
`publish_npm.yml`. Node.js 24 ships a compatible npm CLI (`>= 11.5.1`), which detects OIDC automatically and attaches
`--provenance`. The package retains its 2FA requirement and disallows traditional publishing tokens. The workflow does not
use `NPM_TOKEN`.

In `publish_crates.yml`, `verify` runs in an isolated `$RUNNER_TEMP/cargo-target` directory (no shared PR target dir or
`sccache`) in parallel with `security`, and `publish` runs `cargo publish --locked -p bloxwap-hyperliquid` on `ubuntu-24.04`
in the `crates-release` environment.

In `docs.yml`, both `docs` and `deploy` run on ephemeral `ubuntu-24.04` without `actions/cache`.

## What the self-hosted runner must already have

Install these on the Mac mini before registering the GitHub Actions runner. Workflows never elevate privileges.

| Tool                                                       | Why                                                                                                                                                                                                                                                                 |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS on Apple Silicon                                     | Matches the `macOS` and `ARM64` labels.                                                                                                                                                                                                                             |
| GitHub Actions runner                                      | Registered with labels `self-hosted`, `macOS`, `ARM64` (and `rust-native` for Rust runners).                                                                                                                                                                        |
| Xcode Command Line Tools                                   | `git`, `clang`, and the headers native packages (Bun, sharp) expect.                                                                                                                                                                                                |
| `curl`, `tar`, `unzip`, `sed`, `shasum`, `bash`, `python3` | Stock macOS (`python3` is used for `cargo metadata` release-tag checks). Workflow scripts stay BSD-portable and write scratch files under `$RUNNER_TEMP` (exported as `TMPDIR` via `$GITHUB_ENV` in a setup step; job-level `env` cannot use the `runner` context). |
| `rustup`, `cargo`, `rustc` (`rust-native` runners)         | Pre-provisioned Rust toolchain; workflows fail closed if missing rather than piping remote scripts to `sh`.                                                                                                                                                         |

Do not install CI tools with `apt` or `sudo` for these workflows.

The runner user must be able to write the workspace and `$RUNNER_TEMP`.

## What workflows install themselves

These are not machine prerequisites. The jobs fetch them into the job environment or `$RUNNER_TEMP`:

- **Bun 1.4.4 (pinned + SHA-256 verified)** — downloaded into `$RUNNER_TEMP` (`bun-darwin-aarch64.zip`, cached under `$RUNNER_TOOL_CACHE` and re-verified on every read) by `.github/scripts/setup-bun-isolated.sh` on self-hosted workspace jobs (`tests_offline.yml`). The script fails closed unless both `BUN_VERSION` and `BUN_SHA256` are explicitly set, keeping `BUN_INSTALL` isolated in `$RUNNER_TEMP` and scoping Bun's package install cache per runner (`$HOME/.cache/bloxwap-bun/${RUNNER_NAME}`) so parallel runner instances on one Mac mini cannot contend on a shared cache. Ephemeral `ubuntu-24.04` jobs (`publish_npm.yml`, `docs.yml`) use SHA-pinned `oven-sh/setup-bun` with `bun-version: "1.4.4"`.
- **Node.js 24** — `actions/setup-node` (`node-version: "24.x"`, `package-manager-cache: false`) in `tests_offline.yml` and `publish_npm.yml`.
- **Codecov CLI v11.3.1** (`codecovcli_macos`, universal x86_64/arm64) — downloaded into `$RUNNER_TEMP` over TLS 1.2+ (cached under `$RUNNER_TOOL_CACHE` and re-verified via SHA-256 before execution), and invoked with `CODECOV_TOKEN` read from its inherited environment variable (never CLI argv) on `push` to `main` only in `tests_offline.yml` (non-blocking, skipped early when `CODECOV_TOKEN` is unset).
- **Org security scanners** — managed by the pinned reusable workflows in `bloxwap/.github` (`security-pr-gate.yml` and `security-scan.yml`), including dependency scanning, secret scanning, `actionlint`/`zizmor` workflow lint (`enforce-workflow-lint: true`), and weekly Semgrep SAST.

## Network egress

The runner needs outbound HTTPS to:

- `github.com` (checkout, Actions APIs, Pages deploy, Bun and Codecov CLI release assets)
- the Bun, npm, and crates.io registries
- `codecov.io` (non-blocking main-branch coverage uploads)
- `registry.npmjs.org` and `crates.io` (publish on `ubuntu-24.04`)
- security scan endpoints used by `bloxwap/.github` reusable workflows (OSV and optional Slack webhook)

## Secrets

- `CODECOV_TOKEN` — main-branch coverage upload in `tests_offline.yml`.
- `CARGO_REGISTRY_TOKEN` — crates.io publishing in the `crates-release` environment (`publish_crates.yml`).
- `SLACK_SECURITY_WEBHOOK_URL` — optional security alert delivery in release/nightly/weekly security jobs.
- `GITHUB_TOKEN` — default token for Actions APIs and Pages deployments.

npm publishing uses the job's short-lived OIDC identity and needs no `NPM_TOKEN`.

## Workflows and jobs

CI is organized into **8 workflows**:

| Workflow               | Job        | Runner                               | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ---------------------- | ---------- | ------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `tests_offline.yml`    | `test`     | self-hosted Mac mini                 | Consolidated PR / `main` TS CI. Inlines `paths-filter` to skip doc-only and Rust-only PRs, runs `check:biome` only on docs/workflow-only PRs, and runs full quality checks (`check:biome`, `check:docs`, `check:types`, `check:jsdoc`, `check:export`, `check:imports`), offline SDK tests (`HL_OFFLINE=1 bun test --parallel --timeout=30000 tests/`), and single `tsrs` SDK build (`bun run build`) in parallel for SDK changes. Generates LCOV + non-blocking Codecov upload on `push` to `main` only. |
| `tests_rust.yml`       | `test`     | self-hosted Mac mini (`rust-native`) | Runner-scoped Cargo target caches (`$HOME/.cache/bloxwap-cargo/${RUNNER_NAME}`): runs `cargo test --workspace --locked` + `packages/core-book` release build in stage 1, then `cargo clippy --workspace --all-targets --all-features --locked`, `cargo check -p bloxwap-hyperliquid --no-default-features --locked`, and `cargo package --locked -p bloxwap-hyperliquid` in stage 2.                                                                                                                      |
| `publish_npm.yml`      | `security` | self-hosted Mac mini                 | Org release security scan; runs in parallel with `build`.                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `publish_npm.yml`      | `build`    | GitHub-hosted `ubuntu-24.04`         | Ephemeral clean build: SDK-only install (`--filter @bloxwap/hyperliquid`), `bun run build`, release-tag version check, `npm pack --ignore-scripts`, SHA-256 output, and v7 artifact upload.                                                                                                                                                                                                                                                                                                               |
| `publish_npm.yml`      | `publish`  | GitHub-hosted `ubuntu-24.04`         | `needs: [security, build]`; `npm-release` environment; tarball SHA-256 verification + OIDC trusted publishing (`--provenance`).                                                                                                                                                                                                                                                                                                                                                                           |
| `publish_crates.yml`   | `security` | self-hosted Mac mini                 | Org release security scan; runs in parallel with `verify`.                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `publish_crates.yml`   | `verify`   | self-hosted Mac mini (`rust-native`) | Isolated `$RUNNER_TEMP/cargo-target` release verification: tag version check, `cargo test --workspace --locked`, `cargo check -p bloxwap-hyperliquid --no-default-features --locked`, and `cargo package --locked -p bloxwap-hyperliquid`.                                                                                                                                                                                                                                                                |
| `publish_crates.yml`   | `publish`  | GitHub-hosted `ubuntu-24.04`         | `needs: [security, verify]`; `crates-release` environment; runs `cargo publish --locked -p bloxwap-hyperliquid` (`dry_run` defaults to `true` on manual dispatch).                                                                                                                                                                                                                                                                                                                                        |
| `docs.yml`             | `security` | self-hosted Mac mini                 | Org release security scan (non-PR only); runs in parallel with `docs`.                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `docs.yml`             | `docs`     | GitHub-hosted `ubuntu-24.04`         | Docs-only install (`--filter @bloxwap/hyperliquid-docs`), then runs `check:docs`, `apps/docs` unit tests, and `apps/docs` static build in parallel; uploads GitHub Pages artifact on `main`.                                                                                                                                                                                                                                                                                                              |
| `docs.yml`             | `deploy`   | GitHub-hosted `ubuntu-24.04`         | `needs: [docs, security]`; deploys static site to `github-pages` via OIDC (`main` only).                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `security-pr.yml`      | `gate`     | self-hosted Mac mini                 | Org PR security gate (`security-pr-gate.yml`).                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `security-nightly.yml` | `scan`     | self-hosted Mac mini                 | Org nightly security scan + enforced `actionlint` / `zizmor` workflow lint.                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `security-weekly.yml`  | `semgrep`  | self-hosted Mac mini                 | Org weekly Semgrep SAST (report-only).                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

### Retired workflows

The following 4 workflows were removed to eliminate redundant Mac mini checkouts, duplicate installs, and slow non-blocking gates from PR and release paths:

- `build.yml` — single `tsrs` SDK build folded into `tests_offline.yml` (dual `HL_TSC=tsc` rebuild and AST declaration parity dropped).
- `code_quality.yml` — parallel quality checks folded into `tests_offline.yml` (redundant `.dev/ts7` network install dropped).
- `perf.yml` — 6-round paired microbenchmark PR gate removed from CI (`bun run perf` and `bun run perf:gate` remain available locally).
- `tests_online.yml` — uncalled live testnet workflow removed (`PRIVATE_KEY=... bun run test` remains available locally).
