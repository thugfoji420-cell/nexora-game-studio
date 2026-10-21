# Nexora Game Studio

**Local-first visual production studio: Prompt → Image Generation → Hunyuan3D → Blender Processing → Interactive Review → User Approval → Unity Delivery**

Nexora Game Studio is a Tauri 2 desktop application that provides a complete local-first pipeline for generating, processing, and delivering 3D assets into Unity projects. Built with a Rust backend and React/TypeScript frontend, it emphasizes privacy, offline capability, and free/local tooling over cloud dependencies.

## Vision

```
Prompt → Image Generation (A1111/ComfyUI) → Hunyuan3D (local) → Blender Cleanup/Repair/Optimization/LODs
                                                      ↓
                                              GLB Validation (Three.js Viewer)
                                                      ↓
                                              Interactive Review: Approve / Reject / Reprocess
                                                      ↓
                                              Approved-Only Unity Delivery (multi-project targets)
```

## Core Philosophy

- **Local-first / Free-first**: All AI runs locally via Automatic1111, ComfyUI, and Hunyuan3D. No mandatory cloud APIs, no API keys required for core workflow.
- **Privacy by design**: Assets never leave your machine unless you explicitly configure external providers.
- **Offline-capable**: Core pipeline works without internet after initial model downloads.
- **Deterministic & auditable**: SQLite project database tracks every job, asset, checksum, and provenance.

## Implemented Features

| Area | Status | Details |
|------|--------|---------|
| **Tauri 2 + Rust Backend** | ✅ Complete | Native desktop shell, secure IPC, system dialogs |
| **React 19 + TypeScript Frontend** | ✅ Complete | Vite, Three.js viewer, Vitest test suite (117 tests) |
| **SQLite Project Architecture** | ✅ Complete | 13 migrations, WAL mode, project-scoped databases |
| **Automatic1111 Integration** | ✅ Complete | txt2img/img2img, loopback-only enforcement, strict validation |
| **ComfyUI Integration** | ✅ Complete | Wan 2.1 video generation, history polling, managed asset promotion |
| **Hunyuan3D Integration** | ✅ Complete | Local model execution via CLI, capability-based provider registry |
| **Gemini Cloud Image Generation** | ✅ Complete | Nano Banana `cloud.gemini` txt2img, key-scoped model resolution, same-attempt 429 failover to offline A1111 |
| **Gemini Chat Provider** | ✅ Complete | `cloud.gemini.chat` LLM provider for Studio Chat and the code agent's fallback chain, health monitoring |
| **Blender Automated Processing** | ✅ Complete | Python mesh processor (cleanup, repair, optimize, LODs, GLB export) |
| **GLB Validation** | ✅ Complete | Structural validation, accessor/layout checks, animation counts |
| **Three.js Interactive 3D Viewer** | ✅ Complete | Orbit controls, wireframe toggle, LOD inspection, GLB drag-drop |
| **Approve / Reject / Reprocess Workflow** | ✅ Complete | Asset states: `staged` → `pending_review` → `approved`/`rejected` |
| **Local AI Runtime Manager** | ✅ Complete | Auto-discovery of A1111, ComfyUI, Hunyuan3D, Blender; health checks |
| **Multi-Project Unity Target Architecture** | ✅ Complete | Named targets, path validation, traversal protection |
| **Approved-Only Unity Delivery** | ✅ Complete | Atomic copy with manifest, checksum verification, idempotent |
| **Job Queue & Recovery** | ✅ Complete | Persistent queue, claim semantics, cancellation, retry bounds |
| **Provider Registry & Diagnostics** | ✅ Complete | Capability schema, compatibility matrix, health monitoring |
| **Studio Chat** | ✅ Complete | Multi-provider LLM chat (Gemini, OpenRouter, OpenAI-compatible, local llama.cpp/Ollama) driving pipeline intents (image, video, 3D, code), persisted history, Retry now |
| **Local Code Agent** | ✅ Complete | `read_files → write_files → finalize` tool loop (`ask_user` when blocked), one tool call per turn, project-root-only sandboxed writes, SQLite run audit trail, provider auto-fallback so a Gemini quota hit never breaks a run |
| **REA Integration (Reverse Engineer Anything)** | ✅ Complete | The code agent can understand how any app works via the local [`rea`](https://github.com/morluto/rea) CLI (JavaScript/Electron, .NET, Android APKs, Unity IL2CPP, Godot PCK, websites, native binaries) and rebuild the feature — every REA command stays approval-gated; install status on the Providers page |

## Work In Progress / Planned

- [ ] Unity Editor package for seamless asset import — **prototype in [`unity/com.nexora.asset-importer`](unity/com.nexora.asset-importer/)** (UPM package: auto-import of delivered assets + import verification + `.nexora/unity-import` status handoff; desktop-side write-back to `unity_deliveries` still pending)
- [ ] Hunyuan3D multi-GPU / batch optimization
- [ ] Advanced LOD generation presets per asset type
- [ ] Cloud provider adapters (optional, opt-in)
- [ ] Collaborative project sharing (future)

## Requirements

### Runtime Dependencies (User-Installed)

| Tool | Purpose | Minimum Version |
|------|---------|-----------------|
| **Automatic1111 WebUI** | Image generation (txt2img/img2img) | Any recent |
| **ComfyUI** | Video generation (Wan 2.1) | 0.33.0+ |
| **Hunyuan3D CLI** | 3D model generation from images | Tencent/Hunyuan3D-2 |
| **Blender** | Mesh processing, cleanup, LODs, GLB export | 4.0+ |
| **Unity** | Target game engine for delivery | 2022.3 LTS+ |

### Development Dependencies

- **Node.js** 20+ (LTS recommended)
- **Rust** 1.80+ (stable)
- **pnpm** or npm (for frontend)
- **Git**

> **Note**: Nexora does not bundle or auto-install AI runtimes. The Runtime Manager *detects* existing installations. You must install and configure A1111/ComfyUI/Hunyuan3D/Blender separately.

## Development Setup

```powershell
# Clone and enter
git clone <repository-url>
cd nexora-game-studio

# Frontend dependencies
npm install

# TypeScript type checking
npm run typecheck

# All tests: vitest (117) then patched Rust suite via the test:rust wrapper
npm test

# Rust backend checks
cd src-tauri && cargo check   # warnings expected for unused items
cd ..
# IMPORTANT (Windows): never run bare `cargo test` — the test-harness exes
# crash at load without the embedded SxS manifest (0xc0000139). The npm
# wrapper compiles, patches every harness exe with mt.exe, then runs cargo
# test. It is wired into `npm test` and `npm run ci`, so automation never
# touches bare cargo directly.
npm run test:rust             # patched `cargo test --lib` (264 unit tests)
npm run test:rust:all         # patched full `cargo test` (+ integration tests)

# Development server (hot reload)
npm run tauri dev

# Production build
npm run tauri build
```

### Useful Commands

| Command | Description |
|---------|-------------|
| `npm run typecheck` | Strict TypeScript compilation (no emit) |
| `npm test` | Vitest unit tests, then auto-patched Rust suite (`test:rust`) |
| `npm run test:js` | Vitest only (skip Rust when iterating on the frontend) |
| `npm run build` | TypeScript + Vite production build |
| `npm run tauri dev` | Tauri dev mode with Vite HMR |
| `npm run tauri build` | Full MSI/NSIS installer build |
| `cargo check` | Rust compile check (fast) |
| `npm run test:rust` | `fix_test_manifest.py --run -- --lib`: compile + mt.exe patch + `cargo test --lib` |
| `npm run test:rust:all` | Same wrapper, full `cargo test` (integration included) |
| `cargo clippy` | Linting (pedantic/nursery) |
| `npm run secrets:check` | Secret scan of every tracked file incl. `.env.example` — fails on real-looking keys |
| `npm run server` | Node service entry (loopback :4300, `/healthz`); Respan tracing activates when `RESPAN_API_KEY` is set |

## Architecture Overview

```
┌─────────────────────────────────────────────────────────────────┐
│                        Nexora Game Studio                       │
├─────────────────────────────────────────────────────────────────┤
│  Frontend (React 19 + TS + Three.js)                            │
│  ├── Pages: Projects, Assets, Generators, Jobs, Review,         │
│  │         Settings, Studio Chat, LLM Settings, Diagnostics     │
│  ├── Components: Model3dViewer, AssetVideoPreview, Sidebar      │
│  └── Services: Typed IPC wrappers for all backend commands      │
├─────────────────────────────────────────────────────────────────┤
│  Tauri 2 IPC Bridge (secure, capability-based)                  │
├─────────────────────────────────────────────────────────────────┤
│  Backend (Rust 2024 Edition)                                    │
│  ├── Project & Asset Management (SQLite + WAL)                  │
│  ├── Job Queue (persistent, recoverable, cancellable)           │
│  ├── Studio Chat (multi-provider LLM chat: Gemini, OpenAI,      │
│  │   Anthropic, Custom, local; ordered history, quota fallback) │
│  ├── Code Agent (plan → read_files → write_files → finalize;    │
│  │   project-root-sandboxed writes, SQLite run audit trail)     │
│  ├── Gemini Path (chat models + Nano Banana cloud images;       │
│  │   model-list health & diagnostics; 429 failover → A1111)     │
│  ├── Provider Registry (A1111, ComfyUI, Hunyuan3D, Blender,     │
│  │   cloud.gemini, cloud.gemini.chat) + health diagnostics      │
│  ├── Runtime Manager (discovery, health, capability matching)   │
│  ├── Image Generation (A1111 loopback HTTP, strict validation)  │
│  ├── Video Generation (ComfyUI history polling)                 │
│  ├── 3D Generation (Hunyuan3D CLI orchestration)                │
│  ├── 3D Import/Validation/Processing (GLB, Blender Python)      │
│  ├── Asset Delivery (Unity targets, atomic copy, manifests)     │
│  └── Settings & Hardware Detection (CIM/NVIDIA-SMI)             │
└─────────────────────────────────────────────────────────────────┘
```

### Data Flow

1. **Project Creation** → SQLite database + manifest.json in user-chosen directory
2. **Image Generation** → A1111 API → validated PNG/JPEG → managed asset (checksum, provenance)
3. **3D Generation** → Hunyuan3D CLI (image → GLB) → validation → managed asset
4. **3D Processing** → Blender Python (cleanup, repair, optimize, LODs) → validated GLB → managed asset
5. **Interactive Review** → Three.js viewer → user action (approve/reject/reprocess)
6. **Unity Delivery** → Approved assets only → atomic copy to Unity target → manifest.json

### Security Boundaries

- All AI provider URLs restricted to numeric loopback (127.0.0.1/::1), explicit port, no credentials
- File operations confined to project root (canonicalization + traversal checks)
- Unity delivery destinations validated against traversal
- No secrets in provider manifests (protocol is descriptor-only)
- Only internal mock providers can be enabled for testing

## Project Status

Maturity labels (Stable / Functional / Beta / Comprehensive) follow the rubric in [docs/maturity-rubric.md](docs/maturity-rubric.md).

| Component | Version | Maturity |
|-----------|---------|----------|
| Tauri Shell | 2.8.x | Stable |
| Frontend | React 19, Vite 7 | Stable |
| Backend | Rust 2024, Tauri 2 | Stable |
| Database Schema | 13 migrations | Stable |
| Test Coverage | 117 FE + 264 BE tests | Comprehensive |
| AI Provider Adapters | A1111, ComfyUI, Hunyuan3D, Gemini (cloud) | Functional |
| Image Failover & Rate-Limit Backoff | `cloud.gemini` → `local.a1111`, `2s × attempt` backoff | Stable |
| Studio Chat & Local Code Agent | LLM settings, Studio chat, llama.cpp code agent | Beta |
| Blender Processor | Python 3.10+ | Functional |
| Unity Delivery | File-system + manifest | Functional |

**Version**: 0.2.10 (pre-1.0, active development)

## Changelog

Release history accumulates in [CHANGELOG.md](CHANGELOG.md).

- **2026-10-14 — Rate-limit backoff fix (image jobs):** a provider 429 no longer burns retries back-to-back — attempts back off (`2s × attempt`) before re-queueing, and a `cloud.gemini` 429 now fails over to the offline `local.a1111` provider in the same attempt.

## Contributing

We welcome contributions! Please read our guidelines:

1. **Fork & branch** from `main`
2. **Run checks** before PR:
   ```powershell
   npm run ci             # every gate: secret scan, typecheck, tests, build,
                          # cargo check + clippy + rustfmt
   npm run test:rust:all   # optional deep pass: bare `cargo test` crashes on
                           # Windows without the mt.exe patch
   ```
3. **Follow conventions**:
   - Rust: `cargo fmt`, `cargo clippy -- -D warnings` (warnings allowed for WIP)
   - TypeScript: ESLint + Prettier (configured)
   - Commits: Conventional Commits (`feat:`, `fix:`, `refactor:`, `test:`, `docs:`)
4. **No secrets** in code or config — use `.env.example` for templates. `npm run secrets:check` (also the first stage of `npm run ci`) fails the build if a real-looking key lands in any tracked file
5. **Test locally** with real AI runtimes for integration paths

### Areas Needing Help

- Unity Editor package (C# / UPM)
- Additional 3D format support (FBX, USDZ)
- Accessibility improvements in viewer
- Documentation & tutorials
- Windows/Linux/macOS packaging verification

## License

**Apache License 2.0** — see [LICENSE](LICENSE) for full text.

```
Copyright 2026 Nexora

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy at http://www.apache.org/licenses/LICENSE-2.0
```

### Third-Party Notices

- Tauri, React, Three.js, rusqlite, serde, tokio, reqwest, and all transitive dependencies retain their respective licenses (MIT, Apache-2.0, BSD-3-Clause, etc.)
- Hunyuan3D model weights subject to Tencent's license
- Blender is GPL-3.0 (invoked as subprocess, not linked)

---

**Nexora Game Studio** — Building the local-first future of game asset production.