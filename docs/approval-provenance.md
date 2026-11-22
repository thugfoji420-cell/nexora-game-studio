# Approval provenance and autonomy consent

Status: implemented (Phase 1, migration 033).
Applies to: `asset_approvals`, `jobs::approve_*`, `engine_delivery`, `asset_delivery`,
`hunyuan_generation`, `material_texture`, the Dashboard's autonomous flows.

This document defines who may approve what, and how NEXORA tells a user decision
apart from a system decision. It is the contract the code enforces; if the code
and this page disagree, the code is wrong.

---

## 1. Why this exists

Before Phase 1, both approval commands wrote `approved_by = 'user'` for every
caller. The Dashboard's autonomous asset pack called those commands itself, so a
row created by a pipeline was indistinguishable from a row created by a click.
The audit (`docs/NEXORA_MASTER_VISION_GAP_AUDIT.md`, B-01) recorded this as the
most serious governance defect in the product.

The approval gate held — the backend did require an `approved` row — but the
audit trail could not answer "who decided this?". That is the defect fixed here.

---

## 2. The decision states

| State | Meaning | How it is recorded |
|---|---|---|
| **USER-APPROVED** | An explicit approval action by the user | `actor_type='user'`, `decision_source='user'` |
| **SYSTEM-EXECUTED** | An automated decision inside a recorded autonomy consent | `actor_type='system'`, `decision_source='autonomy_consent'`, `consent_id=<grant>` |
| **SYSTEM-RECOMMENDED** | A recommendation or quality score | Never written to `asset_approvals`; it is a report, not a decision |
| **PENDING USER APPROVAL** | A mandatory gate with no decision yet | `status='pending'` (or no row) |
| **REJECTED** | An explicit rejection by the user | `status='rejected'`, `actor_type='user'` |
| **REVOKED / INVALIDATED** | A previous approval no longer valid | A system consent revoked/expired, or provenance failing validation — the row stops appearing in `valid_asset_approvals` |

A generation success, a quality score, a finished job and an expired grant are
**none of them** an approval.

---

## 3. Schema (migration 033)

`asset_approvals` gains, all nullable and additive:

| Column | Values | Purpose |
|---|---|---|
| `decision_source` | `user`, `autonomy_consent`, `legacy` | why the decision was allowed |
| `actor_type` | `user`, `system`, `legacy` | who decided |
| `actor_id` | `local-user`, `nexora`, NULL | actor identity where known |
| `approval_stage` | `image_handoff`, `model3d_final`, `texture_output`, `unknown` | which gate this decision belongs to |
| `consent_id` | autonomy consent id | required for a system decision |
| `decision_at_ms` | epoch ms | when the decision was made |
| `provenance_json` | bounded JSON (≤ 2 KiB) | surface, plan reference, migration note |
| `revoked_at_ms` | epoch ms | reserved for explicit invalidation |

`autonomy_consents` records each grant: `consent_id`, `scope`, `plan_ref`,
`surface`, `granted_at_ms`, `expires_at_ms`, `revoked_at_ms`.

Existing rows are labelled **`legacy`**, never `user`: their provenance cannot be
reconstructed, so claiming a human decision for them would repeat the defect.

**Migration 035 hardens this (Phase 1 remediation).** A legacy row is kept for
history but **cannot open a gate**. The old Dashboard could create an approval
without a click, so a legacy approval is not evidence that a human decided.
When a legacy asset reaches a gate, the operation is refused until the user
approves it again; the approve command upserts on `asset_id`, so the row's
provenance becomes `user` and the gate opens. Nothing is deleted and no
historical value is rewritten.

`asset_approval_states` reports `legacy_requires_reapproval` with a reason, and
`get_asset_approval_state(assetId)` returns it to the UI so the refusal is
explained instead of appearing as a bare "approval required".

---

## 4. The single gate predicate

Every mandatory checkpoint reads one view:

```sql
valid_asset_approvals
  status = 'approved'
  AND actor_type IN ('user','system','legacy')
  AND (actor_type <> 'system'
       OR (decision_source = 'autonomy_consent' AND consent_id IS NOT NULL))
```

A row that claims `system` without a consent is **not** a valid approval, even if
its `status` column says `approved`. That is why a malformed row cannot open a
gate. The consent must also still exist and not be revoked: revoking a grant
invalidates every approval it authorized, without touching those rows.

`legacy` is not in the predicate at all (migration 035).

`approval_stage` is resolved from the asset's media kind for legacy rows, so old
approvals keep behaving exactly as before.

### Enforcement points

| Gate | Location | Required stage |
|---|---|---|
| Image → 3D handoff | `hunyuan_generation.rs`, `model3d_generation.rs` | `image_handoff` |
| Final 3D → engine delivery | `asset_delivery.rs`, `engine_delivery.rs` | `model3d_final` or `texture_output` |
| Textured output review | `material_texture.rs` writes `texture_output` | `texture_output` |

The approval is re-read at delivery time, so deleting, revoking or corrupting the
row after review prevents the copy.

---

## 5. Autonomy consent

Autonomy is a decision the user makes, not a default:

1. An autonomous flow (asset pack, full pipeline) renders a **consent card** with
   two choices: *Run autonomously* or *Review each step*.
2. *Run autonomously* calls `grant_autonomy_consent(scope="asset_pipeline",
   planRef=<message>)`. The grant is persisted with a 30-minute expiry.
3. Each system approval passes `consentId` + `planRef`. The command validates the
   grant **inside the same transaction** as the approval write: scope, revocation,
   expiry and plan match. A missing, revoked, expired or wrong-plan consent is
   refused and no row is written.
4. The Dashboard revokes the grant when the flow ends, so it authorizes one plan,
   not the session.
5. *Review each step* generates the concept and stops at the image review card;
   the user then approves and continues manually.

What consent is **never** inferred from: silence, task completion, a previous
unrelated approval, a quality score, or a successful job.

What autonomy consent does **not** grant: paid spending (separate
`paid_fallback_approved` / `allow_paid` controls), destructive commands (separate
approval prompt), overwrites (separate `.bak`/confirmation), or deployment
(delivery remains an explicit action).

---

## 6. Paid and destructive actions (unchanged by this phase)

- Paid routes require their own explicit flag: `FactoryPolicy.allow_paid`
  (default false) and `paid_fallback_approved` (default false, enforced in
  `chat_router.rs`).
- A failed free provider never escalates to a paid one; image 429s fail over
  cloud → local (`docs/notes/failover-executor-contract.md`).
- Destructive or high-impact commands still prompt through `command_exec`; a
  checkpoint rollback still names what it discards.
- Autonomy consent is scoped to `asset_pipeline` and cannot be reused for any of
  the above.

---

## 7. Commands

| Command | Decision recorded |
|---|---|
| `approve_image_asset` | USER-APPROVED, `image_handoff` |
| `approve_model3d_asset` | USER-APPROVED, `model3d_final` |
| `approve_textured_asset` | USER-APPROVED, `texture_output` |
| `reject_image_asset` / `reject_model3d_asset` / `reject_textured_asset` | REJECTED, their stage |
| `grant_autonomy_consent` | records a grant; approves nothing |
| `revoke_autonomy_consent` | invalidates a grant |
| `approve_image_asset_autonomous` | SYSTEM-EXECUTED, requires a live consent |
| `approve_model3d_asset_autonomous` | SYSTEM-EXECUTED, requires a live consent |

There is no command that turns a system decision into a user decision, and no
flag the UI can set directly.

---

## 8. Verification

- `cargo test --lib approval` — provenance, consent validation, gate view.
- `cargo test --lib hunyuan_generation` — unapproved image still cannot reach 3D.
- `cargo test --lib engine_delivery` / `asset_delivery` — delivery still re-checks.
- `npx vitest run src/services/approval.test.ts` — the Dashboard sends the
  consent id, never an implicit one.

---

## 9. Known limits and residual threat

| Item | Status |
|---|---|
| WebView can call `grant_autonomy_consent` itself | **Residual, accepted.** The backend enforces scope, plan, project, expiry, revocation and same-transaction validation, but cannot prove a human clicked. A user-presence factor (OS authentication / signed token) is required to close it, and does not exist in this architecture. |
| `actor_id` | `local-user`: NEXORA has no account model, so it identifies the local user, not a person. |
| Legacy approvals | Readable history only; they no longer authorize any gate (migration 035). Re-approval restores the gate with `user` provenance. |
| Concurrent grant/revoke | Validation reads the consent inside the approval transaction; a revoke that commits first wins. A revoke racing a commit can still lose, which is the same window any single-node SQLite app has. |
| Paid usage | Unchanged and separate: an autonomy grant is scoped to `asset_pipeline` and cannot authorize a paid call. |

This threat is not claimed resolved. Its impact, mitigation and disposition are
recorded in `docs/phase1-phase2-remediation.md` (R4).
