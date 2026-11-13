# Local usage history and reset credits

The Codex and Claude menu sections expose **Cost**. The flyout shows daily cost or token totals for the last 31 local calendar days, including today. Summary rows show today, the whole range, and the latest session within that range. Hover a bar to inspect its day.

These are estimated API-equivalent costs, not subscription charges. Unknown models keep their token totals. Their cost is shown as unavailable, or with a `+` when a total also includes priced models. Unreadable files or malformed usage records mark the history as partial.

## Local sources

- Codex reads JSONL files under `$CODEX_HOME/sessions` and `$CODEX_HOME/archived_sessions`. The default root is `~/.codex`.
- Claude reads JSONL files under `$CLAUDE_CONFIG_DIR/projects`. The default root is `~/.claude`.
- The scanner reads local files only. It does not upload session contents or change credentials.
- Unchanged files reuse an in-memory cache backed by `agent-stats/local-usage-<provider>.json` in the platform cache directory. The app and later CLI invocations can reuse it. Each scan discovers new files and rereads changed files. Invalid cache files are rebuilt from the source logs.
- Cached usage events older than 32 days are pruned. The extra day beyond the chart range covers local timezone boundaries. File timestamps decide whether to reread a file, not whether its events belong in the chart. Requests for an earlier retained range rebuild the cache.
- Codex cumulative counters and request-ledger mirrors are reconciled across all discovered files, including asymmetric active and archived copies. Repeated Claude message/request records are deduplicated. Codex and Claude scans use separate cache locks.

The UI and CLI share `crates/agent_stats_core/src/cost_history.rs`. Its child modules own provider parsing, cache persistence and reconciliation, and pricing. `cost_history/pricing.rs` owns the dated model rates and tier rules. Each event is priced once before its daily, model, session, and overall totals are accumulated. Updating rates requires reviewing the provider's published rates and the pricing regression cases.

## CLI

```sh
cargo run -p agent_stats_cli -- cost --provider codex
cargo run -p agent_stats_cli -- cost --provider claude --json --pretty
```

JSON includes daily totals, model totals, token categories, unpriced request counts, and file-read diagnostics. Only Codex and Claude local histories are supported.

## Codex limit reset credits

Native OAuth usage retrieval also requests the account's reset-credit inventory. The menu and provider settings show available credits and expiries. Used, redeeming, and expired credits do not appear as available. This is read-only. Agent Stats does not redeem credits.

The optional request uses the same account-scoped OAuth context as usage retrieval. Its failure does not discard ordinary usage. `usage --no-credits` skips the optional request. A missing inventory is distinct from a successful response containing zero available credits.

## Verification

Regression tests cover counter resets, cross-file mirrored records, asymmetric session copies, repeated responses, cache pricing, unknown models, changed local files, disk-cache reuse and retention, and reset-credit filtering. Run `cargo test --workspace --locked` and `./scripts/clippy`.

On 2026-11-13, macOS workspace tests passed with 78 app tests, 11 CLI tests, and 467 core tests. One live-only core test was ignored. Strict clippy, formatting, and whitespace checks passed. Live Codex and Claude scans completed without malformed records. The native macOS check exercised Cost/Tokens switching and daily hover details, and confirmed three live Codex reset credits with expiry times. These checks do not establish complete CodexBar parity or native Windows validation of the new history flyout.

Boat Linux strict clippy and workspace tests also passed with the same test counts. The subsequent flyout height and date-label layout corrections were built, linted, and visually verified on macOS.

The review follow-up passed 559 macOS workspace tests (78 app, 11 CLI, 470 core), with one live-only core test ignored. Strict clippy, formatting, whitespace checks, and the workspace build passed. All 11 targeted `cost_history` tests passed. Live scans read 105 Codex files and 808 Claude files with no unreadable files or malformed records. A second CLI scan reused 103 of 105 Codex files and all 808 Claude files. The rebuilt application launched. The earlier Cost/Tokens switching and hover checks describe the pre-refactor UI build.

The same review follow-up passed all 559 tests on a clean Boat Linux sandbox, with one live-only core test ignored. Linux strict clippy passed. Native Windows tests were not rerun for this review follow-up.
