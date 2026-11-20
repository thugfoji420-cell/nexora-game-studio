import { describe, expect, it } from "vitest";

import { sectionState } from "./WeightProposalsSection";
import type { ProposalReport, ProspectiveValidation, WeightProposal } from "../types/routing";

const weights = { compatibility: 3, availability: 2, admission: 2, preference: 1 };

const validation = (
  overrides: Partial<ProspectiveValidation> = {},
): ProspectiveValidation => ({
  schemaVersion: 1,
  status: "validation_passed",
  evaluatedAtMs: 1_700_000_000_000,
  evaluatorVersion: 2,
  proposalFingerprint: "fingerprint-pending_approval",
  generationDigest: "abc",
  validationDigest: "vdigest",
  cutoffMs: 1_700_000_000_000,
  baselineDigest: "b",
  proposedDigest: "p",
  samples: 20,
  required: 20,
  baseline: {
    top1Succeeded: 0,
    top1Failed: 0,
    top1NeverRan: 20,
    rankDisplacement: 0,
    pairsAgreedWithRecorded: 20,
    pairsDisagreedWithRecorded: 0,
  },
  proposed: {
    top1Succeeded: 18,
    top1Failed: 0,
    top1NeverRan: 2,
    rankDisplacement: 18,
    pairsAgreedWithRecorded: 14,
    pairsDisagreedWithRecorded: 6,
  },
  top1Changed: 18,
  identicalOrders: 2,
  agreementWithRecordedPercent: 70,
  top1SucceededDelta: 18,
  top1FailedDelta: 0,
  scan: {
    cutoffMs: 1_700_000_000_000,
    decisionsScanned: 20,
    atOrBeforeCutoff: 0,
    generationOverlap: 0,
    invalidTimestamp: 0,
    outOfScope: 0,
    duplicateDecision: 0,
    withoutScores: 0,
    singleCandidate: 0,
    oversized: 0,
    duplicateIdentity: 0,
    withoutExecution: 0,
    unattributable: 0,
    eligible: 20,
    withSuccess: 18,
    withFailure: 2,
    digest: "vdigest",
  },
  reasons: [],
  metricNotes: [],
  unavailableMetrics: [],
  ...overrides,
});

const proposal = (
  status: WeightProposal["status"],
  overrides: Partial<WeightProposal> = {},
): WeightProposal => ({
  schemaVersion: 2,
  proposalId: `proposal-${status}`,
  createdAtMs: 1_700_000_000_000,
  status,
  baseline: weights,
  proposed: { compatibility: 5, availability: 4, admission: 2, preference: 1 },
  changes: [{ dimension: "compatibility", from: 3, to: 5, delta: 2 }],
  evidence: {
    digest: "abc",
    samples: 20,
    withSuccess: 18,
    withFailure: 2,
    required: 20,
    method: "grid",
    gateRationale: "usable sample",
  },
  generationCutoffMs: 1_700_000_000_000,
  generationDecisions: ["d1"],
  scope: ["text_to_image"],
  evaluatorVersion: 2,
  validation: null,
  evaluation: {
    samples: 20,
    baseline: {
      top1Succeeded: 4,
      top1Failed: 0,
      top1NeverRan: 16,
      rankDisplacement: 0,
      pairsAgreedWithRecorded: 20,
      pairsDisagreedWithRecorded: 0,
    },
    proposed: {
      top1Succeeded: 18,
      top1Failed: 1,
      top1NeverRan: 1,
      rankDisplacement: 16,
      pairsAgreedWithRecorded: 12,
      pairsDisagreedWithRecorded: 8,
    },
    top1Changed: 16,
    identicalOrders: 4,
    rankDisplacement: 16,
    top1SucceededDelta: 14,
    top1FailedDelta: 1,
    top1NeverRanDelta: -15,
    agreementWithRecordedPercent: 60,
    metricNotes: [],
    unavailableMetrics: [],
  },
  rationale: [],
  limitations: [],
  appliesToProduction: false,
  productionWeightsChanged: false,
  liveInfluence: false,
  notice: "Approved proposals do not modify production routing weights.",
  fingerprint: `fingerprint-${status}`,
  approvedAtMs: null,
  rejectedAtMs: null,
  rejectionReason: null,
  ...overrides,
});

const report = (overrides: Partial<ProposalReport> = {}): ProposalReport => ({
  schemaVersion: 2,
  generatedAtMs: 1_700_000_000_000,
  readOnly: true,
  liveInfluence: false,
  productionWeightsChanged: false,
  baseline: weights,
  proposableDimensions: ["compatibility", "availability", "admission"],
  required: 20,
  projectOpen: true,
  evidenceStatus: "ready",
  evidenceReasons: [],
  evidence: {
    decisionsScanned: 20,
    withoutScores: 0,
    singleCandidate: 0,
    withoutExecution: 0,
    unattributable: 0,
    duplicateIdentity: 0,
    oversized: 0,
    evaluable: 20,
    withSuccess: 18,
    withFailure: 2,
    digest: "abc",
  },
  gate: {
    status: "ready",
    passed: true,
    available: 20,
    required: 20,
    reasons: [],
    rationale: "usable sample",
  },
  proposals: [],
  storeCapacity: 16,
  validationMinimum: 20,
  validation: null,
  validationStates: [],
  validationNotice: "Validation uses new evidence collected after the proposal was frozen.",
  approvalNotice: "Approval records a review decision only.",
  notice: "Approved proposals do not modify production routing weights.",
  ...overrides,
});

describe("learned weight proposal section state", () => {
  it("starts in a loading state before the report arrives", () => {
    expect(sectionState(null)).toEqual({ kind: "loading" });
  });

  it("blocks generation when no project is open and says so", () => {
    const state = sectionState(report({ projectOpen: false }));
    expect(state.kind).toBe("blocked");
    if (state.kind === "blocked") expect(state.reason).toContain("Open a project");
  });

  it("blocks generation when the evidence gate did not pass", () => {
    const state = sectionState(
      report({
        evidenceStatus: "insufficient_evidence",
        gate: {
          status: "insufficient_evidence",
          passed: false,
          available: 2,
          required: 20,
          reasons: ["2 of 20 evaluable decisions"],
          rationale: "usable sample",
        },
      }),
    );
    expect(state.kind).toBe("blocked");
    if (state.kind === "blocked") expect(state.reason).toContain("2 are available");
  });

  it("allows generation once the gate passed on usable evidence", () => {
    const state = sectionState(report());
    expect(state.kind).toBe("ready");
    if (state.kind === "ready") {
      expect(state.canGenerate).toBe(true);
      expect(state.pending).toBe(0);
      expect(state.awaitingValidation).toBe(0);
      expect(state.validationPassed).toBe(0);
    }
  });

  it("counts proposals by lifecycle state", () => {
    const state = sectionState(
      report({
        proposals: [
          proposal("pending_approval"),
          proposal("approved"),
          proposal("rejected"),
          proposal("stale"),
        ],
      }),
    );
    if (state.kind !== "ready") throw new Error("expected a ready section");
    expect(state.pending).toBe(1);
    expect(state.approved).toBe(1);
    expect(state.rejected).toBe(1);
    expect(state.stale).toBe(1);
  });

  it("separates pending proposals that still await validation from passed ones", () => {
    const unvalidated = proposal("pending_approval");
    const passed = proposal("pending_approval", {
      proposalId: "proposal-passed",
      fingerprint: "fingerprint-passed",
      validation: validation(),
    });
    const failed = proposal("pending_approval", {
      proposalId: "proposal-failed",
      fingerprint: "fingerprint-failed",
      validation: validation({ status: "validation_failed" }),
    });
    const state = sectionState(
      report({ proposals: [unvalidated, passed, failed] }),
    );
    if (state.kind !== "ready") throw new Error("expected a ready section");
    expect(state.pending).toBe(3);
    expect(state.awaitingValidation).toBe(2);
    expect(state.validationPassed).toBe(1);
  });
});
