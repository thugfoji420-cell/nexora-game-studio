import { describe, expect, it } from "vitest";

import {
  approvalBlockedReason,
  canApproveProposal,
  canDecideProposal,
  canGenerateProposal,
  canValidateProposal,
  cutoffLine,
  evaluationLine,
  evidenceExclusionLine,
  evidenceScanLine,
  evidenceStatusLabel,
  generationLine,
  proposalBlockedReason,
  proposalDecisionLine,
  proposalStatusLabel,
  prospectiveValidationLine,
  validationDigestLine,
  validationExclusionLine,
  validationScanLine,
  validationStatusLabel,
  validationViewFor,
  weightChangeLine,
  weightChangesLine,
  weightSummaryLine,
  weightVectorLine,
} from "./weightProposals";
import type {
  EvidenceScan,
  ProposalEvaluation,
  ProposalReport,
  ProposalSideMetrics,
  ProspectiveValidation,
  ValidationScan,
  WeightProposal,
} from "../types/routing";

const weights = { compatibility: 3, availability: 2, admission: 2, preference: 1 };

const scan = (overrides: Partial<EvidenceScan> = {}): EvidenceScan => ({
  decisionsScanned: 4,
  withoutScores: 0,
  singleCandidate: 0,
  withoutExecution: 0,
  unattributable: 0,
  duplicateIdentity: 0,
  oversized: 0,
  evaluable: 4,
  withSuccess: 3,
  withFailure: 1,
  digest: "abc",
  ...overrides,
});

const side = (overrides: Partial<ProposalSideMetrics> = {}): ProposalSideMetrics => ({
  top1Succeeded: 0,
  top1Failed: 0,
  top1NeverRan: 20,
  rankDisplacement: 0,
  pairsAgreedWithRecorded: 20,
  pairsDisagreedWithRecorded: 0,
  ...overrides,
});

const validationScan = (overrides: Partial<ValidationScan> = {}): ValidationScan => ({
  cutoffMs: 1_000,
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
  ...overrides,
});

const validation = (
  overrides: Partial<ProspectiveValidation> = {},
): ProspectiveValidation => ({
  schemaVersion: 1,
  status: "validation_passed",
  evaluatedAtMs: 1_700_000_000_000,
  evaluatorVersion: 2,
  proposalFingerprint: "0123456789abcdef0123456789abcdef",
  generationDigest: "abc",
  validationDigest: "fedcba9876543210",
  cutoffMs: 1_000,
  baselineDigest: "b",
  proposedDigest: "p",
  samples: 20,
  required: 20,
  baseline: side(),
  proposed: side({ top1Succeeded: 18, top1NeverRan: 2 }),
  top1Changed: 18,
  identicalOrders: 2,
  agreementWithRecordedPercent: 55,
  top1SucceededDelta: 18,
  top1FailedDelta: 0,
  scan: validationScan(),
  reasons: ["on new evidence the proposal ranked the candidate first 18 times against 0"],
  metricNotes: [],
  unavailableMetrics: ["Statistical significance is not computed."],
  ...overrides,
});

const evaluation = (overrides: Partial<ProposalEvaluation> = {}): ProposalEvaluation => ({
  samples: 20,
  baseline: side({ top1Succeeded: 4, top1NeverRan: 16 }),
  proposed: side({
    top1Succeeded: 18,
    top1Failed: 1,
    top1NeverRan: 1,
    rankDisplacement: 16,
    pairsAgreedWithRecorded: 12,
    pairsDisagreedWithRecorded: 8,
  }),
  top1Changed: 16,
  identicalOrders: 4,
  rankDisplacement: 16,
  top1SucceededDelta: 14,
  top1FailedDelta: 1,
  top1NeverRanDelta: -15,
  agreementWithRecordedPercent: 60,
  metricNotes: [],
  unavailableMetrics: [],
  ...overrides,
});

const proposal = (overrides: Partial<WeightProposal> = {}): WeightProposal => ({
  schemaVersion: 2,
  proposalId: "0123456789abcdef",
  createdAtMs: 1_700_000_000_000,
  status: "pending_approval",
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
  generationDecisions: ["d1", "d2"],
  scope: ["text_to_image"],
  evaluatorVersion: 2,
  validation: null,
  evaluation: evaluation(),
  rationale: [],
  limitations: [],
  appliesToProduction: false,
  productionWeightsChanged: false,
  liveInfluence: false,
  notice: "Approved proposals do not modify production routing weights.",
  fingerprint: "0123456789abcdef0123456789abcdef",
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
  evidence: scan({ decisionsScanned: 20, evaluable: 20 }),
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

describe("learned weight proposal presentation", () => {
  it("states the production vector and marks preference as not proposable", () => {
    const line = weightVectorLine(weights);
    expect(line).toContain("Compatibility 3");
    expect(line).toContain("Availability 2");
    expect(line).toContain("Admission 2");
    expect(line).toContain("not proposable");
  });

  it("formats a weight change with its direction", () => {
    expect(
      weightChangeLine({ dimension: "availability", from: 2, to: 4, delta: 2 }),
    ).toBe("Availability 2 → 4 (+2)");
    expect(
      weightChangeLine({ dimension: "admission", from: 3, to: 2, delta: -1 }),
    ).toBe("Admission 3 → 2 (-1)");
    expect(weightChangesLine([])).toBe("No weight changes.");
  });

  it("summarises production against proposal without percentages", () => {
    expect(weightSummaryLine(proposal())).toBe("production 3/2/2 → proposal 5/4/2");
  });

  it("describes evidence as absent rather than as zero when no project is open", () => {
    expect(evidenceScanLine(null)).toContain("no project is open");
    expect(evidenceScanLine(scan({ decisionsScanned: 0 }))).toContain(
      "No routing decision has been recorded",
    );
    expect(evidenceScanLine(scan())).toContain("4 recorded decisions");
  });

  it("names only the exclusions that actually happened", () => {
    expect(evidenceExclusionLine(scan())).toBeNull();
    const line = evidenceExclusionLine(
      scan({ withoutScores: 3, withoutExecution: 1 }),
    );
    expect(line).toContain("3 predate score capture");
    expect(line).toContain("1 never ran a candidate");
  });

  it("labels each evidence status explicitly", () => {
    expect(evidenceStatusLabel("no_evidence")).toBe("No evidence");
    expect(evidenceStatusLabel("insufficient_evidence")).toBe("Insufficient evidence");
    expect(evidenceStatusLabel("ready")).toBe("Evidence ready");
  });

  it("reports the generation comparison as counts, never as an improvement percentage", () => {
    const line = evaluationLine(evaluation());
    expect(line).toContain("Generation fit");
    expect(line).toContain("4/20");
    expect(line).toContain("18/20");
    expect(line).toContain("16 first choices changed");
    expect(line).toContain("60% of candidate pairs kept in the recorded order");
    expect(line).not.toContain("improvement");
    expect(evaluationLine(evaluation({ agreementWithRecordedPercent: null }))).toContain(
      "pairwise agreement unavailable",
    );
  });

  it("marks an approved proposal as not applied", () => {
    expect(proposalStatusLabel("approved")).toBe("Approved (not applied)");
    expect(proposalStatusLabel("pending_approval")).toBe("Awaiting your decision");
  });

  it("only allows generation when the gate passed on real evidence", () => {
    expect(canGenerateProposal(report())).toBe(true);
    expect(canGenerateProposal(report({ projectOpen: false }))).toBe(false);
    expect(
      canGenerateProposal(report({ evidenceStatus: "insufficient_evidence" })),
    ).toBe(false);
    expect(
      canGenerateProposal(
        report({
          gate: {
            status: "insufficient_evidence",
            passed: false,
            available: 3,
            required: 20,
            reasons: [],
            rationale: "usable sample",
          },
        }),
      ),
    ).toBe(false);
  });

  it("refuses to offer a decision for anything that claims production influence", () => {
    expect(canDecideProposal(proposal())).toBe(true);
    expect(canDecideProposal(proposal({ status: "approved" }))).toBe(false);
    expect(canDecideProposal(proposal({ status: "stale" }))).toBe(false);
    expect(canDecideProposal(proposal({ liveInfluence: true }))).toBe(false);
    expect(canDecideProposal(proposal({ appliesToProduction: true }))).toBe(false);
  });

  it("explains why no proposal exists", () => {
    expect(proposalBlockedReason(report({ projectOpen: false }))).toContain("Open a project");
    const insufficient = proposalBlockedReason(
      report({
        evidenceStatus: "insufficient_evidence",
        gate: {
          status: "insufficient_evidence",
          passed: false,
          available: 3,
          required: 20,
          reasons: [],
          rationale: "usable sample",
        },
      }),
    );
    expect(insufficient).toContain("needs 20");
    expect(insufficient).toContain("3 are available");
    expect(proposalBlockedReason(report())).toBeNull();
  });

  it("shows a decision time only for a decided proposal", () => {
    expect(proposalDecisionLine(proposal())).toBeNull();
    const decided = proposal({ status: "approved", approvedAtMs: 1_700_000_000_000 });
    expect(proposalDecisionLine(decided)).toContain("Approved");
  });
});

describe("prospective validation presentation", () => {
  it("states what the proposal froze, including the boundary", () => {
    const line = generationLine(proposal());
    expect(line).toContain("20 generation decisions frozen up to");
    expect(line).toContain("2 identities frozen");
    expect(line).toContain("scope text_to_image");
    expect(cutoffLine(0)).toBe("unknown boundary");
  });

  it("labels every validation status", () => {
    expect(validationStatusLabel("no_validation_evidence")).toBe(
      "No prospective validation evidence",
    );
    expect(validationStatusLabel("insufficient_validation_evidence")).toBe(
      "Insufficient prospective evidence",
    );
    expect(validationStatusLabel("invalid_validation_evidence")).toBe(
      "Prospective evidence rejected",
    );
    expect(validationStatusLabel("validation_inconclusive")).toBe(
      "Validation inconclusive",
    );
    expect(validationStatusLabel("validation_passed")).toBe("Validation passed");
    expect(validationStatusLabel("validation_failed")).toBe("Validation failed");
    expect(validationStatusLabel("validation_stale")).toBe("Validation stale");
  });

  it("counts prospective evidence honestly, including its own empty state", () => {
    expect(validationScanLine(null, 20)).toContain("not readable");
    expect(validationScanLine(validationScan({ decisionsScanned: 0 }), 20)).toContain(
      "No routing decision has been recorded yet",
    );
    expect(
      validationScanLine(
        validationScan({ decisionsScanned: 20, atOrBeforeCutoff: 20, eligible: 0 }),
        20,
      ),
    ).toContain("after the frozen boundary yet");
    expect(validationScanLine(validationScan(), 20)).toContain(
      "20 decisions recorded after the frozen boundary",
    );
    expect(validationScanLine(validationScan({ eligible: 4 }), 20)).toContain(
      "4 usable of 20 required",
    );
  });

  it("names only the prospective exclusions that happened", () => {
    expect(validationExclusionLine(validationScan())).toBeNull();
    const line = validationExclusionLine(
      validationScan({ generationOverlap: 20, atOrBeforeCutoff: 2, invalidTimestamp: 1 }),
    );
    expect(line).toContain("2 at or before the boundary");
    expect(line).toContain("20 reused from generation evidence");
    expect(line).toContain("1 without a usable timestamp");
  });

  it("describes validation as counts against new evidence", () => {
    const line = prospectiveValidationLine(validation());
    expect(line).toContain("0/20");
    expect(line).toContain("18/20");
    expect(line).toContain("never ran");
    expect(line).not.toContain("improvement");
    expect(line).not.toContain("significant");
    expect(validationDigestLine(validation())).toContain("Validation digest fedcba987654");
    expect(validationDigestLine(validation())).toContain("evaluator v2");
  });

  it("blocks approval until the backend reports a passed validation", () => {
    const pending = proposal();
    expect(canApproveProposal(report(), pending)).toBe(false);
    expect(canApproveProposal(report({ proposals: [pending] }), pending)).toBe(false);

    const passed = report({
      validationStates: [
        {
          proposalId: pending.proposalId,
          validationStatus: "validation_passed",
          approvalEligible: true,
          blockedReason: null,
        },
      ],
    });
    expect(canApproveProposal(passed, pending)).toBe(true);
    expect(approvalBlockedReason(passed, pending)).toBeNull();

    const failed = report({
      validationStates: [
        {
          proposalId: pending.proposalId,
          validationStatus: "validation_failed",
          approvalEligible: false,
          blockedReason: "prospective validation failed",
        },
      ],
    });
    expect(canApproveProposal(failed, pending)).toBe(false);
    expect(approvalBlockedReason(failed, pending)).toBe("prospective validation failed");
    expect(validationViewFor(failed, pending)?.validationStatus).toBe("validation_failed");
  });

  it("only allows validation for a pending proposal while a project is open", () => {
    expect(canValidateProposal(report(), proposal())).toBe(true);
    expect(canValidateProposal(report({ projectOpen: false }), proposal())).toBe(false);
    expect(canValidateProposal(report(), proposal({ status: "approved" }))).toBe(false);
  });
});
