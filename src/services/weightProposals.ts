import { invoke } from "@tauri-apps/api/core";

import type {
  EvidenceScan,
  EvidenceStatus,
  ProspectiveValidation,
  ProposalEvaluation,
  ProposalReport,
  ProposalStatus,
  ProposalValidationView,
  RankingWeights,
  ValidationScan,
  ValidationStatus,
  WeightChange,
  WeightDimension,
  WeightProposal,
} from "../types/routing";

/**
 * Phase 2A.23/2A.24 — learned weight proposals and prospective validation.
 *
 * These calls read and store evidence-backed suggestions. None of them applies,
 * promotes or activates a weight: the backend has no such command in this phase,
 * and every report says so explicitly.
 */

export const getWeightProposals = () =>
  invoke<ProposalReport>("get_weight_proposals");

export const generateWeightProposal = () =>
  invoke<ProposalReport>("generate_weight_proposal");

/**
 * Evaluate a frozen proposal on routing decisions recorded strictly after its
 * own evidence boundary. Nothing is activated by the result.
 */
export const validateWeightProposal = (input: {
  proposalId: string;
  fingerprint: string;
}) =>
  invoke<ProposalReport>("validate_weight_proposal", {
    proposalId: input.proposalId,
    fingerprint: input.fingerprint,
  });

export const decideWeightProposal = (input: {
  proposalId: string;
  decision: "approve" | "reject";
  reason?: string;
  fingerprint: string;
}) =>
  invoke<ProposalReport>("decide_weight_proposal", {
    proposalId: input.proposalId,
    decision: input.decision,
    reason: input.reason ?? null,
    fingerprint: input.fingerprint,
  });

export const presentWeightProposalError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  return "The weight proposal operation failed.";
};

export const WEIGHT_DIMENSION_LABELS: Record<WeightDimension, string> = {
  compatibility: "Compatibility",
  availability: "Availability",
  admission: "Admission",
};

/** The production vector, spelled out so the user can compare it. */
export const weightVectorLine = (weights: RankingWeights): string =>
  `${WEIGHT_DIMENSION_LABELS.compatibility} ${weights.compatibility} · ` +
  `${WEIGHT_DIMENSION_LABELS.availability} ${weights.availability} · ` +
  `${WEIGHT_DIMENSION_LABELS.admission} ${weights.admission} · ` +
  `preference ${weights.preference} (yours, not proposable)`;

export const weightChangeLine = (change: WeightChange): string => {
  const direction = change.delta > 0 ? `+${change.delta}` : `${change.delta}`;
  return `${WEIGHT_DIMENSION_LABELS[change.dimension]} ${change.from} → ${change.to} (${direction})`;
};

export const weightChangesLine = (changes: WeightChange[]): string =>
  changes.length === 0
    ? "No weight changes."
    : changes.map(weightChangeLine).join(" · ");

export const evidenceStatusLabel = (status: EvidenceStatus): string => {
  switch (status) {
    case "no_evidence":
      return "No evidence";
    case "insufficient_evidence":
      return "Insufficient evidence";
    case "ready":
      return "Evidence ready";
    default:
      return "Evidence unavailable";
  }
};

/** What the scan found, counted honestly: nothing is rounded up or implied. */
export const evidenceScanLine = (scan: EvidenceScan | null): string => {
  if (!scan) return "No routing evidence is readable: no project is open.";
  const decisions = scan.decisionsScanned;
  if (decisions === 0) return "No routing decision has been recorded yet.";
  return (
    `${decisions} recorded decision${decisions === 1 ? "" : "s"} · ` +
    `${scan.evaluable} evaluable · ${scan.withSuccess} with a success · ` +
    `${scan.withFailure} with a failure`
  );
};

export const evidenceExclusionLine = (scan: EvidenceScan): string | null => {
  const parts: string[] = [];
  if (scan.withoutScores > 0)
    parts.push(`${scan.withoutScores} predate score capture`);
  if (scan.withoutExecution > 0)
    parts.push(`${scan.withoutExecution} never ran a candidate`);
  if (scan.singleCandidate > 0)
    parts.push(`${scan.singleCandidate} offered one candidate`);
  if (scan.duplicateIdentity > 0)
    parts.push(`${scan.duplicateIdentity} listed a duplicate identity`);
  if (scan.oversized > 0) parts.push(`${scan.oversized} were oversized`);
  if (scan.unattributable > 0)
    parts.push(`${scan.unattributable} ran an unlisted identity`);
  return parts.length === 0 ? null : `Not evaluated: ${parts.join(" · ")}.`;
};

export const proposalStatusLabel = (status: ProposalStatus): string => {
  switch (status) {
    case "pending_approval":
      return "Awaiting your decision";
    case "approved":
      return "Approved (not applied)";
    case "rejected":
      return "Rejected";
    case "stale":
      return "Stale";
    default:
      return "Unknown";
  }
};

/**
 * The generation comparison, in the only terms the evidence supports: which
 * candidate was ranked first, and how much of the recorded order survived. No
 * improvement percentage and no significance claim.
 */
export const evaluationLine = (evaluation: ProposalEvaluation): string => {
  const samples = evaluation.samples;
  const baseline = evaluation.baseline.top1Succeeded;
  const proposed = evaluation.proposed.top1Succeeded;
  const agreement =
    evaluation.agreementWithRecordedPercent === null
      ? "pairwise agreement unavailable"
      : `${evaluation.agreementWithRecordedPercent}% of candidate pairs kept in the recorded order`;
  return (
    `Generation fit on ${samples} evaluated decision${samples === 1 ? "" : "s"}: the production weights ` +
    `ranked the candidate that ran and succeeded first ${baseline}/${samples} times, ` +
    `the proposal ${proposed}/${samples} · ${evaluation.top1Changed} first choice` +
    `${evaluation.top1Changed === 1 ? "" : "s"} changed · ${agreement}`
  );
};

/** Production → proposed, short enough for one line. */
export const weightSummaryLine = (
  proposal: Pick<WeightProposal, "baseline" | "proposed">,
): string =>
  `production ${proposal.baseline.compatibility}/${proposal.baseline.availability}/${proposal.baseline.admission} → ` +
  `proposal ${proposal.proposed.compatibility}/${proposal.proposed.availability}/${proposal.proposed.admission}`;

/** A proposal may only be generated when the gate passed on real evidence. */
export const canGenerateProposal = (report: ProposalReport): boolean =>
  report.projectOpen &&
  report.evidenceStatus === "ready" &&
  report.gate?.passed === true;

/** Rejecting, validating or opening a decision for a pending proposal. */
export const canDecideProposal = (proposal: WeightProposal): boolean =>
  proposal.status === "pending_approval" &&
  !proposal.appliesToProduction &&
  !proposal.productionWeightsChanged &&
  !proposal.liveInfluence;

// ---------------------------------------------------------------------------
// Phase 2A.24 — prospective validation presentation
// ---------------------------------------------------------------------------

export const VALIDATION_STATUS_LABELS: Record<ValidationStatus, string> = {
  no_validation_evidence: "No prospective validation evidence",
  insufficient_validation_evidence: "Insufficient prospective evidence",
  invalid_validation_evidence: "Prospective evidence rejected",
  validation_inconclusive: "Validation inconclusive",
  validation_passed: "Validation passed",
  validation_failed: "Validation failed",
  validation_stale: "Validation stale",
};

export const validationStatusLabel = (status: ValidationStatus): string =>
  VALIDATION_STATUS_LABELS[status] ?? "Validation unavailable";

export const cutoffLine = (cutoffMs: number): string => {
  if (!Number.isFinite(cutoffMs) || cutoffMs <= 0) return "unknown boundary";
  const date = new Date(cutoffMs);
  return Number.isNaN(date.getTime()) ? "unknown boundary" : date.toLocaleString();
};

/** What the proposal froze: sample count, boundary, identities and scope. */
export const generationLine = (proposal: WeightProposal): string =>
  `${proposal.evidence.samples} generation decision${
    proposal.evidence.samples === 1 ? "" : "s"
  } frozen up to ${cutoffLine(proposal.generationCutoffMs)} · ` +
  `${proposal.generationDecisions.length} identit${
    proposal.generationDecisions.length === 1 ? "y" : "ies"
  } frozen · scope ${proposal.scope.join(", ") || "unknown"}`;

const afterCutoff = (scan: ValidationScan): number =>
  scan.decisionsScanned -
  scan.invalidTimestamp -
  scan.generationOverlap -
  scan.atOrBeforeCutoff;

/** The prospective evidence in the gate's own terms, never a fabricated count. */
export const validationScanLine = (
  scan: ValidationScan | null,
  minimum: number,
): string => {
  if (!scan)
    return "Prospective evidence is not readable: open a project to read its routing decisions.";
  if (scan.decisionsScanned === 0)
    return "No routing decision has been recorded yet, so none can be prospective.";
  const after = afterCutoff(scan);
  if (after <= 0)
    return `No routing decision has been recorded after the frozen boundary yet (${minimum} prospective decisions are required).`;
  return (
    `${after} decision${after === 1 ? "" : "s"} recorded after the frozen boundary · ` +
    `${scan.eligible} usable of ${minimum} required`
  );
};

export const validationExclusionLine = (scan: ValidationScan): string | null => {
  const parts: string[] = [];
  if (scan.atOrBeforeCutoff > 0)
    parts.push(`${scan.atOrBeforeCutoff} at or before the boundary`);
  if (scan.generationOverlap > 0)
    parts.push(`${scan.generationOverlap} reused from generation evidence`);
  if (scan.invalidTimestamp > 0)
    parts.push(`${scan.invalidTimestamp} without a usable timestamp`);
  if (scan.outOfScope > 0)
    parts.push(`${scan.outOfScope} outside the task scope`);
  if (scan.duplicateDecision > 0)
    parts.push(`${scan.duplicateDecision} with a duplicate decision id`);
  if (scan.withoutScores > 0)
    parts.push(`${scan.withoutScores} without stored scores`);
  if (scan.withoutExecution > 0)
    parts.push(`${scan.withoutExecution} without a recorded outcome`);
  if (scan.singleCandidate > 0)
    parts.push(`${scan.singleCandidate} with one candidate`);
  if (scan.duplicateIdentity > 0)
    parts.push(`${scan.duplicateIdentity} with a duplicate identity`);
  if (scan.oversized > 0) parts.push(`${scan.oversized} oversized`);
  if (scan.unattributable > 0)
    parts.push(`${scan.unattributable} with an unlisted execution`);
  return parts.length === 0
    ? null
    : `Not used for validation: ${parts.join(" · ")}.`;
};

/**
 * The prospective comparison. Same two counts as generation, recorded against
 * new evidence. Nothing here is a quality, latency or cost claim.
 */
export const prospectiveValidationLine = (
  validation: ProspectiveValidation,
): string => {
  const samples = validation.samples;
  return (
    `On ${samples} prospective decision${samples === 1 ? "" : "s"}: the production weights ranked the ` +
    `candidate that ran and succeeded first ${validation.baseline.top1Succeeded}/${samples} times, ` +
    `the proposal ${validation.proposed.top1Succeeded}/${samples} · ` +
    `${validation.baseline.top1NeverRan} against ${validation.proposed.top1NeverRan} first choices never ran · ` +
    `${validation.top1Changed} first choice${validation.top1Changed === 1 ? "" : "s"} changed`
  );
};

export const validationDigestLine = (
  validation: ProspectiveValidation,
): string =>
  `Validation digest ${validation.validationDigest.slice(0, 12)} · bound to proposal ` +
  `${validation.proposalFingerprint.slice(0, 12)} · evaluator v${validation.evaluatorVersion}`;

/** The backend's own eligibility verdict for one proposal. */
export const validationViewFor = (
  report: ProposalReport,
  proposal: Pick<WeightProposal, "proposalId">,
): ProposalValidationView | null =>
  report.validationStates.find((state) => state.proposalId === proposal.proposalId) ??
  null;

/** Approval is available only when the backend says the policy is satisfied. */
export const canApproveProposal = (
  report: ProposalReport,
  proposal: WeightProposal,
): boolean =>
  canDecideProposal(proposal) &&
  validationViewFor(report, proposal)?.approvalEligible === true;

export const approvalBlockedReason = (
  report: ProposalReport,
  proposal: WeightProposal,
): string | null => {
  if (!canDecideProposal(proposal)) return null;
  const view = validationViewFor(report, proposal);
  if (!view) return "Approval eligibility was not reported for this proposal.";
  return view.approvalEligible
    ? null
    : (view.blockedReason ?? "Approval is blocked by the validation policy.");
};

export const canValidateProposal = (
  report: ProposalReport,
  proposal: WeightProposal,
): boolean => canDecideProposal(proposal) && report.projectOpen;

/** Why no proposal can exist right now, in the gate's own terms. */
export const proposalBlockedReason = (report: ProposalReport): string | null => {
  if (!report.projectOpen)
    return "Open a project to read its recorded routing decisions.";
  switch (report.evidenceStatus) {
    case "no_evidence":
      return "No routing decision has been recorded yet, so there is nothing to evaluate.";
    case "insufficient_evidence":
      return `The evidence gate needs ${report.required} evaluable decisions; ${report.gate?.available ?? 0} are available. No proposal can be produced yet.`;
    case "ready":
      return report.gate?.passed
        ? null
        : "The evidence gate did not pass, so no proposal can be produced.";
    default:
      return "The evidence could not be read.";
  }
};

export const proposalDecisionLine = (proposal: WeightProposal): string | null =>
  decisionTimeLine(proposal.status, proposal.approvedAtMs, proposal.rejectedAtMs);

export const proposalCreatedLine = (createdAtMs: number): string => {
  const date = new Date(createdAtMs);
  return Number.isNaN(date.getTime())
    ? "Evaluated earlier"
    : `Evaluated ${date.toLocaleString()}`;
};

export const decisionTimeLine = (
  status: ProposalStatus,
  approvedAtMs: number | null,
  rejectedAtMs: number | null,
): string | null => {
  const value =
    status === "approved" ? approvedAtMs : status === "rejected" ? rejectedAtMs : null;
  if (value === null) return null;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return null;
  return `${status === "approved" ? "Approved" : "Rejected"} ${date.toLocaleString()}`;
};
