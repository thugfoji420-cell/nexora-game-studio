import { useEffect, useState } from "react";
import {
  ROUTING_TASKS,
  candidateBlockerLines,
  candidateMissingLines,
  candidateReasonLines,
  candidateScoreLine,
  candidateStatusLabel,
  candidateTitle,
  decisionLinkLine,
  evidenceFreshnessLine,
  getRoutingQualityReport,
  jobOutcomeLabel,
  linkRoutingDecisionJob,
  listRoutingDecisions,
  outputEvaluationLabel,
  outputFeedbackAvailability,
  presentRoutingError,
  ratioLine,
  recommendRoute,
  recordRoutingFeedback,
  routingConfidenceLabel,
  routingOutcomeLabel,
  routingOutcomeTone,
  selectRoutingCandidate,
  selectionLabel,
  taskCategoryLabel,
} from "../services/routing";
import type {
  RouteRecommendation,
  RoutingDecision,
  RoutingIdentity,
  RoutingQualityReport,
  RoutingTaskCategory,
} from "../types/routing";

/**
 * Phase 2A.13/2A.14 — inspect the routing recommendation and record what
 * actually happened.
 *
 * The panel only asks the decision service what it would recommend. It has no
 * run button and never creates a job: choosing a candidate here records a
 * choice, and linking a job merely attributes one the user already started.
 */
export function SmartRoutingPanel() {
  const [category, setCategory] = useState<RoutingTaskCategory>("text_to_image");
  const [recommendation, setRecommendation] = useState<RouteRecommendation | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [decisions, setDecisions] = useState<RoutingDecision[]>([]);
  const [report, setReport] = useState<RoutingQualityReport | null>(null);
  const [jobId, setJobId] = useState("");
  const [recorded, setRecorded] = useState<RoutingDecision | null>(null);

  const refreshHistory = async () => {
    try {
      const [history, quality] = await Promise.all([
        listRoutingDecisions(10, 0),
        getRoutingQualityReport(),
      ]);
      setDecisions(history);
      setReport(quality);
    } catch {
      // History is optional; a project without an open database simply has none.
      setDecisions([]);
      setReport(null);
    }
  };

  useEffect(() => {
    void refreshHistory();
  }, []);

  const requestRecommendation = async () => {
    setPending(true);
    setError(null);
    setRecorded(null);
    setJobId("");
    try {
      const next = await recommendRoute({ category });
      setRecommendation(next);
      await refreshHistory();
      setRecorded(next.decisionId ? (await listRoutingDecisions(10, 0))[0] ?? null : null);
    } catch (reason) {
      setError(presentRoutingError(reason));
    } finally {
      setPending(false);
    }
  };

  const choose = async (
    selection: "recommended" | "alternative" | "dismissed",
    candidate: RoutingIdentity | null,
  ) => {
    if (!recommendation?.decisionId) return;
    setError(null);
    try {
      setRecorded(await selectRoutingCandidate(recommendation.decisionId, selection, candidate));
      await refreshHistory();
    } catch (reason) {
      setError(presentRoutingError(reason));
    }
  };

  const linkJob = async () => {
    if (!recommendation?.decisionId || !jobId.trim()) return;
    setError(null);
    try {
      setRecorded(await linkRoutingDecisionJob(recommendation.decisionId, jobId.trim()));
      await refreshHistory();
    } catch (reason) {
      setError(presentRoutingError(reason));
    }
  };

  const judgeOutput = async (evaluation: "accepted" | "rejected") => {
    if (!recommendation?.decisionId) return;
    setError(null);
    try {
      setRecorded(await recordRoutingFeedback(recommendation.decisionId, evaluation));
      await refreshHistory();
    } catch (reason) {
      setError(presentRoutingError(reason));
    }
  };

  const identityOf = (candidate: { providerId: string; modelId: string | null }): RoutingIdentity => ({
    providerId: candidate.providerId,
    modelId: candidate.modelId,
  });

  const outputFeedback = outputFeedbackAvailability(recorded);

  const evidenceSection = recommendation?.decisionId && (
    <div className="smart-routing__list">
      <div className="panel-label">RECORD THE OUTCOME (OPTIONAL)</div>
      <p className="smart-routing__line">
        {recorded ? decisionLinkLine(recorded) : decisionLinkLine(null)} — recording starts nothing.
      </p>
      {(!recorded || recorded.selection === "none") && (
        <div className="smart-routing__actions">
          {recommendation.recommended && (
            <button
              className="btn btn--secondary"
              type="button"
              onClick={() => {
                const best = recommendation.recommended;
                if (best) void choose("recommended", identityOf(best));
              }}
            >
              I&apos;ll use this one
            </button>
          )}
          {recommendation.alternatives.map((candidate) => (
            <button
              className="btn btn--secondary"
              type="button"
              key={`${candidate.providerId}:${candidate.modelId ?? "unknown"}`}
              onClick={() => void choose("alternative", identityOf(candidate))}
            >
              Use {candidateTitle(candidate)}
            </button>
          ))}
          <button className="btn btn--secondary" type="button" onClick={() => void choose("dismissed", null)}>
            Dismiss
          </button>
        </div>
      )}
      {recorded && (recorded.selection === "recommended" || recorded.selection === "alternative") && (
        <div className="smart-routing__list">
          <p className="smart-routing__line">{selectionLabel(recorded.selection)}</p>
          {recorded.jobId ? (
            <>
              <p className="smart-routing__line">
                Linked job {recorded.jobStatus ?? "unknown"} · {jobOutcomeLabel(recorded.jobOutcome)}
              </p>
              {outputFeedback.available ? (
                <div className="smart-routing__actions">
                  <button className="btn btn--secondary" type="button" onClick={() => void judgeOutput("accepted")}>
                    Output accepted
                  </button>
                  <button className="btn btn--secondary" type="button" onClick={() => void judgeOutput("rejected")}>
                    Output rejected
                  </button>
                </div>
              ) : (
                <p className="smart-routing__line smart-routing__line--unknown" data-output-feedback="unavailable">
                  {outputFeedback.reason}
                </p>
              )}
              <p className="smart-routing__line">{outputEvaluationLabel(recorded.outputEvaluation)}</p>
            </>
          ) : (
            <div className="smart-routing__actions">
              <input
                aria-label="Existing job id"
                placeholder="job id you created"
                value={jobId}
                onChange={(event) => setJobId(event.target.value)}
              />
              <button className="btn btn--secondary" type="button" disabled={!jobId.trim()} onClick={() => void linkJob()}>
                Link job
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );

  const recommendationBody = recommendation && (
    <div className="smart-routing__result">
      <div className="smart-routing__headline">
        <span className={`routing-badge routing-badge--${routingOutcomeTone(recommendation.outcome)}`}>
          {routingOutcomeLabel(recommendation.outcome)}
        </span>
        <span className="smart-routing__confidence">{routingConfidenceLabel(recommendation.confidence)}</span>
        <small>{evidenceFreshnessLine(recommendation)}</small>
      </div>
      <p className="smart-routing__task">
        Interpreted as <strong>{taskCategoryLabel(recommendation.classification.category)}</strong>
        {recommendation.classification.evidence[0] ? ` — ${recommendation.classification.evidence[0]}` : ""}
      </p>
      {recommendation.recommended ? (
        <div className="smart-routing__candidate smart-routing__candidate--best">
          <strong>{candidateTitle(recommendation.recommended)}</strong>
          <span className="smart-routing__meta">
            {" · "}
            {recommendation.recommended.providerLabel}
            {recommendation.recommended.remote ? " · cloud" : " · local"}
            {candidateScoreLine(recommendation.recommended)
              ? ` · ${candidateScoreLine(recommendation.recommended)}`
              : ""}
          </span>
          <ul>
            {[...recommendation.reasons, ...candidateReasonLines(recommendation.recommended)].map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </div>
      ) : (
        <ul>
          {recommendation.reasons.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      )}
      {recommendation.alternatives.length > 0 && (
        <div className="smart-routing__list">
          <div className="panel-label">ALTERNATIVES</div>
          {recommendation.alternatives.map((candidate) => (
            <div className="smart-routing__candidate" key={`${candidate.providerId}:${candidate.registryId ?? "provider"}`}>
              <strong>{candidateTitle(candidate)}</strong>
              <span className="smart-routing__meta">
                {" · "}
                {candidate.providerLabel} · {candidateStatusLabel(candidate)}
                {candidateScoreLine(candidate) ? ` · ${candidateScoreLine(candidate)}` : ""}
              </span>
              {candidateReasonLines(candidate).map((line) => (
                <p className="smart-routing__line" key={line}>{line}</p>
              ))}
              {candidateMissingLines(candidate).map((line) => (
                <p className="smart-routing__line smart-routing__line--unknown" key={line}>Unknown: {line}</p>
              ))}
            </div>
          ))}
        </div>
      )}
      {recommendation.tradeOffs.length > 0 && (
        <div className="smart-routing__list">
          <div className="panel-label">TRADE-OFFS</div>
          {recommendation.tradeOffs.map((line) => (
            <p className="smart-routing__line" key={line}>{line}</p>
          ))}
        </div>
      )}
      {recommendation.unknowns.length > 0 && (
        <div className="smart-routing__list">
          <div className="panel-label">UNKNOWNS</div>
          {recommendation.unknowns.map((line) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={line}>{line}</p>
          ))}
        </div>
      )}
      {recommendation.blocked.length > 0 && (
        <div className="smart-routing__list">
          <div className="panel-label">NOT USABLE</div>
          {recommendation.blocked.map((candidate) => (
            <div className="smart-routing__candidate smart-routing__candidate--blocked" key={`${candidate.providerId}:${candidate.registryId ?? "provider"}`}>
              <strong>{candidateTitle(candidate)}</strong>
              <span className="smart-routing__meta"> · {candidate.providerLabel} · {candidateStatusLabel(candidate)}</span>
              {candidateBlockerLines(candidate).map((line) => (
                <p className="smart-routing__line" key={line}>{line}</p>
              ))}
            </div>
          ))}
        </div>
      )}
      <p className="smart-routing__advisory">{recommendation.advisory}</p>
      {evidenceSection}
    </div>
  );

  return (
    <div className="smart-routing">
      <div className="smart-routing__header">
        <div>
          <div className="panel-label">SMART ROUTING</div>
          <h2>What would NEXORA pick?</h2>
        </div>
        <div className="smart-routing__actions">
          <select
            aria-label="Task to route"
            value={category}
            onChange={(event) => setCategory(event.target.value as RoutingTaskCategory)}
          >
            {ROUTING_TASKS.map((task) => (
              <option key={task.value} value={task.value}>{task.label}</option>
            ))}
          </select>
          <button className="btn btn--secondary" type="button" disabled={pending} onClick={() => void requestRecommendation()}>
            {pending ? "Thinking..." : "Recommend"}
          </button>
        </div>
      </div>
      <p className="smart-routing__intro">
        A recommendation from the capability, model, availability and resource evidence NEXORA already holds.
        Nothing starts, loads or spends: the choice stays yours.
      </p>
      {error && <p className="smart-routing__error">{error}</p>}
      {recommendationBody}
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">WHAT THE RECORDED EVIDENCE SHOWS</div>
          <p className="smart-routing__line">
            {report.decisions} recorded decision{report.decisions === 1 ? "" : "s"} · {report.linkedJobs} linked jobs
          </p>
          <p className="smart-routing__line">
            {ratioLine("Recommendation acceptance", report.recommendationAcceptance)}
          </p>
          <p className="smart-routing__line">{ratioLine("Job success", report.jobSuccess)}</p>
          <p className="smart-routing__line">{ratioLine("Output acceptance", report.outputAcceptance)}</p>
          {report.outputs.invalid > 0 && (
            <p className="smart-routing__line smart-routing__line--unknown">
              {report.outputs.invalid} output judgement{report.outputs.invalid === 1 ? "" : "s"} excluded: the linked job is missing or did not succeed.
            </p>
          )}
          {report.byTask.map((task) => (
            <p className="smart-routing__line" key={task.taskCategory}>
              {taskCategoryLabel(task.taskCategory as RoutingTaskCategory)} · {task.decisions} decisions ·{" "}
              {ratioLine("jobs succeeded", task.jobSuccess)}
            </p>
          ))}
          {report.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>{note}</p>
          ))}
        </div>
      )}
      {decisions.length > 0 && (
        <div className="smart-routing__list">
          <div className="panel-label">DECISION HISTORY</div>
          {decisions.map((decision) => (
            <div className="smart-routing__candidate" key={decision.decisionId}>
              <strong>{taskCategoryLabel(decision.taskCategory as RoutingTaskCategory)}</strong>
              <span className="smart-routing__meta"> · {decisionLinkLine(decision)}</span>
              <p className="smart-routing__line">
                {decision.selected
                  ? `${decision.selected.providerId} · ${decision.selected.modelId ?? "model unknown"}`
                  : "No candidate selected"}
                {decision.rating ? ` · rated ${decision.rating}/5` : ""}
              </p>
              <p className="smart-routing__line">{outputEvaluationLabel(decision.outputEvaluation)}</p>
              {decision.summary.snapshotStale && (
                <p className="smart-routing__line smart-routing__line--unknown">
                  Evidence snapshot was already stale when this was decided.
                </p>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
