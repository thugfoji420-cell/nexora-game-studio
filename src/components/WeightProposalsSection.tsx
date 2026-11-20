import { useCallback, useEffect, useState } from "react";

import {
  canDecideProposal,
  canGenerateProposal,
  evidenceExclusionLine,
  evidenceScanLine,
  evidenceStatusLabel,
  evaluationLine,
  generateWeightProposal,
  getWeightProposals,
  presentWeightProposalError,
  proposalBlockedReason,
  proposalCreatedLine,
  proposalDecisionLine,
  proposalStatusLabel,
  weightChangesLine,
  weightSummaryLine,
  weightVectorLine,
  decideWeightProposal,
} from "../services/weightProposals";
import type { ProposalReport, WeightProposal } from "../types/routing";

/**
 * Phase 2A.23 — learned weight proposals.
 *
 * A proposal is an evaluated suggestion about the three evidence weights. The
 * section renders what the stored evidence actually contains, and a proposal only
 * exists when the gate passed and a bounded weight set strictly beat the
 * production weights on the recorded outcomes. Approving one records a decision
 * about an artifact; there is no control here that applies, promotes or changes a
 * production weight, because that capability does not exist in this phase.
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
  };
};

const ProposalCard = ({
  proposal,
  onDecide,
  busy,
}: {
  proposal: WeightProposal;
  onDecide: (proposal: WeightProposal, decision: "approve" | "reject") => void;
  busy: boolean;
}) => {
  const decidable = canDecideProposal(proposal);
  return (
    <div className="smart-routing__list">
      <div className="panel-label">
        {proposalStatusLabel(proposal.status)} · {proposal.changes.length} weight
        {proposal.changes.length === 1 ? "" : "s"} changed
      </div>
      <p className="smart-routing__meta">
        {proposalCreatedLine(proposal.createdAtMs)} · {proposal.evidence.samples} evaluated ·
        fingerprint {proposal.fingerprint.slice(0, 12)}
      </p>
      <p className="smart-routing__line">{weightChangesLine(proposal.changes)}</p>
      <p className="smart-routing__line">{weightSummaryLine(proposal)}</p>
      <p className="smart-routing__line">{evaluationLine(proposal.evaluation)}</p>
      {proposal.rationale.map((line) => (
        <p className="smart-routing__line smart-routing__meta" key={line}>
          {line}
        </p>
      ))}
      {proposal.limitations.map((line) => (
        <p className="smart-routing__line smart-routing__line--unknown" key={line}>
          {line}
        </p>
      ))}
      {proposal.evaluation.unavailableMetrics.map((line) => (
        <p className="smart-routing__line smart-routing__line--unknown" key={line}>
          {line}
        </p>
      ))}
      {proposalDecisionLine(proposal) && (
        <p className="smart-routing__meta">{proposalDecisionLine(proposal)}</p>
      )}
      {proposal.rejectionReason && (
        <p className="smart-routing__meta">Reason given: {proposal.rejectionReason}</p>
      )}
      {proposal.status === "stale" && (
        <p className="smart-routing__line smart-routing__line--unknown">
          The baseline weights or the evidence changed after this proposal was evaluated.
          It can no longer be approved.
        </p>
      )}
      {decidable && (
        <div className="smart-routing__actions">
          <button
            className="btn btn--primary"
            type="button"
            disabled={busy}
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
          ? "The evidence was evaluated. Nothing was applied: any proposal waits for your decision."
          : "The evidence was evaluated and no proposal was produced.",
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
        EVIDENCE-BASED · USER APPROVAL ONLY · NEVER APPLIED AUTOMATICALLY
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
      {proposals.length === 0 ? (
        <p className="smart-routing__line">
          No proposal exists. A proposal is only produced from recorded decisions that carry
          score components and a decided outcome.
        </p>
      ) : (
        proposals.map((proposal) => (
          <ProposalCard
            key={proposal.fingerprint}
            proposal={proposal}
            onDecide={decide}
            busy={busy}
          />
        ))
      )}
      <p className="smart-routing__line smart-routing__line--unknown">
        {report?.notice ??
          "Approved proposals do not modify production routing weights. Applying or promoting learned weights is not part of this phase."}
      </p>
    </div>
  );
};
