import { useCallback, useEffect, useState } from "react";

import {
  approvalBlockedReason,
  canApproveProposal,
  canDecideProposal,
  canGenerateProposal,
  canValidateProposal,
  cutoffLine,
  decideWeightProposal,
  evaluationLine,
  evidenceExclusionLine,
  evidenceScanLine,
  evidenceStatusLabel,
  generateWeightProposal,
  generationLine,
  getWeightProposals,
  presentWeightProposalError,
  proposalBlockedReason,
  proposalCreatedLine,
  proposalDecisionLine,
  proposalStatusLabel,
  prospectiveValidationLine,
  validateWeightProposal,
  validationDigestLine,
  validationExclusionLine,
  validationScanLine,
  validationStatusLabel,
  weightChangesLine,
  weightSummaryLine,
  weightVectorLine,
} from "../services/weightProposals";
import type { ProposalReport, WeightProposal } from "../types/routing";

/**
 * Phase 2A.23/2A.24 — learned weight proposals with prospective validation.
 *
 * A proposal is an evaluated suggestion about the three evidence weights. The
 * section renders two distinct datasets: the decisions a proposal was generated
 * from (frozen at its boundary) and the strictly newer decisions a validation is
 * allowed to use. Approving one records a decision about an artifact; there is no
 * control here that applies, promotes or changes a production weight, because
 * that capability does not exist in this phase.
 *
 * The section works without a project open: it then reports that no evidence is
 * readable instead of hiding or inventing one.
 */

/**
 * The section's own state, derived from the report. It is a pure function so the
 * gating is testable without a DOM renderer (the project has none).
 */
export type ProposalSectionState =
  | { kind: "loading" }
  | { kind: "blocked"; reason: string }
  | {
      kind: "ready";
      canGenerate: boolean;
      pending: number;
      approved: number;
      rejected: number;
      stale: number;
      awaitingValidation: number;
      validationPassed: number;
    };

export const sectionState = (report: ProposalReport | null): ProposalSectionState => {
  if (!report) return { kind: "loading" };
  const blocked = proposalBlockedReason(report);
  if (blocked) return { kind: "blocked", reason: blocked };
  const count = (status: WeightProposal["status"]) =>
    report.proposals.filter((proposal) => proposal.status === status).length;
  return {
    kind: "ready",
    canGenerate: canGenerateProposal(report),
    pending: count("pending_approval"),
    approved: count("approved"),
    rejected: count("rejected"),
    stale: count("stale"),
    awaitingValidation: report.proposals.filter(
      (proposal) =>
        proposal.status === "pending_approval" &&
        proposal.validation?.status !== "validation_passed",
    ).length,
    validationPassed: report.proposals.filter(
      (proposal) => proposal.validation?.status === "validation_passed",
    ).length,
  };
};

const ValidationBlock = ({
  proposal,
  report,
}: {
  proposal: WeightProposal;
  report: ProposalReport;
}) => {
  const validation = proposal.validation;
  const needsEvidence =
    !validation || validation.status === "no_validation_evidence";
  return (
    <>
      <div className="panel-label">PROSPECTIVE VALIDATION</div>
      <p className="smart-routing__line smart-routing__line--unknown">
        {report.validationNotice}
      </p>
      {validation ? (
        <>
          <p className="smart-routing__line">
            {validationStatusLabel(validation.status)} ·{" "}
            {validation.samples}/{validation.required} prospective decisions · evaluated{" "}
            {cutoffLine(validation.evaluatedAtMs)}
          </p>
          <p className="smart-routing__line">
            {prospectiveValidationLine(validation)}
          </p>
          <p className="smart-routing__meta">{validationDigestLine(validation)}</p>
          {validation.reasons.slice(0, 3).map((line) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={line}>
              {line}
            </p>
          ))}
          {validation.unavailableMetrics.map((line) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={line}>
              {line}
            </p>
          ))}
        </>
      ) : (
        <p className="smart-routing__line">
          Prospective validation has not been run for this proposal.{" "}
          {validationScanLine(report.validation, report.validationMinimum)}
        </p>
      )}
      {needsEvidence && (
        <p className="smart-routing__line">
          No prospective validation evidence is available yet. A proposal cannot be
          independently validated or approved until sufficient new routing decisions with
          recorded outcomes exist.
        </p>
      )}
      {validation && validation.status !== "no_validation_evidence" && (
        <p className="smart-routing__line">
          Validation cutoff: decisions recorded at or before{" "}
          {cutoffLine(validation.cutoffMs)} are never used.
        </p>
      )}
    </>
  );
};

const ProposalCard = ({
  proposal,
  report,
  onDecide,
  onValidate,
  busy,
}: {
  proposal: WeightProposal;
  report: ProposalReport;
  onDecide: (proposal: WeightProposal, decision: "approve" | "reject") => void;
  onValidate: (proposal: WeightProposal) => void;
  busy: boolean;
}) => {
  const decidable = canDecideProposal(proposal);
  const validatable = canValidateProposal(report, proposal);
  const eligible = canApproveProposal(report, proposal);
  const blocked = approvalBlockedReason(report, proposal);
  return (
    <div className="smart-routing__list">
      <div className="panel-label">
        {proposalStatusLabel(proposal.status)} · {proposal.changes.length} weight
        {proposal.changes.length === 1 ? "" : "s"} changed
      </div>
      <p className="smart-routing__meta">
        {proposalCreatedLine(proposal.createdAtMs)} · fingerprint{" "}
        {proposal.fingerprint.slice(0, 12)}
      </p>
      <p className="smart-routing__line">{generationLine(proposal)}</p>
      <p className="smart-routing__line">{weightChangesLine(proposal.changes)}</p>
      <p className="smart-routing__line">{weightSummaryLine(proposal)}</p>
      <p className="smart-routing__line">{evaluationLine(proposal.evaluation)}</p>
      {proposal.rationale.map((line) => (
        <p className="smart-routing__line smart-routing__meta" key={line}>
          {line}
        </p>
      ))}
      {proposal.limitations
        .filter((line) => !line.startsWith("The preference term"))
        .map((line) => (
          <p className="smart-routing__line smart-routing__line--unknown" key={line}>
            {line}
          </p>
        ))}
      <ValidationBlock proposal={proposal} report={report} />
      {proposal.status === "pending_approval" && (
        <p
          className={
            eligible
              ? "smart-routing__line"
              : "smart-routing__line smart-routing__line--unknown"
          }
        >
          {eligible
            ? "Approval is available: prospective validation passed. Approving it still applies nothing."
            : `Approval is blocked: ${blocked ?? "prospective validation has not passed."}`}
        </p>
      )}
      {proposalDecisionLine(proposal) && (
        <p className="smart-routing__meta">{proposalDecisionLine(proposal)}</p>
      )}
      {proposal.rejectionReason && (
        <p className="smart-routing__meta">Reason given: {proposal.rejectionReason}</p>
      )}
      {proposal.status === "stale" && (
        <p className="smart-routing__line smart-routing__line--unknown">
          The baseline weights or the frozen generation evidence changed after this
          proposal was evaluated. It can no longer be validated or approved.
        </p>
      )}
      {decidable && (
        <div className="smart-routing__actions">
          <button
            className="btn btn--secondary"
            type="button"
            disabled={busy || !validatable}
            onClick={() => onValidate(proposal)}
          >
            Validate
          </button>
          <button
            className="btn btn--primary"
            type="button"
            disabled={busy || !eligible}
            onClick={() => onDecide(proposal, "approve")}
          >
            Approve
          </button>
          <button
            className="btn btn--secondary"
            type="button"
            disabled={busy}
            onClick={() => onDecide(proposal, "reject")}
          >
            Reject
          </button>
        </div>
      )}
    </div>
  );
};

export const WeightProposalsSection = () => {
  const [report, setReport] = useState<ProposalReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setBusy(true);
    try {
      setReport(await getWeightProposals());
      setError(null);
    } catch (problem) {
      setError(presentWeightProposalError(problem));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const generate = async () => {
    setBusy(true);
    setStatus(null);
    try {
      const next = await generateWeightProposal();
      setReport(next);
      setError(null);
      setStatus(
        next.proposals.length > 0
          ? "The evidence was evaluated. Nothing was applied: a proposal still needs prospective validation and your decision."
          : "The evidence was evaluated and no proposal was produced.",
      );
    } catch (problem) {
      setError(presentWeightProposalError(problem));
    } finally {
      setBusy(false);
    }
  };

  const runValidation = async (proposal: WeightProposal) => {
    setBusy(true);
    setStatus(null);
    try {
      const next = await validateWeightProposal({
        proposalId: proposal.proposalId,
        fingerprint: proposal.fingerprint,
      });
      setReport(next);
      setError(null);
      const state = next.validationStates.find(
        (entry) => entry.proposalId === proposal.proposalId,
      );
      setStatus(
        state?.approvalEligible
          ? "Prospective validation passed. Approval records a review decision only; no weight is applied."
          : "Prospective validation was evaluated on evidence recorded after the proposal was frozen. No production weight changed.",
      );
    } catch (problem) {
      setError(presentWeightProposalError(problem));
    } finally {
      setBusy(false);
    }
  };

  const decide = async (proposal: WeightProposal, decision: "approve" | "reject") => {
    if (decision === "approve") {
      const confirmed = window.confirm(
        "Approve this proposal?\n\nThis records your approval of the artifact only. Production routing weights are not changed and nothing is promoted.",
      );
      if (!confirmed) return;
    }
    let reason: string | undefined;
    if (decision === "reject" && typeof window.prompt === "function") {
      reason = window.prompt("Why reject this proposal? (optional)") ?? undefined;
    }
    setBusy(true);
    try {
      const next = await decideWeightProposal({
        proposalId: proposal.proposalId,
        decision,
        reason,
        fingerprint: proposal.fingerprint,
      });
      setReport(next);
      setError(null);
      setStatus(
        decision === "approve"
          ? "Approved. Production routing weights are unchanged."
          : "Rejected. Production routing weights are unchanged.",
      );
    } catch (problem) {
      setError(presentWeightProposalError(problem));
    } finally {
      setBusy(false);
    }
  };

  const state = sectionState(report);
  const blocked = state.kind === "blocked" ? state.reason : null;
  const canGenerate = state.kind === "ready" && state.canGenerate;
  const proposals = report?.proposals ?? [];

  return (
    <div className="smart-routing__list">
      <div className="panel-label">LEARNED WEIGHT PROPOSALS</div>
      <p className="smart-routing__meta">
        EVIDENCE-BASED · PROSPECTIVE VALIDATION · USER APPROVAL ONLY · NEVER APPLIED
        AUTOMATICALLY
      </p>
      {report && (
        <p className="smart-routing__line">
          Production weights: {weightVectorLine(report.baseline)}
        </p>
      )}
      {error && <p className="smart-routing__error">{error}</p>}
      <p className="smart-routing__line">
        {report
          ? `${evidenceStatusLabel(report.evidenceStatus)} · ${evidenceScanLine(report.evidence)}`
          : "Reading the recorded routing evidence..."}
      </p>
      {report?.evidence && evidenceExclusionLine(report.evidence) && (
        <p className="smart-routing__line smart-routing__line--unknown">
          {evidenceExclusionLine(report.evidence)}
        </p>
      )}
      {report?.projectOpen &&
        report.evidenceReasons.slice(0, 3).map((reason) => (
          <p className="smart-routing__line smart-routing__line--unknown" key={reason}>
            {reason}
          </p>
        ))}
      {blocked && <p className="smart-routing__line smart-routing__line--unknown">{blocked}</p>}
      <div className="smart-routing__actions">
        <button
          className="btn btn--secondary"
          type="button"
          disabled={busy}
          onClick={() => void load()}
        >
          {busy ? "Reading..." : "Check evidence"}
        </button>
        <button
          className="btn btn--primary"
          type="button"
          disabled={busy || !canGenerate}
          onClick={() => void generate()}
        >
          Generate proposal
        </button>
      </div>
      {status && <p className="smart-routing__meta">{status}</p>}
      {report && proposals.length === 0 && (
        <p className="smart-routing__line">
          No proposal exists. A proposal is only produced from recorded decisions that
          carry score components and a decided outcome, and it is only approvable after
          prospective validation.
        </p>
      )}
      {report &&
        proposals.map((proposal) => (
          <ProposalCard
            key={proposal.fingerprint}
            proposal={proposal}
            report={report}
            onDecide={decide}
            onValidate={runValidation}
            busy={busy}
          />
        ))}
      <p className="smart-routing__line smart-routing__line--unknown">
        {report?.approvalNotice ??
          "Approval records a review decision only and never changes a production weight."}
      </p>
      <p className="smart-routing__line smart-routing__line--unknown">
        {report?.notice ??
          "Approved proposals do not modify production routing weights. Applying or promoting learned weights is not part of this phase."}
      </p>
    </div>
  );
};
