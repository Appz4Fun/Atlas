# Atlas contributor guide

Atlas is a Rust Usenet indexer. Start at `src/main.rs` for CLI dispatch and `src/app.rs` for native
startup and retired commands. Follow the path affected by your change.

- `src/bg_indexer.rs` schedules group work. `src/nntp.rs` pools connections per provider.
  Live yEnc payloads use `nntp_rs::yenc_simd::LineDecoder`.
  Keep overview article numbers scoped to provider and group.
  `src/indexer.rs`, `src/parser.rs` and `src/naming/` turn overviews into catalogue data.
- `src/pg/` owns PostgreSQL migrations and native reads and writes. Check
  `docs/POSTGRES_FRONTDOORS.md` and `docs/postgresql-outages.md` before changing startup or retries.
- `src/web.rs` serves the UI. Check `src/api.rs` and `src/nzb.rs` for Newznab and NZB contracts.
  Keep configuration, CLI help, `config.example.toml` and `README.md` consistent with runtime behavior.
- Follow surrounding `Result` propagation and `ui::warn` / `ui::error` conventions. Preserve actionable
  context without logging credentials, provider payloads or connection strings. Keep personal names,
  host paths, internal infrastructure, machine settings and secrets out of files, commits and GitHub posts.
- Regenerate `src/ptt/rules.rs` via `scripts/gen_ptt.py` and imported tables in `data/` via their
  converters in `scripts/`. Review generated diffs and parity fixtures. Never hand-edit generated rules,
  Cargo lockfiles or the managed Oxide block. Keep `CLAUDE.md` importing this file.

## Setup and validation

Use Git and rustup. Run `rustup toolchain install` from the root for Rust 1.100.0, edition 2024,
rustfmt and Clippy. Use authorized read access to the pinned private Git dependencies (`nntp-rs`,
`par-rs` and `zipfast`). Run `cargo fetch --locked` at the root.
Use `nntp_rs::xover` via the `xover-engine` feature on the single `nntp-rs` dependency.
The standalone overview engine checks run in that repository.
Keep revisions and each crate's lockfile in sync on deliberate dependency updates. Preserve the
`vendor/tiny_http` request-drain and response patch.

Set `ATLAS_HOME` to a disposable directory before running Atlas. Cargo defaults it to the checkout
via `.cargo/config.toml`. See `src/paths.rs` for standalone and legacy locations. Use
`config.example.toml` as a template. Use mocks and fixtures in `tests/common/` and `tests/fixtures/`.
Get explicit authorization for live provider checks (including `--selftest`), paid API calls,
production data changes, restores, replay, destructive maintenance, releases and deployments.

- **Fast checks** — `cargo fmt --check` and `cargo check --locked`. For targeted tests use
  `cargo test --locked --test date_search` or `cargo test --locked --test pg_only_frontdoors`.
  Verify the expected tests actually ran.
- **Full CI** — follow `.github/workflows/ci.yml`. Run `cargo fmt --check`,
  `cargo clippy --all-targets --locked -- -D warnings` and `cargo test --locked --no-fail-fast`
  at the root.
- **PostgreSQL integration** — before the root suite, set `ATLAS_PG_TEST_URL` to a disposable
  PostgreSQL 18 database with schema creation rights. Follow the Linux job's lock and connection
  settings. Never apply its reduced durability settings to persistent data. Tests can return early
  without this variable, including on macOS. Also run the two Linux-only serial `--ignored` commands
  in that workflow for worker assets and catalogue reads/NZB generation. Keep their exact filters.
- **Build and performance** — `cargo build --release --locked` or `just build-no-ac3` for the
  variant without AC-3/E-AC-3 audio prints. Use `cargo run --release --locked --example bench_filters`
  for ingest filters.

## Persistent Web UI Footer & Attribution Rule

Every full HTML page served by the Web UI (`src/web.rs` via `page()`) **must** include a small persistent footer (`<footer class="site-footer">`) populated at compile time (`build.rs`) with:

- **Edition & Authors:** `Atlas - Rust Edition. Authored by: [Eraxty](https://github.com/Eraxty) & [xbmc4lyfe](https://github.com/xbmc4lyfe)`
- **Version & Commit:** `Version: <latest Rust git tag or v0.0.0.1 if untagged> · last git commit: [<7-char short SHA>](https://github.com/Appz4Fun/Atlas/commit/<full SHA>)`
- **Copyright & License:** `© <compile-time year> · License: [GPL v3 (GNU General Public License v3.0)](https://www.gnu.org/licenses/gpl-3.0.txt)`
- **Toolchain & Build Timestamp:** `Rust Version: <compiled rustc version> · Compilation Date: <UTC compilation timestamp>`
- **Patreon Support Link:** `Donate to my Patreon to help with AI token cost and get prioritized features and personal support:` with a badge/link to `https://www.patreon.com/cw/xbmc4lyfe`

Keep equivalent attribution, build/version info, and a prominent Patreon support callout (`https://www.patreon.com/cw/xbmc4lyfe`) in `README.md`.

## Data Folder (`~/.atlas` or `ATLAS_HOME`)

Atlas stores its catalogue in PostgreSQL only (`[storage]` in `config.toml`). The SQLite catalogue is retired: the
main header database, the release shards and their frozen files, and the `raw`, `predb`, `media`, `details` and `xref`
sidecars (`atlas.db`, `atlas.s{N}.db`, `atlas.s{N}.frozen.db`, `atlas.raw.db`, `atlas.predb.db`, `atlas.media.db`,
`atlas.details.db`, `atlas.xref.db`, with their `-wal`/`-shm` files and cursor files) are never opened, and the
commands that worked on them (`--reset-shards`, `--replay-raw-predb`, `--convert`, `--compact`, `--import-main` and the
rest listed in `src/app.rs`) are refused. Native code paths must not create any of those files; tests check this.

What the data folder still holds and Atlas still uses:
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

With `remux_tiers_only` enabled, positive article windows are capped at 48 hours and headers at eight.
Unlimited windows become eight hours. Shorter windows still apply. PostgreSQL catalogue
retention is independent. Check `tests/rolling_retention.rs` for expiry changes and verify
that tier filtering precedes counts and pagination.

## Code Review Rules

Report concrete regressions with the triggering input, affected path, impact and missing test.
Prioritize data loss, security and user-visible failures.

- Flag cursor advancement before durable saves, duplicate writes after a lost commit reply, or
  cross-catalogue queries that escape the selected schema. Check migration ordering, upgrade
  compatibility and replay safety under `Pool::with_retry`. Require fresh ownership after session
  loss and reject replay of the old attempt. A still needs a public release association before
  serving it, even when its file and receipt exist.
- Flag reopening retired stores, expiry that strands live references, or publishing segment
  indexes before their data. Check interrupted writes, restart, concurrent readers and sweeps.
- Trace NNTP dot termination, dot unstuffing, split CRLF, size limits, CRC errors and the
  next pipelined reply through timeouts and cancellation.
  Flag returning a desynchronized connection to a pool, leaking permits or blocking shutdown.
  Check scalar parity and CPU feature guards before accepting SIMD paths.
- Flag whole-index copies per lookup, unbounded body buffering, retries that spin during outages
  and locks held across slow provider I/O. Ask for representative measurements on hot paths.
- Check Newznab authentication, escaping of provider metadata in HTML and XML, stable pagination
  and NZB segment ordering. Flag leaked API keys, broken clients, missing footers, unreadable
  tables or controls inaccessible by keyboard or lacking contrast in either Oxide theme.
- Flag tests that silently lose their PostgreSQL coverage, weakened parity assertions, missing
  independent crate checks or native-only release binaries. Protect self-hosted runner labels,
  the same-repository and `xbmc4lyfe` author/actor/trigger checks, full PR head history and
  removal of temporary dependency keys before builds. Never expose private sources via caches.

## Development Workflow and Definition of Done

Apply the Appz4Fun lifecycle to every repository change, including docs, dependencies, fixes,
features, refactors and performance work. Respect explicit narrower scope such as local-only,
review-only, no merge or no deployment. Within authorization own delivery end to end. Decide
routine matters independently and continue through waits, corrections and verification.

1. **Claim before implementation.** Search GitHub issues, existing work, branches and PRs.
   Coordinate with the current owner and avoid duplication. Reuse an appropriate issue or create
   one with a meaningful title, problem, expected behavior, acceptance criteria and reproduction
   steps for bugs where applicable. Comment that you are working on it. Claim only the current
   queue item and reference it throughout delivery.
2. **Start current.** Inspect `git status`, preserve all unrelated and uncommitted work, fetch
   origin and create a dedicated branch following repository naming conventions from the latest
   `origin/main`. Isolate concurrent or unrelated work in a separate worktree. Never interfere
   with another contributor's branch or push development changes directly to main.
3. **Plan and implement.** Check acceptance criteria against the implementation, tests, downstream
   dependencies and compatibility risks. For complex work plan implementation and validation first.
   Fix the root cause. Follow existing architecture and conventions with straightforward, maintainable
   production code. Avoid unrelated refactors and unnecessary dependencies. Preserve compatibility
   unless a break is explicitly authorized. Handle edge cases and failures, preserve observability,
   privacy, security and data integrity, update affected docs and examples and remove debug code.
4. **Validate changes.** Run applicable formatting, lint, static and type checks, builds, unit,
   integration, end-to-end, regression, coverage, platform and performance checks above or in the
   affected component. Add or update tests. For bugs reproduce and show the regression test failing
   before the fix where practical, then passing. Test features with normal, invalid, boundary and
   failure inputs and existing integrations. For performance compare baseline and candidate with
   equivalent hardware and inputs, measure improvement and check correctness and resource use.
   Investigate unexpected failures, distinguish pre-existing problems, fix regressions and rerun
   affected checks. Report skipped, unavailable and failed checks accurately.
5. **Self-review before committing.** Read the entire diff against acceptance criteria. Check for
   unintended behavior, unrelated files, sensitive data, generated artifacts and missing tests or
   documentation. Run `git diff --check` and correct issues. Stage only task changes.
6. **Commit and publish.** Use descriptive messages following repository conventions. Only the maintainer authorized
   to use the following identity and key may publish these branches. Author each branch commit
   as `xbmc4lyfe <273732874+xbmc4lyfe@users.noreply.github.com>` and SSH-sign it
   with ED25519 (`git commit -S`). After every commit, including rewrites, run
   `cargo test --locked --test privacy_guardrails` with real Git history and `origin/main`.
   Require success before pushing. Push the branch to GitHub and verify the expected remote commits
   and head. Never overwrite anyone else's work.
7. **Open a focused PR to main.** Use a descriptive title and link the issue. Explain the problem,
   implementation, architectural decisions, validation, compatibility and remaining risks. Include
   measurements for performance work and screenshots or demos for visual changes.
8. **Obtain independent review.** Request Codex review on the published head unless automatic or
   existing review already covers it or is running. Avoid duplicate requests. Run review and CI
   concurrently when practical. Wait for completed review and verify the exact SHA. Self-review,
   timeouts and silence never count. Only if Codex is demonstrably unavailable, malfunctioning or
   out of tokens, use an independent cleanroom reviewer in a fresh context. Give them the original
   issue and criteria. Have them read applicable instructions, inspect the full changes, surrounding
   code and tests, independently assess correctness and regressions and report actionable findings
   without the implementer's conclusions. Record the fallback reason and results in the PR.
9. **Address every human and automated comment.** Investigate each. Fix valid findings, add
   regression coverage where applicable, revalidate, commit and push, then reply directly explaining
   the fix. Verify disputed behavior and reply with supporting evidence. Resolve each thread only
   after addressing it. Acknowledge general comments even when GitHub offers no resolution control.
   After each push verify the remote head, obtain fresh independent review and repeat until the
   latest revision is reviewed, all findings addressed, all comments answered and all threads resolved.
10. **Require green CI/CD.** Monitor every applicable check to successful completion. Read actual
    failure logs, investigate flakiness instead of blind retries, fix causes, revalidate and push
    corrections through review. Resume after monitoring timeouts. Never weaken tests, skip required
    checks or bypass protections or approvals.
11. **Recheck immediately before merge.** Fetch main immediately before merging. Require a
    conflict-free, mergeable PR, all comments answered, threads resolved, required approvals and
    protections satisfied, green CI and clean Codex review on the exact published head.
    If main advanced, you may keep that head only for unrelated changes. Compare both sides from
    the merge base with rename detection disabled. Require disjoint paths and check for cross-file
    interactions, including API, dependency, build and deployment changes. Use `git merge-tree
    --write-tree` to compute the combined tree. Verify its full binary diff from fresh main matches
    the reviewed diff from the merge base byte for byte. Record both SHAs and the expected tree.
    Recheck both refs and all gates before GitHub squash with `--match-head-commit` set to the
    reviewed SHA. If either ref moves, restart verification. If paths overlap, changes interact,
    protection requires a current branch or any evidence is uncertain, update the branch, resolve
    conflicts, rerun validation, push and repeat review and CI. For this exception, after
    merging, verify the squash parent and tree against the recorded main and combined tree. Stop
    and investigate any mismatch before claiming delivery.
12. **Squash through GitHub.** Use server-side Squash and merge into main via GitHub UI, API or CLI
    with a meaningful title and description. Never squash locally, push a local merge to main or
    use administrative overrides. Confirm GitHub reports the PR merged.
13. **Verify delivery.** Record the squash SHA, fetch remote main and verify the commit, GitHub
    signature and expected content there. Monitor applicable post-merge workflows through success.
    Investigate and address failures through this workflow. Do not initiate extra deployments
    outside scope or claim deployment without verifying it.
14. **Close the issue.** Even after automatic closure, comment on the original issue with the
    change, cause where relevant, how it works, validation results, behavior or performance impact,
    PR link, squash SHA and follow-ups. Close it after verification and confirm closed status.

### Definition of Done

Check every applicable item before declaring delivery complete.

- [ ] Issue identified and claimed by comment. Dedicated branch started from current main.
- [ ] Implementation and acceptance criteria complete. Tests and docs updated as needed.
- [ ] Validation passed and entire diff self-reviewed. Commits pushed and PR linked.
- [ ] Latest head independently reviewed. Findings addressed, comments answered and threads resolved.
- [ ] Latest main included or verified under step 11. CI/CD, protections and approvals pass.
- [ ] GitHub squash merged, SHA and changes verified on remote main and post-merge checks passed.
- [ ] Completion posted and issue confirmed closed.
- [ ] Final report delivered with issue and PR URLs, changes, tests and results, independent review
      outcome, findings and resolutions, CI/CD status, squash SHA, merge verification, issue status
      and remaining limitations or follow-ups.

If genuinely blocked, report completed work, the blocker, attempts, remaining work and required
intervention. Keep ownership through routine waits and never report incomplete work as done.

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
