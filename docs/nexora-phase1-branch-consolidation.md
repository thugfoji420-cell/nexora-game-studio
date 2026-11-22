# Branch divergence — investigation and safe consolidation procedure

Status: **investigation only. No branch operation was performed.**
Date: 2026-11-22
Worktree: `C:\Users\Mak Tech\.freebuff\worktrees\84c82b25\nexora-game-studio`
Branch: `freebuff/hi-where-is-my-chat-history-gone-84c82b25-…-eb855f8d7055`
HEAD at analysis: `e547668` (Phase 1 commit adds one more)
Comparison target: `main` (`bc2d060`)

This document exists because the audit's blocker **B-07** cannot be resolved by
an implementation mission: consolidating branches changes what other people
build from, so it requires explicit owner authorization.

---

## 1. Measured divergence

| Fact | Value |
|---|---|
| Merge base | `80d159b1c2f72d6ff0cddd1d3faa201e51b942bb` |
| Commits unique to the worktree branch | **149** |
| Commits unique to `main` | **15** total / **14** non-merge |
| Files changed in both (conflict candidates) | **38** |
| Files changed only on `main` (vs merge base) | **71** |
| Fast-forward possible? | **No** — both sides have unique commits |

The branch is far ahead (149 commits: the whole asset factory, materials, video,
Smart Brain, audit and Phase 1). `main` carries 14 commits the branch does not
have, including the local-LLM work and chat-surface changes.

### 1.1 `main`-only commits (newest first)

```
bc2d060 feat(code-agent): wire local project coding agent into Studio Chat
3713b15 Hide To-dos/timeline + question echo for pure chat; premium glass timeline
ed0c2c9 Deterministic Roman-Urdu smalltalk replies — exact language mirror
9a569c6 Skip plan-interpreter + timeline for smalltalk; de-box replies; local-key check
34f17d5 Fix stale Active-model confirmation + Roman Urdu enforcement in chat
6201151 Add FreeBuff-style work timeline to Studio chat with live command reports
d3941c6 feat: drop the perpetual Working chip under chat replies
8f99441 feat: strict language mirroring in chat replies
b585208 feat: single unified chat — remove Agent/Codex/Midjourney mode pills
2eda683 fix: resolve live local endpoint on chat; persist Set Active immediately
6cb7ee5 feat: bundle real llama.cpp engine + guided offline-AI setup
17c8133 chore: align @tauri-apps/api with Rust tauri crate (2.12.3)
980345a feat: offline self-coding AI — new Local provider, no API key needed
99a4100 feat: major app-wide update — Sandbox v0.2.10
```

Note that several of these (`b585208` mode pills, `d3941c6` Working chip,
`6201151` timeline) touch the Dashboard that the branch has also rewritten in
`StudioChatPage.tsx`. That file is not in the 38-file conflict set only because
`git merge-tree` reports per-file conflicts; the semantic overlap is real and a
merge must be resolved by reading both versions, not by taking one side.

### 1.2 The 38 files changed on both sides

```
.gitignore
package-lock.json
package.json
src-tauri/Cargo.lock
src-tauri/Cargo.toml
src-tauri/blender/nexora_mesh_processor.py
src-tauri/src/asset_delivery.rs
src-tauri/src/blender_adapter.rs
src-tauri/src/hunyuan_generation.rs
src-tauri/src/image_generation.rs
src-tauri/src/jobs.rs
src-tauri/src/lib.rs
src-tauri/src/model3d_generation.rs
src-tauri/src/model3d_processing.rs
src-tauri/src/project.rs
src-tauri/src/providers.rs
src-tauri/src/runtime_manager.rs
src-tauri/src/settings.rs
src-tauri/src/source_normalization.rs
src-tauri/src/video_generation.rs
src-tauri/tauri.conf.json
src/App.tsx
src/components/StartupScreen.tsx
src/pages/AssetsPage.tsx
src/pages/HunyuanGeneratorPage.tsx
src/pages/Model3dGeneratorPage.tsx
src/pages/Model3dReviewPage.tsx
src/pages/ProvidersPage.tsx
src/pages/workspaces.test.ts
src/pages/workspaces.ts
src/services/assets.test.ts
src/services/assets.ts
src/services/hunyuanGeneration.test.ts
src/services/hunyuanGeneration.ts
src/services/model3dProcessing.ts
src/styles.css
src/types/core.ts
src/types/providers.ts
```

**Hard conflicts to expect:** `package-lock.json`, `src-tauri/Cargo.lock`
(regenerate, never hand-merge), `src/styles.css` (both sides append),
`src-tauri/src/lib.rs` and `jobs.rs` (both sides add commands/functions near each
other), `StudioChatPage.tsx` (semantic, as above).

### 1.3 Protected state and its risk

| Item | State | Risk |
|---|---|---|
| `stash@{0}` (`user-main-changes-before-freebuff-merge`) | intact, on `main` | **High.** It touches **50 files**, overlapping **48** files this branch changed and **44** files `main` changed. `git stash apply` after a merge will conflict almost everywhere. |
| 42 untracked porcelain entries / 68 files | untouched | Low: none of them appear in `main`'s changed-file list. |
| `main` branch | untouched | — |

The stash is the single most dangerous item in any consolidation. It is a
pre-merge snapshot of work that the branch has since superseded in many of the
same files; applying it wholesale would reintroduce code the branch replaced
(e.g. `openrouter.rs`, which the branch removed).

---

## 2. Recommended procedure (owner-authorized, not executed)

Do **not** run any of this in the current worktree. Use a disposable worktree so
the branch, `main`, the stash and the 68 untracked files are untouched.

1. **Freeze and back up.**
   - `git bundle create nexora-backup-<date>.bundle --all`
   - Record `git stash list` and `git rev-parse stash@{0}` in a note.
   - Confirm the current worktree is clean of tracked changes.
2. **Create a trial worktree from `main`.**
   - `git worktree add ../nexora-merge-trial main`
   - `cd ../nexora-merge-trial`
3. **Merge the branch there** (never force, never rebase):
   - `git merge --no-ff freebuff/hi-where-is-my-chat-history-gone-…`
4. **Resolve the 38 files deliberately.**
   - Lockfiles: delete and regenerate with `npm install` /
     `cargo update --workspace` — never hand-edit.
   - `styles.css`, `workspaces.ts`, `types/*`: keep both sides' additions.
   - `lib.rs`, `jobs.rs`, `project.rs`: keep both command sets and both
     migrations (the branch's migration numbers are higher; `main` has 014 which
     the branch already includes).
   - `StudioChatPage.tsx`: merge by behaviour — keep the branch's pipeline and
     consent card, port `main`'s chat-language/mode changes only where they do
     not delete branch features.
5. **Verify in the trial worktree.**
   - `npm ci`, `npx tsc --noEmit`, `npx vitest run`, `npm run test:rust`,
     `npm run secrets:check`, `npx tauri build --no-bundle`.
   - One live smoke run of the Dashboard.
6. **Owner review.** Open a pull request from the trial branch into `main`; the
   owner merges. Do not push `main` directly.
7. **Stash afterwards, never before.**
   - Export it without applying: `git stash show -p stash@{0} > user-changes.patch`
   - Re-apply hunks selectively against the merged tree, or drop it once the
     owner confirms its content is obsolete. Never `git stash pop` into a merge.
8. **Clean up** the trial worktree with `git worktree remove`.

### Why not rebase or force-push

The branch is shared history (149 commits, referenced by the audit and the
vision). Rebasing rewrites it and invalidates those references; force-pushing
would destroy the other side of the divergence. A merge preserves both.

---

## 3. Until consolidation happens

- Build, test and audit **this worktree only**.
- Treat `main` as an older application (0.2.11 vs 0.2.13) and never as the
  running build.
- Do not modify `main`, do not apply the stash, do not delete untracked files.

---

## 4. Confirmation

No merge, cherry-pick, rebase, branch switch, reset, force-push, push, stash
apply/pop or file deletion was performed for this document. The commands above
are a recommendation awaiting the owner's explicit authorization.
