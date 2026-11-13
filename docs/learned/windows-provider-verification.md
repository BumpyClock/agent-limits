# Windows provider verification

## User-visible fixes

- Summary pills have distinct GPUI parent IDs. The Windows live test reproduced a duplicate accessibility-node crash with multiple pills before this fix.
- Claude CLI sessions retain the PTY master until shutdown. In portable-pty 0.8.1, Windows reader and writer clones own pipe handles, not the pseudoconsole. Dropping both master and slave closes the pseudoconsole while the probe still needs it.
- Claude's probe-directory trust dialog recognizes both the Windows `>` selection marker and `❯`. The Windows live probe reached this dialog after the terminal-lifetime fix but could not select the affirmative option with the previous parser.

## Lifecycle contract

`ClaudePtySession` owns the child, terminal master, and reader thread. Shutdown stops the child, closes the terminal, then joins the reader. Its `Drop` path uses the same order. Closing the terminal before joining lets the Windows blocking reader reach EOF.

The `pty_session_remains_alive_until_shutdown` regression uses the platform shell to return a marker after session construction. The command text does not contain the complete marker, so terminal input echo cannot satisfy the assertion. The test also checks that the child remains alive until explicit shutdown. No provider credentials are needed.

On Ivory, this regression failed before the lifetime fix with `ProcessExited("")` and passed after recompilation with the fix. The reader also completed shutdown. `trust_dialog_keys_follow_selected_option` covers moving from the Windows negative option to the affirmative option and then confirming it.

Run the focused regression with `cargo test -p agent_stats_core --locked pty_session_remains_alive_until_shutdown`. Run repository gates with `./scripts/clippy` and `cargo test --workspace --locked`. Windows uses Git Bash for the clippy wrapper.

## Portable fixtures

Path suffix assertions use `Path`, PATH fixtures use `join_paths`, and the historical timezone oracle uses PowerShell on Windows. The Antigravity redirect fixture consumes the full request before closing its socket, avoiding a reset from unread request bytes.

## Native verification on 2026-11-13

On Ivory, rebuilding the core and CLI before running `agent_stats_cli.exe usage --provider claude --source cli --json` returned exit code 0, no provider error, and weekly usage of 14%. Session usage and weekly reset/window details were absent. This verifies live retrieval, not completeness of every quota field. The user configuration and credentials were preserved; the existing GUI was not restarted for this probe.

Windows Claude tests passed with 67 passed and one live-only test ignored. Strict clippy and `git diff --check` passed. The earlier full Windows workspace run passed 525 tests before adding the lifetime regression. macOS workspace tests passed with 77 app, 11 CLI, and 457 core tests after the lifetime fix; Claude tests and strict clippy were rerun after the marker fix.
