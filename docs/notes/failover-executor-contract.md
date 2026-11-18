# Failover executor — 429-only trigger and provenance contract

Contract note for `FailoverCommandExecutor` (introduced by commit
`feat(jobs): image-job 429 failover to offline A1111 with rate-limit backoff`,
generalized to an N-provider, manifest-driven chain), the in-attempt provider
fallback for image jobs. Video jobs carry a mirror of this executor — see
*The video chain* below. Two contracts define the executor and must not
drift: **what enters the failover chain** (a 429, and only a 429) and **what
promotion records when the chain succeeds** (the provider that actually
generated the output). A third concern — **who is in the chain** — is data,
not code: the provider manifest registry decides it. The regression guards
below pin all three. If a guard goes red, restore the contract instead of
deleting the test.

Run the guards with:

```bash
npm run test:rust   # cargo test --lib through scripts/fix_test_manifest.py
```

## The chain (manifest-driven, N-provider)

`FailoverCommandExecutor` in
[src-tauri/src/image_generation.rs](../../src-tauri/src/image_generation.rs)
runs image-generation commands in order. Chain composition is data-driven:

- **Candidates** come from `ProviderRegistry::failover_candidates` in
  [src-tauri/src/providers.rs](../../src-tauri/src/providers.rs): every
  *enabled*, *real* manifest carrying the `text_to_image` capability (local
  or remote API), **offline providers first, then remote by provider id** —
  a 429 is a quota phenomenon, so after a rate limit the chain prefers
  providers that cannot run out of quota. The order is deterministic so
  trails reproduce. Health and hardware fit are deliberately not consulted:
  the in-attempt fallback must still run when health data is stale (the
  primary was already validated at job creation).
- **`for_payload`** hoists the job's own provider to the front
  (de-duplicated) and appends every candidate with an execution adapter.
  Each fallback leg is an `as_fallback_for` payload: id, version and license
  **from the manifest**, and `gemini_api_key: None` — **the API key never
  travels to another provider**. Labels derive from the manifest too:
  `local.*` legs read `(offline fallback)`, remote legs `(fallback)`.
- **A manifest alone does not put a provider in the chain.** It also needs
  an execution adapter in `execute_http` (today `local.a1111` and
  `cloud.gemini`). A manifest without an adapter is skipped rather than run
  through the wrong wire protocol under its own label — which would falsify
  provenance.

With the built-in registry the chains are:

| Job's provider | Chain |
|---|---|
| `cloud.gemini` | `cloud.gemini` → `local.a1111 (offline fallback)` |
| `local.a1111` | `local.a1111` → `cloud.gemini (fallback)` |

Note the second row: the original two-command chain left local jobs with a
single command ("nothing to fail over to"); the manifest-driven chain gives
every job the remaining eligible providers. A remote leg still carries no
key of its own, so it only runs when a Gemini key is configured.

Chain length is capped nowhere in the machinery: registering provider N
(its manifest plus its adapter) grows the chain to N without executor
changes.

## Contract 1 — the trigger is a 429, and only a 429

`execute_with` advances to the next command **only** when a non-final
command fails with `ImageError::Server(429)`. Everything else is terminal
for the chain:

| Failure | Chain behavior |
|---|---|
| `Server(429)` on a non-final command | abandon it as `"{label} (429 rate limited)"` and run the next command **in the same attempt** |
| any other error before any failover | returned **verbatim** — classification identical to a single-command chain (`CloudRejected`, `Rejected`, `Server(5xx)`, `Timeout`, …) |
| any error on the final command after a failover | `FailoverExhausted { failures }` — the structured per-provider failure records; its Display renders them joined by `→`, e.g. `cloud.gemini (429 rate limited) → local.a1111 (offline fallback) (image provider unavailable: …)` |

Why 429 only: permanent rejections are request-shaped (the same request
would be rejected on every provider), and other transients (5xx/408/timeout)
belong to the job-level auto-retry loop with its own backoff. A 429 is the
one error the *next* provider can productively absorb, so it is the one
error that changes providers mid-attempt.

`FailoverExhausted` is `retryable()` at the job level: the chain was only
entered through a transient 429, so a later attempt may find cloud quota
restored or the offline fallback running. `finish_image_error` in
[src-tauri/src/jobs.rs](../../src-tauri/src/jobs.rs) backs both bare 429s
and exhausted chains off `2s × attempt` before re-queueing — the full
job-level retry contract (attempt budgets, reseed policy, manual retry,
crash recovery) is pinned in
[image-retry-backoff-policy.md](image-retry-backoff-policy.md).

## Contract 2 — provenance records the provider that generated the output

`FailoverOutcome` returns the raw bytes **plus the command that produced
them**:

- `payload` is the *successful* command's payload (destructured as
  `ran_with` in the image worker), never the chain's primary. Promotion
  writes its `provider_id` / `provider_version` / license fields into
  `asset_provenance`, so an image generated by the offline fallback is
  recorded as `local.a1111` — not as `cloud.gemini`.
- Fallback payload metadata is manifest data (`as_fallback_for`), and job
  payloads are stamped from the manifest at creation (jobs.rs), so the
  persisted-metadata check (`validate_payload`) validates the version
  **grammar** rather than pinning one version constant. Provider ids stay
  restricted to providers with an execution adapter.
- **The trail is structured per-provider records.** `FailoverOutcome.failures`
  and `FailoverExhausted.failures` hold one `ProviderFailure` per abandoned
  leg: `provider_id` (the manifest-declared id), `label` (the trail display
  label), `kind` (`rateLimited` = failed over after a 429, `availability` =
  failed over after an availability failure (video), `terminal` = ended the
  chain) and `detail` (the exact trail reason). One record shape serves both
  chains — the types live in [src-tauri/src/providers.rs](../../src-tauri/src/providers.rs).
  The display strings
  — `FailoverOutcome::failed_over_from()` and the `FailoverExhausted` message
  — are **derived** from the records via `render_trail`, never stored
  alongside them, so they cannot drift.
- The worker persists each record as a `provider_failed` job event whose
  message is the record's JSON (camelCase fields), on both the success-after-
  failover path and the exhausted-chain path (`finish_image_error` records
  the chain before the terminal transition). Per-provider failure metrics
  aggregate those rows instead of parsing prose. The human-facing surfaces
  stay derived display: job progress reads `"provider response received —
  failed over: {trail}"` and the failure message is the `FailoverExhausted`
  Display.

Promotion itself is atomic and immutable, so a re-run can never rewrite
which provider generated an asset.

## The video chain (mirror, with two deliberate deltas)

`video_generation::FailoverCommandExecutor` mirrors the image executor:
manifest-driven N-provider chain from
`ProviderRegistry::failover_candidates(Capability::TextToVideo)`, the same
structured `ProviderFailure` trail records and `provider_failed` job events,
provenance from the leg that produced the bytes, and verbatim passthrough
for chains that never failed over. Two deltas, both deliberate:

- **Per-leg endpoint config.** Each `FailoverCommand` carries its own
  `VideoProviderConfig`; `VideoProviderConfig::for_provider` resolves the
  primary endpoint for `local.comfyui` and the backup endpoint
  (`config.backup`) for `local.comfyui.backup`. A leg needs a manifest AND
  an execution adapter AND a configured endpoint — this third door closes
  the shared-config gap the image chain still has.
- **The widened trigger (the fresh decision the image contract reserved).**
  Video legs fail over on `Server(429) | Unavailable(_) | Timeout`: local
  video runners fail by availability, not quota, and a down primary is
  exactly what the offline backup absorbs. Everything else stays terminal —
  request-shaped rejections would fail on every leg, and other 5xx belong
  to the job-level retry path. Failure kinds mirror the reason:
  `rateLimited` for 429 legs, `availability` for unreachable/timed-out
  legs, `terminal` for the chain-ending error.

With the built-in registry and a configured backup endpoint the chains are:

| Job's provider | Chain |
|---|---|
| `local.comfyui` | `local.comfyui` → `local.comfyui.backup (offline fallback)` |
| `local.comfyui.backup` | `local.comfyui.backup` → `local.comfyui (offline fallback)` |

The backup leg (`local.comfyui.backup`, "Local ComfyUI Video (backup)")
speaks the same stock Wan wire protocol against its own endpoint and joins
the chain only while its endpoint is configured (`VideoProviderConfig.backup`;
`set_local_comfyui_backup_state` tracks eligibility). Unlike image jobs,
video jobs do not auto-requeue after failure — the job transitions to
`failed` with `retryable` set — so in-attempt failover is the only recovery
that costs no user action.

## Regression guards (src-tauri/src/image_generation.rs)

Live validation: the ignored test
`real_gemini_429_fails_over_to_local_a1111_in_one_attempt` proves the
same-attempt switchover against a real Gemini 429 and real A1111 output;
wire-level evidence in [live-429-failover-validation.md](live-429-failover-validation.md).

- `failover_chain_is_built_from_the_provider_manifest_and_never_leaks_the_key`
  — chain composition from manifest data: primary first, candidates
  de-duplicated, adapter-less providers skipped, fallback id/version/license
  copied from the manifest, `gemini_api_key` stripped.
- `failover_chain_gives_local_jobs_the_remaining_manifest_providers` — the
  N-provider generalization: local jobs get the remaining providers as legs,
  and remote legs carry no key.
- `failover_chain_without_candidates_stays_a_single_command` — an empty
  candidate list is a valid single-command chain.
- `failover_executor_runs_offline_fallback_on_429_and_returns_its_payload` —
  the same-attempt switchover plus the provenance half: the outcome payload
  is the fallback's, not the primary's.
- `failover_executor_stops_on_non_429_errors_without_running_the_fallback` —
  the 429-only trigger.
- `failover_executor_reports_the_full_trail_and_stays_retryable` — the
  `FailoverExhausted` trail format and job-level retryability.
- `failover_trail_is_structured_per_provider_records_with_derived_display` —
  the structured records themselves: id vs. label as separate fields,
  `rateLimited` vs. `terminal` kinds, exact details, display derived from the
  records (pinned message format), camelCase JSON with round-trip, and the
  same records on the success-after-failover outcome.
- `failover_executor_keeps_single_command_errors_verbatim` — error
  passthrough for chains that never failed over.
- `failover_executor_runs_every_leg_of_an_n_provider_chain_in_order` —
  the N-ary executor mechanics: three legs, rate limits between them,
  provenance from the leg that produced the bytes.
- `failover_executor_exhausts_an_n_provider_chain_with_the_full_trail` —
  the full trail across more than two legs.
- `validate_payload_follows_the_manifest_version_grammar` — persisted
  metadata follows manifest versions; provider ids stay adapter-restricted.
- `promotion_is_atomic_immutable_and_records_provenance` — the promotion
  side of the provenance contract.

## Regression guards (src-tauri/src/video_generation.rs)

- `failover_chain_is_manifest_driven_with_per_leg_endpoint_configs` — chain
  composition: primary hoisted, manifest provenance on the fallback leg,
  per-leg endpoint configs, adapter-less providers skipped, and an
  unconfigured backup endpoint keeping the chain single-command.
- `per_leg_endpoint_configs_resolve_and_validate` — config resolution per
  provider id, loopback rules shared by both legs, unknown ids rejected.
- `failover_trigger_covers_rate_limits_and_availability_but_not_rejections`
  — the widened trigger: 429/Unavailable/Timeout fail over; Rejected/5xx/
  Malformed stop the chain with the error verbatim.
- `failover_executor_runs_every_leg_with_its_own_endpoint_config` — the
  N-ary mechanics: three legs on three endpoints, provenance from the
  winner, display trail derived in the pinned format.
- `failover_executor_exhausts_the_chain_with_structured_records` — the
  structured records (`rateLimited`/`availability`/`terminal` kinds),
  derived display, and job-level retryability.
- `video_payload_validation_follows_the_manifest_version_grammar` — the
  video side of the persisted-metadata contract; ids stay adapter-restricted.

## Regression guards (src-tauri/src/providers.rs)

- `failover_candidates_are_manifest_driven_offline_first_and_deterministic`
  — eligibility (enabled, real, capable), offline-first chain order across
  more than two providers, capability scoping, and disabled providers
  dropping out of the chain.

## Regression guards (src-tauri/src/jobs.rs)

- `success_after_failover_persists_the_abandoned_provider_record` — the
  durable trail on the success path: each abandoned provider lands as a
  `provider_failed` event whose message round-trips to its
  `ProviderFailure` record; an empty list is a no-op.
- `exhausted_chain_persists_every_provider_failure_record` — the exhausted
  path: the full chain is persisted in order before the terminal transition,
  and the human-facing error message stays the derived display trail.
- `video_exhausted_chain_persists_provider_failure_records` — the video
  mirror: `finish_video_error` persists the full chain before the terminal
  transition, with the derived display message. A chain whose trail holds a
  `RateLimited` leg parks (`VIDEO_QUOTA_WAITING`, see the quota section of
  `image-retry-backoff-policy.md`); a chain that ends without one still
  fails with `VIDEO_PROVIDER_FAILOVER_EXHAUSTED`.

## Known gaps / open discrepancies

- **Timeouts and 5xx never fail over, by design.** A cloud outage
  (connection refused, timeout) burns job-level retries against
  `cloud.gemini` even though the offline fallback could serve immediately.
  The executor keeps those in the auto-retry loop on purpose; if field data
  shows availability — not quota — dominating cloud failures, widening the
  trigger deserves a fresh decision, not a silent change. **Update:** the
  video chain made that fresh decision — it fails over on `Unavailable` and
  `Timeout` too (see *The video chain*). The image trigger is unchanged; if
  availability starts dominating cloud image failures, the widened trigger
  is now a proven pattern to copy, not a redesign.
- **Chains grow through two doors.** A provider joins the chain only when
  both its manifest and an execution adapter exist; `execute_http` today
  drives the A1111 wire protocol and the Gemini wire protocol, so chains
  have at most two legs even though the machinery is N-ary end to end.
  Provider N needs a manifest, an adapter arm in `execute_http`, and the
  `has_adapter` whitelist updated. The video chain has a THIRD door: a
  configured per-leg endpoint (`VideoProviderConfig::for_provider`).
- **One `ImageProviderConfig` serves the whole chain.** Legs share a single
  base-URL/key config; the Gemini leg falls back to the config key when its
  payload carries none. A future provider with its own endpoint needs
  per-leg config plumbing. The video chain closed this from the start: each
  leg carries its own `VideoProviderConfig`.
- **The trail is structured; nothing consumes it yet.** The display-only
  gap is closed — `ProviderFailure` records are the source of truth and
  persist as `provider_failed` job events — but no metrics dashboard or UI
  reads those rows yet. Building per-provider failure metrics is now a pure
  consumer task, no longer blocked on structured data.
