# Image job retry & backoff — `finish_image_error` contract

Companion to [failover-executor-contract.md](failover-executor-contract.md).
That note defines the **in-attempt** provider fallback (what enters the
failover chain and what promotion records); this one pins the **job-level**
retry loop in `finish_image_error`
([src-tauri/src/jobs.rs](../../src-tauri/src/jobs.rs)): when a failed
attempt is retried instead of failing the job, the 429 backoff before
re-queueing, and what a retry changes in the stored payload. The regression
guards below pin each rule. If a guard goes red, restore the contract
instead of deleting the test.

Run the guards with:

```bash
npm run test:rust   # cargo test --lib through scripts/fix_test_manifest.py
```

## Division of labor: in-attempt failover vs job-level retry

A failing image attempt lands in exactly one recovery path:

| Failure | Recovery | Owner |
|---|---|---|
| `Server(429)` on a non-final chain leg | next chain leg, **same attempt** | `FailoverCommandExecutor` (failover contract) |
| exhausted failover chain (`FailoverExhausted`) | job-level retry **with backoff** | here |
| other transient (`Unavailable`, `Timeout`, `Server(5xx)`, `CroppedComposition`) | job-level retry | here |
| permanent (`InvalidConfig`, `InvalidRequest`, `Rejected`, `CloudRejected`, `Malformed`, `Io`, `Json`, `Http`) | job fails | here |

Why the split: a 429 is the one error the *next provider* can productively
absorb right now, so it is absorbed in-attempt; every other transient is
request-shaped or infrastructural and belongs to the attempt loop with its
own backoff. `FailoverExhausted` is retryable at job level because the
chain was only entered through transient failures — a later attempt may
find quota restored or the offline fallback running.

## The loop

**Attempt bookkeeping.** `claim` increments `attempt_count` on the
queued → running transition and resets progress and error fields. The
attempt budget is fixed at creation (`insert_job`): image jobs **5**
(`MAX_ATTEMPTS`, the hard cap), video and model3d jobs **1**, provider
diagnostics **1..=5** by request. `finish_image_error` then branches, in
this order:

1. **Cancellation wins.** `cancellation_requested` → running → cancelled
   ("cancelled during image generation") regardless of the error.
2. **Auto-retry.** `error.retryable() && attempt_count < max_attempts` →
   running → queued (`auto_retry` event, code `IMAGE_PROVIDER_TRANSIENT`,
   `retryable: true`, progress reset to 0). The payload is kept, except for
   crop rejections (see *Reseed* below).
3. **Terminal.** otherwise → running → failed with
   `IMAGE_RETRY_EXHAUSTED` when the error was retryable but the budget is
   spent, or `IMAGE_PERMANENT` for request-shaped failures. The
   `retryable` flag is preserved on the row.

`retryable()` classification lives on `ImageError`: `Unavailable`,
`Timeout`, `Server(_)`, `CroppedComposition`, and `FailoverExhausted` are
transient; everything else is permanent.

## Backoff: 429s and exhausted chains sleep `2s × attempt`

Live failure this pins: a Gemini 429 burned all five attempts within a
second, because auto-retry re-queued instantly and every attempt hit the
same exhausted quota window. The fix sleeps `2s × attempt_count` (2s, 4s,
6s, 8s before the retryable attempts) before the re-queue, so the quota
window gets a chance to reset.

- **Which errors back off:** `Server(429)` and `FailoverExhausted` — the
  failures that mean "the provider is out of quota *for now*". Other
  transients retry instantly (the request was fine; the infrastructure just
  wasn't ready).
- **Where:** at the top of `finish_image_error`, *outside* the DB lock so
  no other tick sees a stuck mutex. Cancellation and the branch decision
  are evaluated after the sleep.

## Reseed: crop rejections get a fresh seed and escalated CFG

A cropped composition must not repeat: the seed is baked into the stored
payload, so re-queueing unchanged would reproduce the identical framing.
Errors with `needs_reseed()` (`CroppedComposition`, and only that) get, on
the auto-retry branch:

- a fresh random seed, and
- `guidance += 2.5`, capped at 13 — stronger guidance pushes the
  composition away from the model's close-up prior, which no prompt wording
  could beat.

Every other transient keeps its payload byte-for-byte: the request was
valid, only the provider or the composition gate objected. Context: the
worker *repairs* tight compositions first (auto-reframe onto a margined
canvas) and only rejects unrecoverable edge contact, reseeded, while
attempts remain. See
[image-fallback-failure-patterns.md](image-fallback-failure-patterns.md)
for the failure patterns behind the gate.

## Manual retry (`retry`)

`retry()` re-queues a failed job when **all** of: status `failed`, row
`retryable`, not cancellation-requested, and `max_attempts < MAX_ATTEMPTS`.
It grants **+1 attempt budget** (`max_attempts+1`), resets progress, clears
cancellation, and emits a `manual_retry` event. The UI gate
(`canRetryJob`) mirrors the same conditions.

Consequences of the budget cap: image jobs are created with the full budget
of 5, so a failed image job is **never** manually retryable — its only
retry path is the auto-retry loop. Video and model3d jobs (created with 1)
are the main beneficiaries: each manual retry extends their budget toward
the cap of 5.

## Crash recovery (`recover`)

On project open, every `running` row is a stale claim. In order:

| Condition | Outcome (event, code) | `retryable` |
|---|---|---|
| corrupt job id | failed (`recovered_failed`, `INVALID_JOB_ID`) | no |
| cancellation requested | cancelled (`recovered_cancelled`) | — |
| retryable-mode diagnostic delay, attempts left | re-queued (`recovered_requeued`, `JOB_INTERRUPTED`) | yes |
| unparsable payload | failed (`recovered_failed`, `INVALID_JOB_PAYLOAD`) | no |
| anything else interrupted | failed (`recovered_failed`, `JOB_INTERRUPTED`) | only for video jobs (and retryable-mode delays) |

Staging directories and uncommitted writes are purged before the
transition, so a recovered job never promotes half-written output.

## The video divergence (and its quota parity)

`finish_video_error` shares the classification shape but **never
auto-requeues** a generation failure: it goes straight to `failed` with
`retryable` set and a code from its own table (`VIDEO_PROVIDER_TIMEOUT`,
`VIDEO_PROVIDER_UNREACHABLE`, `VIDEO_PROVIDER_FAILOVER_EXHAUSTED`, …).
There is no attempt loop to back off for, so the 429 step-back-off does not
apply.

A **refusal** is the exception, because nothing generated and nothing was
spent. Video now mirrors the image park exactly:

- the failover chain still runs first (a 429 or availability failure is a
  chain step, see the failover contract);
- a leg's `Retry-After` is parsed into `VideoError::QuotaExhausted`, and the
  longest hint any leg named survives an exhausted chain on
  `VideoError::FailoverExhausted::retry_after_seconds`;
- a refusal — `Server(429)`, `QuotaExhausted`, or a chain whose trail holds a
  `RateLimited` leg — parks the job with `VIDEO_QUOTA_WAITING`, gives the
  attempt back, and writes `not_before_ms = now + wait` (the stated hint, or
  `DEFAULT_QUOTA_WAIT_SECONDS` when the provider named none);
- waiting is bounded by the same `QUOTA_PARK_HORIZON_MS`; past it the job
  fails `VIDEO_QUOTA_EXPIRED` (retryable) instead of parking forever.

The park itself lives in one shared `park_for_quota` helper, and the Jobs
panel treats any `*_QUOTA_WAITING` code as a quota wait.

Regression guards: `a_rate_limited_video_job_parks_behind_the_providers_reset`,
`hintless_video_refusals_park_for_the_default_window`,
`a_video_job_past_the_quota_horizon_reports_the_shut_provider`,
`a_timed_out_video_job_still_fails_with_its_provider_code`,
`a_quota_hint_survives_the_failover_chain`,
`a_video_429_becomes_a_quota_refusal_with_the_providers_wait`.

## Regression guards (src-tauri/src/jobs.rs)

- `rate_limit_429_backs_off_before_the_next_auto_retry` — the backoff
  (≥ `2s × attempt` before an auto-requeue after a 429) and the absence of
  backoff for other transients.
- `crop_rejection_reseeds_and_escalates_guidance_only_when_needed` — the
  reseed policy: fresh seed + escalated CFG for `needs_reseed()` errors
  only; every other transient keeps its payload.
- `retry_bounds_permanent_and_cancel_retry_prevention` — manual retry
  bounds: permanent errors, cancelled jobs, and the attempt cap refuse.
- `video_jobs_share_claim_cancel_retry_and_recovery_lifecycle` — the video
  divergence end to end: claim/cancel/recovery transitions, `retryable`
  after interruption, manual retry extending the budget.
- `tampered_provider_payload_fails_safely_without_retry_or_promotion` — a
  tampered payload fails permanently without retry or promotion.
- `provider_diagnostic_recovery_and_reopen_are_nonretryable` — diagnostic
  recovery is non-retryable and never reopens.

`FailoverExhausted` retryability and its trail are pinned by the failover
contract's guards (`failover_executor_reports_the_full_trail_and_stays_retryable`
and the structured-record guards).

## Known gaps / open quirks

- **The backoff sleeps before the branch decision.** A cancellation
  requested during the sleep still waits it out before its `cancelled`
  transition, and a *final* attempt failure sleeps `2s × 5 = 10s` before
  going terminal even though no re-queue follows. Correctness is unaffected
  but wall-clock is wasted; moving the sleep into the auto-retry branch
  only would fix both.
- **The sleep blocks the worker thread.** Ticks — heartbeats, cancellation
  polling — do not run during it. Single-worker, so no thundering herd,
  but a cancel during backoff is only observed after it.
- **Linear backoff, no jitter.** `2s × attempt` is adequate for one worker
  against a quota window; it is not a general-purpose retry strategy.
- **Interrupted image jobs recover non-retryable.** `recover` marks only
  video jobs (and retryable-mode delays) `JOB_INTERRUPTED`-retryable; an
  image job interrupted at attempt 1 of 5 is failed for good even though
  its budget was untouched. Asymmetry with video — deliberate or not, it is
  the pinned behavior (`video_jobs_share_claim_cancel_retry_and_recovery_lifecycle`
  covers only the video side).
- **`retryable: true` on failed image jobs is informational today.** The
  image budget starts at the cap, so `retry()` always refuses image jobs;
  the flag only distinguishes `IMAGE_RETRY_EXHAUSTED` from
  `IMAGE_PERMANENT` in the UI.
