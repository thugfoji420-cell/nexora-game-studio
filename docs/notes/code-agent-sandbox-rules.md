# Code agent sandbox rules

The code agent's write/execution boundary, recorded as the contracts the code
actually enforces — not aspirations. Three layers carry the rules: the request
and tool gates in the run loop ([src-tauri/src/code_agent.rs](../../src-tauri/src/code_agent.rs)),
the shared path boundary ([src-tauri/src/workspace_files.rs](../../src-tauri/src/workspace_files.rs),
used by the agent *and* the legacy code-file commands), and the tool-call
parser ([src-tauri/src/code_agent_protocol.rs](../../src-tauri/src/code_agent_protocol.rs)).
Standing caveat, stated in both modules: **this is not an OS sandbox** — it is
a checked, bounded, auditable boundary against mistakes and prompt-injected
content, not against a hostile local process.

Run the guards with:

```bash
npm run test:rust      # cargo test --lib through scripts/fix_test_manifest.py
npm run test:rust:all  # + the workspace_boundary integration target
```

## Rule 1 — The project root is the only writable directory

**Contract** (`validate_relative` + `resolve` in workspace_files.rs;
`resolve_under` applies the same boundary on the agent side):

- Relative paths only, ≤1024 chars, `\` normalized to `/`. Traversal (`..`),
  absolute (`/a.ts`), drive-relative (`C:a.ts`, `C:/a.ts`) and UNC
  (`\\server\a.ts`) paths are all rejected.
- Per-component rejects: empty parts, hidden parts (leading `.` — this covers
  `.env.json`, `.git/config.json`, `.vscode/tasks.json`), trailing dot/space,
  control characters, and `:*?\"<>|` — the `:` rule also blocks Windows
  alternate data streams (`a.ts:stream`). Windows device names are refused:
  `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`.
- Name deny-list: `node_modules`, `target`, `nexora.project.json`,
  `credentials.json`, `secrets.json`, `service-account.json`, plus every
  `secrets.*` / `credentials.*` name.
- Extension allow-list only (`CODE_EXTENSIONS`) — binaries (`.glb`, `.png`)
  are rejected even if every path rule passes.
- `resolve` canonicalizes the root (dunce), then walks **every existing
  ancestor** with `symlink_metadata` and rejects any symlink, junction or
  other reparse point (Windows attribute `0x400`, so junctions included, not
  just symlinks). The post-canonical form must still start with the root.
  Missing descendants are allowed — that is how new nested files are created
  — but only missing ones.

**Regression guards:** `workspace_files::tests::rejects_cross_platform_escapes_secrets_and_control_files`,
`workspace_files::tests::rejects_windows_junction_ancestors` (creates a real
`mklink /J`), `workspace_files::tests::rejects_symlink_ancestors_and_files`
(unix), `code_agent::tests::resolve_under_rejects_traversal`,
`code_agent::tests::resolve_under_strips_windows_separators`,
`code_agent::tests::resolve_under_accepts_nested_relative_paths`,
`code_agent::tests::extension_whitelist_excludes_binaries`.

## Rule 2 — Writes are atomic, bounded and hardlink-safe

**Contract** (`workspace_files::write`): content must be non-empty and ≤512 KiB
(`MAX_WRITE_BYTES`); parent directories are created and then the target path
is **re-resolved** (closing the create-then-check gap); the write goes to an
exclusive temp file (`.nexora-write-<uuid>.tmp`, `create_new`), `sync_all`,
then a same-directory atomic rename. A failed write removes its temp. Atomic
replacement is what makes writes hardlink-safe: the old inode is swapped out,
so a hardlinked file's source elsewhere is never modified in place. Reads are
bounded and reject over-size files outright rather than truncating mid-UTF-8.

**Regression guards:**
`workspace_files::tests::creates_new_nested_files_and_replaces_existing_files`,
`workspace_files::tests::replacing_a_hardlink_does_not_modify_its_source`.

## Rule 3 — Read-only by default; writes are the user's decision

**Contract** (`CodeAgentRequest` and the `write_files` gate): `allowWrites`
serde-defaults to `false` and is "explicit user opt-in, never supplied by the
model". In read-only mode every proposed write is rejected with *"Read-only
mode: ask the user to enable project edits."* `expectedProjectId` must match
the UI's current project, so a stale dashboard cannot drive edits; one run at
a time (semaphore) with a run-scoped cancellation id. Cancellation and
`execution_enabled()` are checked before every step and again before applying
model output and before each file write — a stopped run never calls the
provider again and never writes.

**Regression guards:** `code_agent::tests::request_defaults_to_read_only`,
`code_agent::tests::read_only_run_cannot_modify_files_and_budget_is_enforced`,
`code_agent::tests::cancelled_run_never_calls_provider_or_writes`.

## Rule 4 — Nothing is executed

**Contract** (design rule 6 of the module): *no host commands and no generated
code are ever executed.* The agent path spawns no processes at all — the
earlier PATH-resolved Python/Node checkers (inherited environment, no
timeout) were deleted, not sandboxed. Validation is in-process only:
`syntax_check` parses JSON in-process — `Some("")` is pass, `Some(error)`
rejects the write and feeds the error back to the model to self-correct.
Every other language returns `None`, which is recorded as **unchecked, not
passed** in the file-write audit row (`syntax_checked = 0`). No shell, no
telemetry; the only network call is the user-configured LLM (local by
default). File contents returned to the model are labeled untrusted data, not
instructions.

**Regression guards:** `code_agent::tests::syntax_check_known_good_json`,
`code_agent::tests::syntax_check_returns_some_error_for_bad_json`,
`code_agent::tests::invalid_json_is_not_written_and_cannot_finalize_as_success`.

## Rule 5 — Everything is bounded

**Contract:** `MAX_STEPS = 8`, shared across the whole provider fallback
chain — fallback cannot reset the budget. Five-minute run budget ("Run
exceeded the five-minute time budget; partial progress saved."), 120-second
model timeout per step (clamped to the remaining budget), 16 KiB per context
file (`MAX_CONTEXT_BYTES_PER_FILE`) and ≤12 files per call
(`MAX_CONTEXT_FILES`), 2,000 output tokens per step, 32 KiB task text,
512 KiB per write. Unresolved file errors block success: `finalize` refuses
while errors are outstanding ("Unresolved file errors: …"), so a run cannot
claim success over failed writes.

**Regression guards:** `code_agent::tests::read_only_run_cannot_modify_files_and_budget_is_enforced`,
`code_agent::tests::followup_turn_lists_pending_errors`,
`code_agent::tests::invalid_json_is_not_written_and_cannot_finalize_as_success`,
`code_agent::tests::loop_creates_a_new_file_and_sends_task_with_focus_files`.

## Rule 6 — Every action lands on the audit trail

**Contract:** every run, step and file write is persisted to project SQLite —
`code_agent_runs`, `code_agent_steps`, `code_agent_file_writes` (per file:
bytes written, `syntax_checked`, `syntax_check_passed`, `syntax_error`) — so
the user can replay exactly what happened. Result status is one of
`succeeded` / `failed` / `cancelled` / `needs_input`; a resolved IPC promise
is never treated as success.

**Regression guard:** `code_agent::tests::insert_and_finalize_run_persists_audit_trail`.

## Protocol layer — exactly one tool call per response

The parser (code_agent_protocol.rs) extracts balanced JSON objects with
string/escape handling under bounded candidate and response sizes, skips
malformed leading prose without discarding a valid call, and accepts **exactly
one** valid typed call — multiple valid calls are rejected.

**Regression guards** (the `workspace_boundary` integration target):
`code_agent_protocol::tests::enforces_response_size_and_candidate_count`,
`code_agent_protocol::tests::rejects_multiple_valid_calls_and_partial_trailing_objects`,
`code_agent_protocol::tests::skips_malformed_prose_object_without_discarding_valid_call`,
`code_agent_protocol::tests::ignores_braces_and_escaped_quotes_in_strings_and_preserves_unicode`.

## Known gaps / open discrepancies

- **Not an OS sandbox, by design.** A hostile local process swapping ancestors
  between check and use (TOCTOU) is out of scope, and secrets embedded in an
  otherwise-allowed source file are not recognized. Real isolation needs
  handle-relative no-follow file APIs or an OS-isolated execution workspace.
- **Permission is per run, not per diff.** Once `allowWrites` is on, any
  allowed path may be rewritten for the rest of the run; there is no diff
  approval, checkpoint, rollback, or conflict check against external edits.
- **Extension lists have drifted.** The shared boundary's `CODE_EXTENSIONS`
  allows `lua` and `sh`; the agent's own list stops at `sql`, so the agent
  refuses to write shell scripts while manual code-file commands can. That is
  plausibly deliberate hardening (no script generation), but it is not
  documented at either call site — decide which side is right before
  "fixing" the lists to match.
- **Stop is observed between steps.** A small synchronous file write already
  in progress completes before cancellation takes effect (one file at most).
