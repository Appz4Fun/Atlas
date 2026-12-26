# Atlas development guide

Atlas is a self-hosted Usenet indexer and Newznab server. Start with the issue and
[delivery workflow](#development-workflow-and-definition-of-done) before editing.
Read any closer instructions for the paths you touch. Keep shared guidance here
(`CLAUDE.md` imports this file) and task progress in the issue or PR.

## Find the right path

- Follow `src/main.rs` → `src/app.rs` and [product commands](docs/POSTGRES_FRONTDOORS.md).
  Normal startup selects PostgreSQL and starts the native Web service. Older terminal
  driver, shard and conversion examples describe retired paths.
- `--bg-indexer` runs `src/bg_indexer.rs`. Follow NNTP overview ingestion through
  `src/nntp.rs` and `src/indexer.rs`, then probes, naming and post-processing. Keep
  queues bounded. Preserve scalar decoding alongside CPU-specific fast paths.
- `src/pg/` owns schema migrations, ingestion and catalogue reads. Keep queries scoped
  to the selected schema. Check upgrades as well as empty installs. Use contextual
  errors (`anyhow::Context`) and preserve status, metrics and shutdown signals.
- Trace Web and Newznab requests through `src/api/` and `src/web/` to catalogue
  readers and NZB generation. Preserve activation and authentication gates, client
  parameters, response formats and streaming behavior.
- Regenerate `src/ptt/rules.rs` with `scripts/gen_ptt.py` from the upstream handlers
  in their original order. Custom handlers live in `src/ptt/mod.rs`. Leave the
  marked Oxide section to its central generator.

## Build and validate

Run from the repository root unless specified. Use Git, rustup and the pinned Rust
1.100.0 (edition 2024, rustfmt and Clippy). Keep the manifest minimum and toolchain
aligned. See `docker/Dockerfile` for Linux packages including build-essential,
pkg-config and libdbus-1-dev. `just` is optional.

| Scope | Command or check |
| --- | --- |
| Setup | `rustup toolchain install`, then `cargo fetch --locked` here and in `nntp-xover-engine/` with authorized read access to nntp-rs, par-rs and zipfast. Keep revisions and lockfiles consistent. |
| Fast | `cargo fmt --check` and `cargo check --locked`. For docs, verify examples, links, generated regions and the rendered diff. |
| Build | `cargo build --release --locked`. For audio changes also check `just build-no-ac3` (no default features). |
| Targeted | `cargo test --locked --test pg_only_frontdoors` for startup refusal, `cargo test --locked --test ptt_parity` for parsing. Extend relevant cases under `tests/` and `tests/fixtures/`. |
| Privacy | `cargo test --locked --test privacy_guardrails` in a real checkout with PR history and `origin/main`. An empty commit range skips PR-specific coverage. |
| Full | Run `cargo fmt --check` and `cargo clippy --all-targets --locked -- -D warnings` here and separately in `yenc_avx512/`, `sealed-log/` and `nntp-xover-engine/`. Run `cargo test --locked --no-fail-fast` here and `cargo test --locked` in each subcrate. Give sealed-log a dedicated temporary `TMPDIR` and reclaim its preallocated files afterward. |
| Database | Set `ATLAS_PG_TEST_URL` **only** to a disposable local database before the full suite. Tests create and drop schemas. Without it some return early and others require explicit opt-in. Include `cargo test --locked --test rolling_retention` and both serial ignored-test selections for worker assets and catalogue/NZB reads in [.github/workflows/ci.yml](.github/workflows/ci.yml) on Linux (PostgreSQL 18). Never run all ignored tests indiscriminately. |
| Performance | In `nntp-xover-engine/`, run `cargo run --locked --release --bin nxv-bench` for synthetic overview data. Use `cargo test --locked --test nntp_benchmarks` at root for loopback behavior. |
| Platform | CI tests Linux and macOS ARM64 on self-hosted runners. Gate Unix-only tests appropriately. On Apple Silicon use `RUSTFLAGS="-C target-cpu=apple-m1"` for CI parity and portable release builds. Local Cargo defaults to native. |

Use `cargo run --release -- --help` to inspect commands. For an authorized run,
set `ATLAS_HOME` to a separate scratch directory, adapt `config.example.toml` there
as `config.toml`, check the PostgreSQL URL, schema and transport, then use
`cargo run --release`. Cargo otherwise sets the home to the checkout. Installed
binaries normally use `~/.atlas` with legacy and test exceptions in `src/paths.rs`.
Get explicit authorization before live provider access (`--selftest` checks real
logins), production data changes, restores, migrations, releases or deployments.

Keep secrets, personal details, machine paths and private infrastructure out of
tracked content, Git metadata, logs and GitHub discussions. Use sanitized fixtures.
Preserve trusted PR and runner restrictions. Keep deploy keys confined to dependency
fetches and private source out of shared caches. Main pushes publish an image via
`docker.yml`. A `v*` tag also triggers `build-executables.yml` for Linux and macOS
releases. Preserve tag provenance and compile-time metadata.

## Code Review Rules

- **Startup and ownership.** Flag fallback to SQLite, implicit database selection
  or provider I/O before storage validation. During a [PostgreSQL outage](docs/postgresql-outages.md),
  pause acquisition, drain the old attempt and revalidate sole ownership before
  resuming. Never treat an identity or configuration failure as transient.
- **Durability.** Reject cursors that outrun saved slices, retries that duplicate
  writes after a lost commit response, and expiry of uncovered NXV input. Require
  interrupted-pass and replay tests for changes to these boundaries.
- **Assets and clients.** Flag routes bypassing receipt-aware asset checks, leaking
  API keys or rendering unescaped provider text. Check missing and mismatched
  assets, Newznab responses and accessible, keyboard-usable full pages with the
  shared footer and Oxide contrast in both themes.
- **Hot paths.** Flag per-article copies of entire indexes or unbounded buffering.
  For NNTP framing or yEnc changes compare split lines, dot stuffing, truncated
  input and CRC results across scalar and accelerated paths.

## Persistent Web UI Footer & Attribution Rule

Every full HTML page served by the Web UI (`src/web.rs` via `page()`) **must** include a small persistent footer (`<footer class="site-footer">`) populated at compile time (`build.rs`) with:

- **Edition & Authors:** `Atlas - Rust Edition. Authored by: [Eraxty](https://github.com/Eraxty) & Forked and ported to Rust by: [xbmc4lyfe](https://github.com/xbmc4lyfe)`
- **Version & Commit:** `Version: <latest Rust git tag or v0.0.0.1 if untagged> · last git commit: [<7-char short SHA>](https://github.com/Appz4Fun/Atlas/commit/<full SHA>)`
- **Copyright & License:** `© <compile-time year> · License: [GPL v3 (GNU General Public License v3.0)](https://www.gnu.org/licenses/gpl-3.0.txt)`
- **Toolchain & Build Timestamp:** `Rust Version: <compiled rustc version> · Compilation Date: <UTC compilation timestamp>`
- **Patreon Support Link:** `Donate to my Patreon to help with AI token cost and get prioritized features and personal support:` with a badge/link to `https://www.patreon.com/cw/xbmc4lyfe`

Keep equivalent attribution, build/version info, and a prominent Patreon support callout (`https://www.patreon.com/cw/xbmc4lyfe`) in `README.md`.

## Data folder

Atlas stores its catalogue in PostgreSQL only (`[storage]` in `config.toml`). The SQLite catalogue is retired: the
main header database, the release shards and their frozen files, and the `raw`, `predb`, `media`, `details` and `xref`
sidecars (`atlas.db`, `atlas.s{N}.db`, `atlas.s{N}.frozen.db`, `atlas.raw.db`, `atlas.predb.db`, `atlas.media.db`,
`atlas.details.db`, `atlas.xref.db`, with their `-wal`/`-shm` files and cursor files) are never opened, and the
commands that worked on them (`--reset-shards`, `--replay-raw-predb`, `--convert`, `--compact`, `--import-main` and the
rest listed in `src/app.rs`) are refused. Native code paths must not create any of those files; tests check this.

Protect these runtime files. The local article and header stores are opt-in.
With `remux_tiers_only` enabled, both local retention windows are capped at eight
hours even when configured as unlimited. Preserve shorter windows. Expiry is
irreversible and separate from PostgreSQL catalogue retention.

- **`config.toml`** (and `gemini.json`): settings and logins. Never commit them.
- **`article-store/`** (`store.meta`, `writer.lock`, `tx/`, `segments/*.nxv`, `segments/*.nxvi`): the local
  append-only `.nxv`-style segmented article store (`src/article_local/`), using sub-day segments (`segment_hours = 1.0`)
  and a calibrated `8.0`h default rolling retention window (`retention_hours = 8.0`, `sweep_interval_secs = 60`).
  Legacy SQLite `articles.db` / `articles.s{N}.db` files are retired and never opened or migrated. Don't delete the
  active `.nxv` `article-store/`: PostgreSQL counts the articles in it.
- **`header-store/`**: one folder per PostgreSQL catalogue, `catalogs/<id>/`, with rolling sub-day `.nxv`/`.nxvi`
  header segments by group (`segment_hours = 1.0`, calibrated `8.0`h default rolling retention window instead of UTC
  day-boundary cutoffs) and the Tantivy word index under `_state/words` (which compacts deletions and garbage-collects
  obsolete segment files as releases age out). Don't delete it: it holds articles that aren't linked into releases yet,
  and nothing else has them.
- **`posters/`**, **`covers/`**, **`stills/`**, **`images/`**: pictures. Posters are named by title
  (`{kind}_{tmdb_id}.jpg`), the others by content hash. Don't clear them to free space: getting the pictures back
  costs Usenet and API reads.
- **`ext-dumps/`**: dumps of slow-to-refetch data that `--dump-ext` writes and `--restore-ext` reads.
- **`overview/`**, **`nzb-spool/`**, `server-bans`, `bg_indexer.pid`, `status.json`, `stats.json`, and the logs.

## Development Workflow and Definition of Done

Issue → Claim → Sync → Implement → Test → Pull Request → Review → Resolve → Green CI/CD → Squash Merge → Verify → Close Issue

Apply this to every change, including features, fixes, refactors, performance work,
dependencies and docs. Respect explicit limits such as local only, review only,
no merge or no deployment. These instructions do not grant permissions.

### 1. Create or claim an issue
Before implementation, search GitHub issues, branches and PRs for existing work.
Reuse a matching issue or create one with a meaningful title, problem, expected
behavior, acceptance criteria and bug reproduction steps where applicable.
Comment that you are working on it. Claim only the active item in a queue and
reference it throughout delivery.

### 2. Sync
Inspect `git status`, preserve uncommitted and unrelated work, then `git fetch origin main`.
Start a dedicated branch following repo conventions from current `origin/main`.
Use an isolated worktree for concurrent or unrelated work. Never overwrite others'
work, interfere with their branches or push directly to main.

### 3. Plan
Read the criteria, implementation and tests. Trace downstream effects, compatibility
and regression risks. Identify the root cause of bugs. For complex work plan the
implementation and validation first.

### 4. Implement
Fix the cause with a straightforward, production-quality change that follows
existing architecture and conventions. Avoid incidental refactors and extra dependencies. Preserve
compatibility unless breakage is explicitly authorized. Handle edge cases and
failures, maintain observability, security, privacy and data integrity, update
affected docs and examples, and remove temporary debugging code.

### 5. Validate locally
Run applicable checks above plus relevant static analysis, type checks, builds,
unit, integration, regression, end-to-end, coverage, performance and platform checks.

- Bugs require a regression test. Reproduce and show it failing before the fix
  where practical, then confirm it passes.
- Exercise new features with normal, invalid and boundary inputs, failure paths
  and existing integrations.
- Measure performance against a baseline with comparable inputs on equivalent
  hardware. Check correctness and resource use.
- Investigate unexpected failures, distinguish baseline defects from regressions,
  fix introduced failures and rerun affected checks. Report skipped, unavailable
  and unsuccessful checks accurately.

### 6. Self-review
Inspect the complete diff against acceptance criteria. Check for unintended behavior,
unrelated files, secrets, missing tests or docs and incorrect generated output.
Run `git diff --check` and correct problems before committing.

### 7. Commit and push
Stage only task files. Write meaningful commits following project conventions
and sign when configured or required. Atlas PR privacy tests require SSH signatures
and check the approved noreply author identity. Verify your authorized Git setup
before committing. Push the feature branch and verify its commits on GitHub.

### 8. Open a pull request
Target main with a descriptive title and issue reference. Explain the problem,
solution, design decisions, validation, compatibility, risks and limitations.
Include performance measurements or visual demonstrations when relevant.

### 9. Obtain independent review
Run CI and review concurrently when practical. Request `@codex review` unless
Codex is already reviewing the revision or has completed it. Avoid duplicates.
Wait for completed independent review of the latest pushed SHA. Self-review,
silence and timeouts never count.

Only if Codex is demonstrably unavailable, malfunctioning or out of tokens, use a
fresh independent cleanroom reviewer. Provide the original issue and criteria
without implementation conclusions. Require them to read applicable instructions,
the full diff, surrounding code and tests, independently assess correctness and
regressions, and report actionable findings. Record the fallback reason and results
in the PR.

### 10. Address every comment
Evaluate each human and automated comment independently. For valid findings,
understand and fix the problem, add regression coverage where applicable, rerun
validation, commit and push, then reply directly explaining the fix. For false
positives, verify behavior and reply directly with evidence. Resolve each thread
only after addressing it. Acknowledge general comments that cannot be resolved.

### 11. Repeat review
After every correction verify the remote PR head, request fresh review unless already running, wait for
completion and repeat the response and resolution cycle until the latest revision
is independently reviewed and all findings addressed.

### 12. Require green CI/CD
Monitor all applicable checks through success. Read failing logs, investigate flakes
before retrying, fix failures, revalidate and push corrections through review.
Never disable tests, weaken quality criteria or bypass required checks.

### 13. Recheck main and the merge gates
Immediately before merging, fetch remote main again and verify it is an ancestor
of the PR head. If main advances, integrate it carefully, resolve conflicts, rerun
appropriate local validation, push and require fresh review and green CI/CD again.
Repeat if another PR lands first. Confirm no conflicts, all comments answered,
findings addressed, resolvable threads closed, checks green, protections and required
approvals satisfied, and current head identical to the reviewed and tested SHA.

### 14. Squash and merge
Use GitHub's server-side squash merge into main via the UI, CLI or API with a
meaningful title and description. Never squash locally or push a local merge to
main. Never bypass branch protections or use administrative overrides. Confirm
GitHub reports the PR merged.

### 15. Verify
Record the squash SHA. Fetch main, confirm it contains that commit and inspect
the expected changes. Monitor applicable post-merge CI/CD through success.
Investigate and address failures through this workflow. Verify deployments before
claiming success and never trigger additional deployments outside scope.

### 16. Close the issue
After verification, post the cause if relevant, what changed and how it works,
validation results, behavioral or performance effects, merged PR link, squash
SHA and follow-ups. Close the issue and verify closure. Still post the summary
and verify state if GitHub closed it automatically.

### 17. Definition of Done
Require evidence for every applicable step before declaring completion.

- [ ] Issue identified and claimed, branch synchronized, implementation and criteria complete.
- [ ] Tests and docs updated as needed, local validation passed and full diff self-reviewed.
- [ ] Changes committed, pushed and linked by PR. Latest head independently reviewed,
      all findings addressed, every comment answered and applicable threads resolved.
- [ ] CI/CD green, current main included, required approvals met and GitHub squash verified on main.
- [ ] Post-merge checks passed, issue updated and closed, final report delivered.

### 18. Own delivery
Within authorization, decide routine matters independently and continue through
all stages, including pending reviews, corrections, monitoring timeouts and merge
readiness. Resume monitoring after timeouts. If genuinely blocked, state what is
complete, the blocker, attempts, remaining work and required intervention. Never
present partial results as complete.

### 19. Report
Give the issue and PR URLs, changes, validation results, independent review outcome,
findings and resolutions, CI/CD status, squash SHA, merge verification, issue
closure and remaining limitations or follow-ups.

**Appz4Fun engineering principle.** Own this entire lifecycle through verified
delivery and documented issue closure across all projects, languages and sizes.

<!-- oxide:start -->
## Design system (Oxide)

This project is part of [Appz4Fun](https://github.com/Appz4Fun) and follows its shared design system,
**[Oxide](https://appz4fun.github.io/design-system.html)**. Every docs site, README, web UI, picture and diagram here uses it.
This section is generated by `tools/agents_section.py` in
[Appz4Fun/appz4fun.github.io](https://github.com/Appz4Fun/appz4fun.github.io), so change it there, not here.

- **Identity:** product id `atlas`, metal **Chromium**. The accent is `#566810` in the light theme
  and `#bfd36a` in the dark theme. Use it only for links, the primary action and this product's mark.
- **Base palette:** paper `#f7f4ef` / `#12100e`, surface `#ffffff` / `#1b1714`, ink `#1c1916` / `#f1eae2`,
  muted `#5c534b` / `#b3a79b`, lines `#e4dcd2` / `#352e28` (light / dark).
- **State colors mean the same in every product:** patina `#1d6f60` / `#6cc9b4` healthy or done, steel
  `#3d5a73` / `#9ab8d1` note or reference, amber `#8a5a00` / `#e3b45a` needs attention, ember `#b02a1f` /
  `#f2867a` failure or danger. Don't use the product accent for state, and don't add other accent colors.
- **Contrast:** every text color must pass WCAG AA (4.5:1) on its background in both light and dark themes.
- **Web pages and docs sites:** link `https://appz4fun.github.io/oxide/oxide.css` and set `data-product="atlas"` on `<html>`.
  Use `var(--accent)`, `var(--accent-soft)` and the semantic tokens instead of hard-coded hex values. On MkDocs
  Material or VitePress, set the theme's primary/brand color to the accent pair above instead of a stock palette.
- **Type and shape:** the system font stack for text and `ui-monospace` for labels, eyebrows, tags and code.
  Radius 10 px for panels and 6 px for controls, 1 px borders, and shadows only on hover or floating panels.
- **Mark:** the hexagon glyph at `https://appz4fun.github.io/assets/glyphs/atlas.svg` (`atlas-dark.svg` on dark backgrounds).
  Use it as the favicon and masthead logo. Don't redraw it or invent a new logo.
- **README:** the product card is `https://appz4fun.github.io/assets/cards/atlas-light.svg` and `-dark.svg` (small). Embed it with
  `<picture>` and `width="49%"` as shown in the design-system docs. Color shields with the light accent,
  for example `https://img.shields.io/badge/docs-site-566810`.
- **Diagrams:** Mermaid `classDef`s and charts use the accent for the main path, the state colors for outcomes
  and muted ink for everything else.
- **Writing:** plain and functional, using GitHub alert syntax (`> [!NOTE]`, `> [!WARNING]`) for callouts.
- **Changing the name, tagline, metal or card:** edit `oxide/products.json` in Appz4Fun/appz4fun.github.io and
  run `python3 tools/build.py`. It regenerates the cards, CSS and org READMEs, and fails on AA contrast.
<!-- oxide:end -->
