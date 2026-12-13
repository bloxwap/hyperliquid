# CI runners

Build, test, documentation, and security jobs run on self-hosted Apple Silicon Mac minis.

```yaml
runs-on: [self-hosted, macOS, ARM64]
```

The runner must carry those three labels exactly. Workflows do not use `apt`, `sudo`, Homebrew, or Docker.

## npm publishing uses a GitHub-hosted runner

[npm trusted publishing requires a supported cloud-hosted runner](https://docs.npmjs.com/trusted-publishers/).
In `publish_npm.yml`, the self-hosted `security` release scan and `build` job (SDK-only install via
`bun install --filter @bloxwap/hyperliquid --frozen-lockfile`, `bun run build`, and `npm pack`) run **in parallel**.
Once both succeed, the `publish` job (`needs: [security, build]`) runs on `ubuntu-24.04` in the `npm-release`
environment with `id-token: write`, verifies the tarball SHA-256 against `build` outputs, and publishes via the
trusted publisher configured for `bloxwap/hyperliquid` and `publish_npm.yml`. Node.js 24 ships a compatible npm CLI
(`>= 11.5.1`), which detects OIDC automatically and attaches `--provenance`. The package retains its 2FA requirement
and disallows traditional publishing tokens. The workflow does not use `NPM_TOKEN`.

## What the runner must already have

Install these on the Mac mini before registering the GitHub Actions runner. Workflows never elevate privileges.

| Tool | Why |
| --- | --- |
| macOS on Apple Silicon | Matches the `macOS` and `ARM64` labels. |
| GitHub Actions runner | Registered with labels `self-hosted`, `macOS`, `ARM64` (runner group JWS). |
| Xcode Command Line Tools | `git`, `clang`, and the headers native packages (Bun, sharp) expect. |
| `curl`, `tar`, `unzip`, `sed`, `shasum`, `bash` | Stock macOS. Workflow scripts stay BSD-portable and write scratch files under `$RUNNER_TEMP` (exported as `TMPDIR` via `$GITHUB_ENV` in a setup step; job-level `env` cannot use the `runner` context). |
| `gtar` | Used on macOS by `actions/upload-pages-artifact` in `docs.yml`. |

Do not install CI tools with `apt` or `sudo` for these workflows.

`actions/setup-python` cannot install on these minis (`/Users/runner` is not writable). This repository does not need Python.

The runner user must be able to write the workspace and `$RUNNER_TEMP`.

## What workflows install themselves

These are not machine prerequisites. The jobs fetch them into the job environment or `$RUNNER_TEMP`:

- **Bun 1.4.4 (pinned + SHA-256 verified)** — downloaded into `$RUNNER_TEMP` (`bun-darwin-aarch64.zip`) by `.github/scripts/setup-bun-isolated.sh` on every self-hosted workspace job (`tests_offline.yml`, `publish_npm.yml`, `docs.yml`). Every job pins `BUN_VERSION="1.4.4"` and verifies `BUN_SHA256` (`c240d7f0ccb90c263a849fcdb09b7ee62630d921348ed6aafda86b9d577bc510`) against the release `SHASUMS256.txt` entry, keeping `BUN_INSTALL` isolated in `$RUNNER_TEMP` so parallel runner instances on one Mac mini cannot overwrite a shared `~/.bun`.
- **Node.js 24** — `actions/setup-node` (`node-version: "24.x"`, `package-manager-cache: false`) in `tests_offline.yml` (`test`), `publish_npm.yml` (`build` for Node bundle/consumer verification and `npm pack`), and `publish_npm.yml` (`publish` on `ubuntu-24.04` for OIDC publishing).
- **Codecov CLI v11.3.1** (`codecovcli_macos`, universal x86_64/arm64) — downloaded into `$RUNNER_TEMP`, checksum-verified, and run non-blocking (`|| true`) on `push` to `main` only in `tests_offline.yml`. `codecov-action` is not used because it requires host `gpg`.
- **Org security scanners** — managed by the pinned reusable workflows in `bloxwap/.github` (`security-pr-gate.yml` and `security-scan.yml`), including dependency scanning, secret scanning, `actionlint`/`zizmor` workflow lint (`enforce-workflow-lint: true`), and weekly Semgrep SAST.

## Network egress

The runner needs outbound HTTPS to:

- `github.com` (checkout, Actions APIs, Pages deploy, Bun and Codecov CLI release assets)
- the Bun and npm registries
- `codecov.io` (non-blocking main-branch coverage uploads)
- `registry.npmjs.org` (publish on `ubuntu-24.04`)
- security scan endpoints used by `bloxwap/.github` reusable workflows (OSV and optional Slack webhook)

## Secrets

- `CODECOV_TOKEN` — main-branch coverage upload in `tests_offline.yml`.
- `SLACK_SECURITY_WEBHOOK_URL` — optional security alert delivery in release/nightly/weekly security jobs.
- `GITHUB_TOKEN` — default token for Actions APIs and Pages deployments.

npm publishing uses the job's short-lived OIDC identity and needs no `NPM_TOKEN`.

## Workflows and jobs

CI is consolidated into **6 workflows**:

| Workflow | Job | Runner | Notes |
| --- | --- | --- | --- |
| `tests_offline.yml` | `test` | self-hosted Mac mini | Consolidated PR / `main` CI. Inlines `paths-filter` to skip doc-only PRs, then runs quality checks (`check:format`, `check:lint`, `check:docs`, `check:types`, `check:jsdoc`, `check:export`, `check:imports`), offline SDK tests (`HL_OFFLINE=1 bun test --parallel tests/`), and single `tsrs` SDK build (`bun run build`) in parallel inside one checkout. Generates LCOV + non-blocking Codecov upload on `push` to `main` only. |
| `publish_npm.yml` | `security` | self-hosted Mac mini | Org release security scan; runs **in parallel** with `build`. |
| `publish_npm.yml` | `build` | self-hosted Mac mini | Runs **in parallel** with `security`; SDK-only install (`--filter @bloxwap/hyperliquid`), `bun run build`, `npm pack`, SHA-256 output, and artifact upload. |
| `publish_npm.yml` | `publish` | GitHub-hosted `ubuntu-24.04` | `needs: [security, build]`; `npm-release` environment; tarball SHA-256 check + OIDC trusted publishing (`--provenance`). |
| `docs.yml` | `security` | self-hosted Mac mini | Org release security scan (non-PR only); runs **in parallel** with `docs`. |
| `docs.yml` | `docs` | self-hosted Mac mini | Runs `check:docs`, `apps/docs` unit tests, and `apps/docs` static build in parallel; uploads GitHub Pages artifact on `main`. |
| `docs.yml` | `deploy` | self-hosted Mac mini | `needs: [docs, security]`; deploys static site to `github-pages` via OIDC (`main` only). |
| `security-pr.yml` | `gate` | self-hosted Mac mini | Org PR security gate (`security-pr-gate.yml`). |
| `security-nightly.yml` | `scan` | self-hosted Mac mini | Org nightly security scan + enforced `actionlint` / `zizmor` workflow lint. |
| `security-weekly.yml` | `semgrep` | self-hosted Mac mini | Org weekly Semgrep SAST (report-only). |

### Retired workflows

The following 4 workflows were removed to eliminate redundant Mac mini checkouts, duplicate installs, and slow non-blocking gates from PR and release paths:

- `build.yml` — single `tsrs` SDK build folded into `tests_offline.yml` (dual `HL_TSC=tsc` rebuild and AST declaration parity dropped).
- `code_quality.yml` — parallel quality checks folded into `tests_offline.yml` (redundant `.dev/ts7` network install dropped).
- `perf.yml` — 6-round paired microbenchmark PR gate removed from CI (`bun run perf` and `bun run perf:gate` remain available locally).
- `tests_online.yml` — uncalled live testnet workflow removed (`PRIVATE_KEY=... bun run test` remains available locally).
