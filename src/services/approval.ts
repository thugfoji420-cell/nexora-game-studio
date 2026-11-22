import { invoke } from "@tauri-apps/api/core";

/**
 * Approval provenance and autonomy consent (Phase 1).
 *
 * Two kinds of decision exist and the backend records them differently:
 *
 * - A **user** decision is the result of a click on Approve / Continue to 3D.
 *   It goes through `approve_image_asset` / `approve_model3d_asset`.
 * - A **system** decision is only allowed inside a recorded autonomy consent.
 *   It goes through `approve_*_autonomous` with the consent id returned by
 *   `grant_autonomy_consent`.
 *
 * Nothing here infers consent: `grantAutonomyConsent` is called from an
 * explicit user choice, the grant is persisted, scoped to one plan and expires.
 */

export interface AutonomyConsent {
  consentId: string;
  scope: string;
  planRef: string | null;
  surface: string;
  grantedAtMs: number;
  expiresAtMs: number;
}

/** The only scope implemented today: an approved image → 3D asset flow. */
export const AUTONOMY_SCOPE_ASSET_PIPELINE = "asset_pipeline";

/**
 * Record an explicit autonomy grant for one plan. The returned id must be
 * passed to every autonomous approval in that plan.
 */
export const grantAutonomyConsent = (
  scope: string,
  planRef?: string | null,
): Promise<AutonomyConsent> =>
  invoke<AutonomyConsent>("grant_autonomy_consent", {
    scope,
    planRef: planRef ?? null,
  });

/** Revoke a grant. The audit row is kept; only future decisions are refused. */
export const revokeAutonomyConsent = (consentId: string): Promise<void> =>
  invoke("revoke_autonomy_consent", { consentId });

/**
 * Approve the concept image as a system decision inside a recorded consent.
 * The backend refuses a missing, revoked, expired or wrong-plan consent, so a
 * failure here means the image is NOT approved.
 */
export const approveImageAssetAutonomously = (
  assetId: string,
  generationJobId: string | null | undefined,
  consentId: string,
  planRef?: string | null,
): Promise<void> =>
  invoke("approve_image_asset_autonomous", {
    assetId,
    generationJobId: generationJobId ?? null,
    consentId,
    planRef: planRef ?? null,
  });

/** Approve the final 3D asset as a system decision inside a recorded consent. */
export const approveModel3dAssetAutonomously = (
  assetId: string,
  processingJobId: string,
  consentId: string,
  planRef?: string | null,
): Promise<void> =>
  invoke("approve_model3d_asset_autonomous", {
    assetId,
    processingJobId,
    consentId,
    planRef: planRef ?? null,
  });
