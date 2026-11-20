import { describe, expect, it } from "vitest";

import {
  canDecideProposal,
  canGenerateProposal,
  evaluationLine,
  evidenceExclusionLine,
  evidenceScanLine,
  evidenceStatusLabel,
  proposalBlockedReason,
  proposalDecisionLine,
  proposalStatusLabel,
  weightChangeLine,
  weightChangesLine,
  weightSummaryLine,
  weightVectorLine,
} from "./weightProposals";
import type {
  EvidenceScan,
  ProposalEvaluation,
  ProposalReport,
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

const evaluation = (overrides: Partial<ProposalEvaluation> = {}): ProposalEvaluation => ({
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
  ...overrides,
});

const proposal = (overrides: Partial<WeightProposal> = {}): WeightProposal => ({
  schemaVersion: 1,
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
  schemaVersion: 1,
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

  it("reports the comparison as counts, never as an improvement percentage", () => {
    const line = evaluationLine(evaluation());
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
