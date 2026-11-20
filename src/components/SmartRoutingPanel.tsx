import { useEffect, useState } from "react";
import {
  ROUTING_TASKS,
  candidateBlockerLines,
  candidateMissingLines,
  candidateReasonLines,
  candidateScoreLine,
  candidateStatusLabel,
  candidateTitle,
  calibrationCoverageLine,
  checkEvidenceIntegrity,
  integrityCheckLine,
  integrityFindingLine,
  integrityOutcomeLine,
  integrityScopeLine,
  integrityStatusLabel,
  calibrationExclusions,
  calibrationLevelLine,
  calibrationOrderingLine,
  calibrationSemanticsLine,
  calibrationStratumLine,
  completedJobCostLine,
  costCoverageLine,
  costDistributionLine,
  costEvidenceExclusions,
  costIntegrityLine,
  costOutcomeLine,
  costStratumLine,
  costStatusLine,
  currencyTotalLine,
  coverageExclusions,
  coverageLine,
  decisionLinkLine,
  evidenceBucketLabel,
  evidenceFreshnessLine,
  attemptsLine,
  failureLine,
  featureCannotLine,
  firstAttemptLine,
  getLearningReadiness,
  getRoutingQualityReport,
  guideProgressLine,
  healthAttributionLine,
  healthExclusionLine,
  healthLatestLine,
  healthNextStepLines,
  healthSummaryLine,
  inspectRoutingEvidence,
  inspectionPageLine,
  inspectionScanLine,
  jobCandidateSummary,
  jobCandidateVerdict,
  jobOutcomeLabel,
  latencyLine,
  linkRoutingDecisionJob,
  listDecisionJobCandidates,
  listLinkableJobs,
  listRoutingDecisions,
  outputEvaluationLabel,
  outputFeedbackAvailability,
  presentRoutingError,
  ratioLine,
  readinessStateLabel,
  recordAnalysisLine,
  recordEligibilityLabel,
  recommendRoute,
  recordRoutingFeedback,
  replayCheckCountsLine,
  replayCoverageLine,
  replayDecisionLine,
  replayDigestLine,
  replayIntegrityLabel,
  replayModeLine,
  replayOutcomeLine,
  replayScopeLine,
  retryIntegrityLine,
  retryRateLine,
  retryWaitLine,
  routingConfidenceLabel,
  routingOutcomeLabel,
  routingOutcomeTone,
  selectRoutingCandidate,
  selectionLabel,
  shadowAvailabilityLine,
  shadowCoverageLine,
  shadowDecisionLine,
  shadowEvidenceLine,
  shadowOrderLine,
  shadowResultLine,
  shadowScopeLine,
  shadowStatusLine,
  shadowStrategyDocLine,
  shadowStrategyLimitLine,
  shortDecisionId,
  shortJobId,
  stageEvidenceLine,
  stepStatusLabel,
  taskCategoryLabel,
} from "../services/routing";
import { proposalStatusLabel, validationStatusLabel } from "../services/weightProposals";
import { RoutingPreferencesSection } from "./RoutingPreferencesSection";
import { WeightProposalsSection } from "./WeightProposalsSection";
import type {
  AttributionJobReport,
  EvidenceBucket,
  EvidenceIntegrityReport,
  EvidenceHealth,
  EvidenceInspectionReport,
  LearningReadiness,
  LinkableJob,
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
/** The health buckets that can be opened as real records, in report order. */
const INSPECTABLE_BUCKETS: Array<[EvidenceBucket, keyof EvidenceHealth]> = [
  ["complete", "complete"],
  ["missing_scores", "missingScores"],
  ["no_choice", "noChoice"],
  ["unattributable", "unattributable"],
  ["not_linked", "notLinked"],
  ["job_deleted", "jobDeleted"],
  ["unfinished", "unfinished"],
  ["outcome_unknown", "outcomeUnknown"],
  ["unverifiable_identity", "unverifiableIdentity"],
];

const INSPECTION_PAGE_SIZE = 10;

export function SmartRoutingPanel() {
  const [category, setCategory] = useState<RoutingTaskCategory>("text_to_image");
  const [recommendation, setRecommendation] = useState<RouteRecommendation | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [decisions, setDecisions] = useState<RoutingDecision[]>([]);
  const [report, setReport] = useState<RoutingQualityReport | null>(null);
  const [jobId, setJobId] = useState("");
  const [recorded, setRecorded] = useState<RoutingDecision | null>(null);
  const [linkableJobs, setLinkableJobs] = useState<LinkableJob[]>([]);
  const [readiness, setReadiness] = useState<LearningReadiness | null>(null);
  const [inspection, setInspection] = useState<EvidenceInspectionReport | null>(null);
  const [inspectionBucket, setInspectionBucket] = useState<EvidenceBucket | null>(null);
  const [inspectionNextOffset, setInspectionNextOffset] = useState(0);
  const [inspectionLoading, setInspectionLoading] = useState(false);
  const [inspectionError, setInspectionError] = useState<string | null>(null);
  const [integrity, setIntegrity] = useState<EvidenceIntegrityReport | null>(null);
  const [integrityLoading, setIntegrityLoading] = useState(false);
  const [integrityError, setIntegrityError] = useState<string | null>(null);
  const [jobCandidates, setJobCandidates] = useState<Record<string, AttributionJobReport>>({});
  const [jobCandidateErrors, setJobCandidateErrors] = useState<Record<string, string>>({});
  const [jobCandidateBusy, setJobCandidateBusy] = useState<string | null>(null);
  const [recordNotice, setRecordNotice] = useState<string | null>(null);

  const refreshHistory = async () => {
    // History is optional; a project without an open database simply has none.
    // Readiness answers the no-project state itself, so one failed call must not
    // hide it — each result is settled on its own.
    const [history, quality, nextReadiness] = await Promise.allSettled([
      listRoutingDecisions(10, 0),
      getRoutingQualityReport(),
      getLearningReadiness(),
    ]);
    setDecisions(history.status === "fulfilled" ? history.value : []);
    setReport(quality.status === "fulfilled" ? quality.value : null);
    setReadiness(nextReadiness.status === "fulfilled" ? nextReadiness.value : null);
  };

  useEffect(() => {
    void refreshHistory();
  }, []);

  // Only real, existing jobs are offered for attribution, and only while the
  // decision still has no linked job. A failed lookup shows nothing rather than
  // inventing a candidate.
  useEffect(() => {
    const decisionId = recorded?.decisionId;
    const chosen = recorded?.selection === "recommended" || recorded?.selection === "alternative";
    if (!decisionId || recorded?.jobId || !chosen) {
      setLinkableJobs([]);
      return;
    }
    let cancelled = false;
    void listLinkableJobs(decisionId)
      .then((jobs) => {
        if (!cancelled) setLinkableJobs(jobs);
      })
      .catch(() => {
        if (!cancelled) setLinkableJobs([]);
      });
    return () => {
      cancelled = true;
    };
  }, [recorded?.decisionId, recorded?.selection, recorded?.jobId]);

  // Read-only: this audits stored facts and reports contradictions. It never
  // repairs a record, and a failure is shown instead of a clean state.
  const runIntegrity = async () => {
    setIntegrityLoading(true);
    setIntegrityError(null);
    try {
      setIntegrity(await checkEvidenceIntegrity());
    } catch (reason) {
      setIntegrityError(presentRoutingError(reason));
    } finally {
      setIntegrityLoading(false);
    }
  };

  // Read-only: a bucket click only asks the backend for that page. Nothing is
  // linked, repaired or analysed, and a failure is shown rather than emptied.
  const inspect = async (bucket: EvidenceBucket | null, offset = 0) => {
    setInspectionLoading(true);
    setInspectionError(null);
    setRecordNotice(null);
    setInspectionBucket(bucket);
    try {
      const next = await inspectRoutingEvidence({
        bucket,
        offset,
        limit: INSPECTION_PAGE_SIZE,
      });
      setInspection((previous) =>
        offset > 0 && previous
          ? { ...next, records: [...previous.records, ...next.records] }
          : next,
      );
      setInspectionNextOffset(offset + next.returned);
    } catch (reason) {
      setInspectionError(presentRoutingError(reason));
    } finally {
      setInspectionLoading(false);
    }
  };

  // Read-only: the list itself links nothing. An explicit click on a linkable
  // job goes through the existing validated link command.
  const findJobs = async (decisionId: string) => {
    setJobCandidateBusy(decisionId);
    setRecordNotice(null);
    try {
      const found = await listDecisionJobCandidates(decisionId);
      setJobCandidates((previous) => ({ ...previous, [decisionId]: found }));
      setJobCandidateErrors((previous) => {
        const next = { ...previous };
        delete next[decisionId];
        return next;
      });
    } catch (reason) {
      setJobCandidateErrors((previous) => ({
        ...previous,
        [decisionId]: presentRoutingError(reason),
      }));
    } finally {
      setJobCandidateBusy(null);
    }
  };

  const linkFoundJob = async (decisionId: string, jobId: string) => {
    setJobCandidateBusy(decisionId);
    setRecordNotice(null);
    try {
      await linkRoutingDecisionJob(decisionId, jobId);
      setRecordNotice(
        `Linked job ${shortJobId(jobId)} to decision ${shortDecisionId(
          decisionId,
        )}. Production routing is unchanged.`,
      );
      await refreshHistory();
      if (inspection) await inspect(inspectionBucket, 0);
    } catch (reason) {
      setJobCandidateErrors((previous) => ({
        ...previous,
        [decisionId]: presentRoutingError(reason),
      }));
    } finally {
      setJobCandidateBusy(null);
    }
  };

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

  const linkJob = async (knownJobId?: string) => {
    const decisionId = recorded?.decisionId ?? recommendation?.decisionId;
    const target = (knownJobId ?? jobId).trim();
    if (!decisionId || !target) return;
    setError(null);
    try {
      setRecorded(await linkRoutingDecisionJob(decisionId, target));
      setJobId("");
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

  const coverageRows = report
    ? [
        {
          label: "Provider identity",
          ratio: report.coverage.provider.ratio,
          status: report.coverage.provider.status,
          exclusions: [
            { label: "unknown", count: report.coverage.provider.unknown },
            { label: "unverifiable", count: report.coverage.provider.unverifiable },
            { label: "invalid", count: report.coverage.provider.invalid },
            { label: "no choice recorded", count: report.coverage.provider.notRecorded },
          ],
        },
        {
          label: "Model identity",
          ratio: report.coverage.model.ratio,
          status: report.coverage.model.status,
          exclusions: [
            { label: "model unknown", count: report.coverage.model.unknown },
            { label: "unverifiable", count: report.coverage.model.unverifiable },
            { label: "invalid", count: report.coverage.model.invalid },
            { label: "no choice recorded", count: report.coverage.model.notRecorded },
          ],
        },
        {
          label: "Job correlation",
          ratio: report.coverage.correlation.ratio,
          status: report.coverage.correlation.status,
          exclusions: [
            { label: "not linked", count: report.coverage.correlation.unlinked },
            { label: "job deleted", count: report.coverage.correlation.deletedJob },
            { label: "unverifiable link", count: report.coverage.correlation.unverifiable },
          ],
        },
        {
          label: "Known job outcome",
          ratio: report.coverage.outcomes.ratio,
          status: report.coverage.outcomes.status,
          exclusions: [
            { label: "still running", count: report.coverage.outcomes.nonTerminal },
            { label: "outcome unknown", count: report.coverage.outcomes.unknown },
            { label: "job deleted", count: report.coverage.outcomes.deletedJob },
          ],
        },
        {
          label: "Measured duration",
          ratio: report.coverage.duration.ratio,
          status: report.coverage.duration.status,
          exclusions: [
            { label: "timestamps missing", count: report.coverage.duration.missing },
            { label: "timestamps unusable", count: report.coverage.duration.invalid },
            { label: "still running", count: report.coverage.duration.pending },
          ],
        },
        {
          label: "Output reviewed",
          ratio: report.coverage.outputs.ratio,
          status: report.coverage.outputs.status,
          exclusions: [
            { label: "unreviewed", count: report.coverage.outputs.unreviewed },
            { label: "declared unknown", count: report.coverage.outputs.declaredUnknown },
            { label: "unattributable judgement", count: report.coverage.outputs.invalid },
          ],
        },
      ]
    : [];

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
            <>
              {linkableJobs.length > 0 ? (
                <>
                  <p className="smart-routing__line">
                    Existing jobs from the chosen provider that are not yet attributed:
                  </p>
                  <div className="smart-routing__actions">
                    {linkableJobs.slice(0, 5).map((job) => (
                      <button
                        className="btn btn--secondary"
                        type="button"
                        key={job.jobId}
                        onClick={() => void linkJob(job.jobId)}
                      >
                        {job.jobType} · {job.status}
                        {job.attemptCount > 1 ? ` · ${job.attemptCount} attempts` : ""}
                      </button>
                    ))}
                  </div>
                </>
              ) : (
                <p className="smart-routing__line smart-routing__line--unknown">
                  No unlinked job from this provider exists for this task yet. Create the job,
                  then reopen this decision to attribute its outcome.
                </p>
              )}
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
            </>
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
      <RoutingPreferencesSection />
      <WeightProposalsSection />
      <div className="smart-routing__list">
        <div className="panel-label">EVIDENCE HEALTH</div>
        {report ? (
          <>
            <p className="smart-routing__line">{healthSummaryLine(report.health)}</p>
            {healthExclusionLine(report.health) && (
              <p className="smart-routing__line smart-routing__line--unknown">
                Not complete: {healthExclusionLine(report.health)}.
              </p>
            )}
            <p className="smart-routing__line">{healthAttributionLine(report.health)}</p>
            <p className="smart-routing__line">{healthLatestLine(report.health)}</p>
            {healthNextStepLines(report.health).map((line) => (
              <p className="smart-routing__line" key={line}>
                {line}
              </p>
            ))}
            <p className="smart-routing__line smart-routing__line--unknown">
              A decision is complete only with at least two stored score components, a choice from
              that candidate list, a linked job whose provider verifies the choice, and a decided
              outcome. Nothing is reconstructed, and an unexecuted candidate is never a failure.
            </p>
          </>
        ) : (
          <p className="smart-routing__line smart-routing__line--unknown">
                        No evidence health is readable: routing decisions live inside a project, and no
            project is open.
          </p>
        )}
      </div>
      <div className="smart-routing__list">
        <div className="panel-label">EVIDENCE RECORDS</div>
        <p className="smart-routing__line">
          Inspect the real decision behind any Evidence Health count. This view is read-only: it
          links nothing, repairs nothing and runs no analysis.
        </p>
        {report && (
          <div>
            <div className="smart-routing__actions">
              <button
                className="btn btn--secondary"
                type="button"
                disabled={integrityLoading}
                onClick={() => void runIntegrity()}
              >
                {integrityLoading ? "Auditing evidence…" : "Check integrity"}
              </button>
            </div>
            {integrityError && (
              <div className="smart-routing__actions">
                <p className="smart-routing__error">{integrityError}</p>
                <button
                  className="btn btn--secondary"
                  type="button"
                  disabled={integrityLoading}
                  onClick={() => void runIntegrity()}
                >
                  Retry
                </button>
              </div>
            )}
            {integrity && (
              <>
                <p className="smart-routing__line">{integrityScopeLine(integrity)}</p>
                <p className="smart-routing__line">{integrityOutcomeLine(integrity)}</p>
                {integrity.checks.map((check) => (
                  <div className="smart-routing__candidate" key={check.id}>
                    <strong>{check.label}</strong>
                    <p className="smart-routing__meta">
                      {integrityStatusLabel(check.status)} · {integrityCheckLine(check)}
                    </p>
                    <p className="smart-routing__meta">{check.detail}</p>
                  </div>
                ))}
                {integrity.findings.map((finding, index) => (
                  <p
                    className="smart-routing__line smart-routing__line--unknown"
                    key={`${finding.kind}-${finding.decisionId ?? "history"}-${index}`}
                  >
                    {integrityFindingLine(finding)}
                  </p>
                ))}
                {integrity.findingsTruncated && (
                  <p className="smart-routing__meta">
                    Only the first {integrity.findings.length} contradictions are listed; the
                    counts above cover every scanned record.
                  </p>
                )}
                {integrity.notes.map((note) => (
                  <p className="smart-routing__meta" key={note}>
                    {note}
                  </p>
                ))}
              </>
            )}
          </div>
        )}
        {!report ? (
          <p className="smart-routing__line smart-routing__line--unknown">
            Open a project to inspect its routing records.
          </p>
        ) : report.health.decisions === 0 ? (
          <p className="smart-routing__line smart-routing__line--unknown">
            No routing decision has been recorded, so there are no records to inspect.
          </p>
        ) : (
          <>
            <div className="smart-routing__actions smart-routing__actions--wrap">
              <button
                className={`btn ${inspectionBucket === null ? "btn--primary" : "btn--secondary"}`}
                type="button"
                disabled={inspectionLoading}
                onClick={() => void inspect(null)}
              >
                All · {report.health.decisions}
              </button>
              {INSPECTABLE_BUCKETS.filter(([, field]) => Number(report.health[field]) > 0).map(
                ([bucket, field]) => (
                  <button
                    className={`btn ${
                      inspectionBucket === bucket ? "btn--primary" : "btn--secondary"
                    }`}
                    type="button"
                    key={bucket}
                    disabled={inspectionLoading}
                    onClick={() => void inspect(bucket)}
                  >
                    {evidenceBucketLabel(bucket)} · {report.health[field]}
                  </button>
                ),
              )}
            </div>
            {inspectionLoading && (
              <p className="smart-routing__meta">Reading evidence records…</p>
            )}
            {inspectionError && (
              <div className="smart-routing__actions">
                <p className="smart-routing__error">{inspectionError}</p>
                <button
                  className="btn btn--secondary"
                  type="button"
                  disabled={inspectionLoading}
                  onClick={() => void inspect(inspectionBucket, 0)}
                >
                  Retry
                </button>
              </div>
            )}
            {inspection && (
              <div className="smart-routing__list">
                <p className="smart-routing__line">{inspectionScanLine(inspection)}</p>
                <p className="smart-routing__meta">{inspectionPageLine(inspection)}</p>
                {recordNotice && <p className="smart-routing__meta">{recordNotice}</p>}
                {inspection.records.length === 0 ? (
                  <p className="smart-routing__line smart-routing__line--unknown">
                    No record in this bucket. Nothing was omitted.
                  </p>
                ) : (
                  inspection.records.map((record) => (
                    <div className="smart-routing__candidate" key={record.decisionId}>
                      <strong>
                        {taskCategoryLabel(record.taskCategory as RoutingTaskCategory)} ·{" "}
                        {shortDecisionId(record.decisionId)}
                      </strong>
                      <span className="smart-routing__meta">
                        {" "}· {new Date(record.decidedAtMs).toLocaleString()}
                      </span>
                      <p className="smart-routing__line">
                        {record.selected
                          ? `Chosen: ${record.selected.providerId} · ${
                              record.selected.modelId ?? "model unknown"
                            }${record.choiceValid ? "" : " (not among the offered candidates)"}`
                          : "No candidate was chosen"}
                      </p>
                      <p className="smart-routing__meta">
                        Candidates:{" "}
                        {record.candidates.length === 0
                          ? "none recorded"
                          : record.candidates
                              .map(
                                (candidate) =>
                                  `${candidate.providerId}/${candidate.modelId ?? "model unknown"}`,
                              )
                              .join(" · ")}
                      </p>
                      <p className="smart-routing__line">
                        {record.job
                          ? `Job ${shortJobId(record.job.jobId)} · ${
                              record.job.status ?? "status unknown"
                            } · ${jobOutcomeLabel(record.job.outcome)}${
                              record.job.exists ? "" : " · job row missing"
                            }`
                          : "No linked job"}
                      </p>
                      <p className="smart-routing__line">{recordEligibilityLabel(record)}</p>
                      {record.exclusion && (
                        <>
                          <p className="smart-routing__line smart-routing__line--unknown">
                            Excluded: {record.exclusion.label} — {record.exclusion.detail}
                          </p>
                          <p className="smart-routing__line">
                            Next: {record.exclusion.action}
                          </p>
                        </>
                      )}
                      <p className="smart-routing__meta">{recordAnalysisLine(record)}</p>
                      {record.bucket === "not_linked" && (
                        <div>
                          <div className="smart-routing__actions">
                            <button
                              className="btn btn--secondary"
                              type="button"
                              disabled={jobCandidateBusy === record.decisionId}
                              onClick={() => void findJobs(record.decisionId)}
                            >
                              {jobCandidateBusy === record.decisionId
                                ? "Checking jobs…"
                                : "Check real jobs"}
                            </button>
                          </div>
                          {jobCandidateErrors[record.decisionId] && (
                            <p className="smart-routing__error">
                              {jobCandidateErrors[record.decisionId]}
                            </p>
                          )}
                          {jobCandidates[record.decisionId] && (
                            <div>
                              <p className="smart-routing__meta">
                                {jobCandidates[record.decisionId].scanned} unlinked job
                                {jobCandidates[record.decisionId].scanned === 1 ? "" : "s"} scanned ·{" "}
                                {jobCandidates[record.decisionId].candidates.length} shown
                                {jobCandidates[record.decisionId].truncated
                                  ? " · bounded list, more may exist"
                                  : ""}
                              </p>
                              {jobCandidates[record.decisionId].candidates.length === 0 ? (
                                <p className="smart-routing__line smart-routing__line--unknown">
                                  No existing unlinked job was found for this decision.
                                </p>
                              ) : (
                                jobCandidates[record.decisionId].candidates.map((candidate) => (
                                  <div
                                    className="smart-routing__candidate"
                                    key={candidate.jobId}
                                  >
                                    <strong>
                                      {candidate.jobType} · {shortJobId(candidate.jobId)}
                                    </strong>
                                    <p className="smart-routing__line">
                                      {jobCandidateSummary(candidate)}
                                    </p>
                                    <p className="smart-routing__meta">
                                      {jobCandidateVerdict(candidate)}
                                    </p>
                                    {candidate.linkable && (
                                      <button
                                        className="btn btn--secondary"
                                        type="button"
                                        disabled={jobCandidateBusy === record.decisionId}
                                        onClick={() =>
                                          void linkFoundJob(record.decisionId, candidate.jobId)
                                        }
                                      >
                                        Link this job
                                      </button>
                                    )}
                                  </div>
                                ))
                              )}
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  ))
                )}
                {inspection.pageTruncated && (
                  <div className="smart-routing__actions">
                    <button
                      className="btn btn--secondary"
                      type="button"
                      disabled={inspectionLoading}
                      onClick={() => void inspect(inspectionBucket, inspectionNextOffset)}
                    >
                      Show more records
                    </button>
                  </div>
                )}
                {inspection.notes.map((note) => (
                  <p className="smart-routing__line smart-routing__line--unknown" key={note}>
                    {note}
                  </p>
                ))}
              </div>
            )}
          </>
        )}
      </div>
      {readiness && (
        <div className="smart-routing__list">
          <div className="panel-label">LEARNING READINESS</div>
          <p className="smart-routing__line">
            <strong>{readinessStateLabel(readiness.state)}</strong> — {readiness.headline}
          </p>
          <p className="smart-routing__line">{readiness.detail}</p>
          <p className="smart-routing__line">
            {readiness.evidence.learningEligible} of {readiness.evidence.required} learning-eligible ·{" "}
            {readiness.evidence.complete} complete · {readiness.evidence.incomplete} incomplete
          </p>
          {readiness.blockingGate && (
            <p className="smart-routing__line smart-routing__line--unknown">
              Blocking gate: {readiness.blockingGate}.
            </p>
          )}
          <p className="smart-routing__line">Next action: {readiness.nextAction}</p>
          {readiness.proposal && (
            <p className="smart-routing__line">
              Latest proposal: {proposalStatusLabel(readiness.proposal.status)} · validation{" "}
              {readiness.proposal.validationStatus
                ? validationStatusLabel(readiness.proposal.validationStatus)
                : "not run"}{" "}
              · {readiness.proposal.pending} pending · {readiness.proposal.approved} approved ·{" "}
              {readiness.proposal.rejected} rejected · {readiness.proposal.stale} stale
            </p>
          )}
          <details className="smart-routing__details" open={!readiness.evidence.gatePassed}>
            <summary>
              FIRST EVIDENCE — WHAT TO DO NEXT · {guideProgressLine(readiness.steps)}
            </summary>
            {readiness.steps.map((step) => (
              <p
                className={`smart-routing__step smart-routing__step--${step.status}`}
                key={step.id}
              >
                <strong>{stepStatusLabel(step.status)}</strong> · {step.title} — {step.detail}
              </p>
            ))}
          </details>
          <details className="smart-routing__details">
            <summary>LEARNING FEATURES — WHAT EACH CAN AND CANNOT DO</summary>
            {readiness.features.map((feature) => (
              <div className="smart-routing__candidate" key={feature.id}>
                <strong>{feature.name}</strong>
                <span className="smart-routing__meta">
                  {" "}· {feature.readOnly ? "read-only" : "records your action"} · production:{" "}
                  {feature.affectsProduction}
                </span>
                <p className="smart-routing__line">{feature.purpose}</p>
                <p className="smart-routing__meta">Consumes: {feature.consumes}</p>
                <p className="smart-routing__meta">Requires: {feature.requirement}</p>
                <p className="smart-routing__meta">Produces: {feature.produces}</p>
                <p className="smart-routing__line smart-routing__line--unknown">
                  {featureCannotLine(feature)}
                </p>
              </div>
            ))}
          </details>
          {readiness.notices.map((notice) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={notice}>
              {notice}
            </p>
          ))}
        </div>
      )}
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
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">HOW MUCH OF THIS EVIDENCE IS USABLE</div>
          <p className="smart-routing__line">
            {report.coverage.decisions} recorded decision
            {report.coverage.decisions === 1 ? "" : "s"}
            {report.coverage.jobsWithoutDecision > 0
              ? ` · ${report.coverage.jobsWithoutDecision} job${
                  report.coverage.jobsWithoutDecision === 1 ? "" : "s"
                } without a routing decision (excluded)`
              : ""}
          </p>
          {coverageRows.map((row) => (
            <p className="smart-routing__line" key={row.label}>
              {coverageLine(row.label, row.ratio, row.status)}
              {coverageExclusions(row.exclusions) ? ` · ${coverageExclusions(row.exclusions)}` : ""}
            </p>
          ))}
          {report.coverage.byTask.map((task) => (
            <p className="smart-routing__line" key={task.taskCategory}>
              {taskCategoryLabel(task.taskCategory as RoutingTaskCategory)} ·{" "}
              {coverageLine(
                `${task.decisions} decision${task.decisions === 1 ? "" : "s"}, providers verified`,
                task.providerRatio,
                task.providerStatus,
              )}
              {task.providers.length > 0
                ? ` · ${task.providers
                    .map(
                      (provider) =>
                        `${provider.providerId} (${provider.verifiedModelIdentities}/${provider.decisions} models known${
                          provider.unknownModelIdentities > 0
                            ? `, ${provider.unknownModelIdentities} unknown`
                            : ""
                        })`,
                    )
                    .join(" · ")}`
                : ""}
            </p>
          ))}
          {report.coverage.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>{note}</p>
          ))}
        </div>
      )}
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">LATENCY EVIDENCE</div>
          <p className="smart-routing__line">
            {report.latency.jobs} job{report.latency.jobs === 1 ? "" : "s"} measured from stored
            timestamps only
          </p>
          <p className="smart-routing__line">{latencyLine("Queue wait", report.latency.queue)}</p>
          <p className="smart-routing__line">{latencyLine("Execution", report.latency.execution)}</p>
          <p className="smart-routing__line">{latencyLine("End to end", report.latency.endToEnd)}</p>
          <p className="smart-routing__line smart-routing__line--unknown">
            {stageEvidenceLine(report.latency.stages)}
          </p>
          {report.latency.byTask.map((stratum) => (
            <p className="smart-routing__line" key={`task-${stratum.task}`}>
              {taskCategoryLabel(stratum.task as RoutingTaskCategory)} · {stratum.jobs} job
              {stratum.jobs === 1 ? "" : "s"} · {latencyLine("queue", stratum.queue)} ·
              {" "}
              {latencyLine("execution", stratum.execution)}
            </p>
          ))}
          {report.latency.byProvider.map((stratum) => (
            <p className="smart-routing__line" key={`provider-${stratum.task}-${stratum.provider}`}>
              {stratum.provider} · {taskCategoryLabel(stratum.task as RoutingTaskCategory)} ·
              {" "}
              {latencyLine("execution", stratum.execution)} ·
              {" "}
              {latencyLine("end to end", stratum.endToEnd)}
            </p>
          ))}
          {report.latency.byModel.map((stratum) => (
            <p
              className="smart-routing__line"
              key={`model-${stratum.task}-${stratum.provider}-${stratum.model ?? "unknown"}`}
            >
              {stratum.provider} · {stratum.model ?? "model unknown"} ·
              {" "}
              {latencyLine("execution", stratum.execution)}
            </p>
          ))}
          {report.latency.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>{note}</p>
          ))}
        </div>
      )}
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">RETRY &amp; ATTEMPT EVIDENCE</div>
          <p className="smart-routing__line">
            {report.retries.jobs} job{report.retries.jobs === 1 ? "" : "s"} ·{" "}
            {report.retries.eligible} ran at least one attempt ·{" "}
            {report.retries.neverStarted} never started
          </p>
          <p className="smart-routing__line">
            {retryRateLine(report.retries.retryRate, report.retries.neverStarted)}
          </p>
          <p className="smart-routing__line">
            {ratioLine("Completed on first attempt", report.retries.firstAttemptCompletion)}
          </p>
          <p className="smart-routing__line">{firstAttemptLine(report.retries.firstAttempt)}</p>
          <p className="smart-routing__line">{attemptsLine(report.retries.attempts)}</p>
          {report.retries.failures.failedJobs > 0 && (
            <p className="smart-routing__line">{failureLine(report.retries.failures)}</p>
          )}
          <p className="smart-routing__line">{retryWaitLine(report.retries.retryWait)}</p>
          {report.retries.quota.parks > 0 && (
            <p className="smart-routing__line">
              Quota: {report.retries.quota.parks} park
              {report.retries.quota.parks === 1 ? "" : "s"} across{" "}
              {report.retries.quota.parkedJobs} job
              {report.retries.quota.parkedJobs === 1 ? "" : "s"} — waiting, not failures
            </p>
          )}
          <p className="smart-routing__line smart-routing__line--unknown">
            {retryIntegrityLine(report.retries.integrity, report.retries.jobs)}
          </p>
          {report.retries.byTask.map((stratum) => (
            <p className="smart-routing__line" key={`retry-task-${stratum.task}`}>
              {taskCategoryLabel(stratum.task as RoutingTaskCategory)} · {stratum.jobs} job
              {stratum.jobs === 1 ? "" : "s"} ·{" "}
              {ratioLine("retried", stratum.retryRate)} · {stratum.firstAttemptCompleted}{" "}
              completed first try · {stratum.exhausted} exhausted
            </p>
          ))}
          {report.retries.byProvider.map((stratum) => (
            <p
              className="smart-routing__line"
              key={`retry-provider-${stratum.task}-${stratum.provider}`}
            >
              {stratum.provider} · {taskCategoryLabel(stratum.task as RoutingTaskCategory)} ·
              {" "}
              {ratioLine("retried", stratum.retryRate)}
            </p>
          ))}
          {report.retries.byModel.map((stratum) => (
            <p
              className="smart-routing__line"
              key={`retry-model-${stratum.task}-${stratum.provider}-${stratum.model ?? "unknown"}`}
            >
              {stratum.provider} · {stratum.model ?? "model unknown"} ·{" "}
              {ratioLine("retried", stratum.retryRate)}
            </p>
          ))}
          {report.retries.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>{note}</p>
          ))}
        </div>
      )}
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">COST EVIDENCE</div>
          <p className="smart-routing__line">{costStatusLine(report.cost)}</p>
          <p className="smart-routing__line">
            {report.cost.population.jobs} job{report.cost.population.jobs === 1 ? "" : "s"} ·{" "}
            {report.cost.population.withVerifiedCost} with verified cost ·{" "}
            {report.cost.population.missing} missing · {report.cost.integrity.records} cost record
            {report.cost.integrity.records === 1 ? "" : "s"}
          </p>
          <p className="smart-routing__line">{costCoverageLine(report.cost.coverage)}</p>
          {costEvidenceExclusions(report.cost.coverage) && (
            <p className="smart-routing__line smart-routing__line--unknown">
              Not in verified cost: {costEvidenceExclusions(report.cost.coverage)}
            </p>
          )}
          {report.cost.actual.length > 0 && (
            <p className="smart-routing__line">Recorded actual cost:</p>
          )}
          {report.cost.actual.map((total) => (
            <p className="smart-routing__line" key={`cost-actual-${total.currency}`}>
              {currencyTotalLine(total)}
            </p>
          ))}
          {report.cost.estimated.length > 0 && (
            <p className="smart-routing__line smart-routing__line--unknown">
              Estimates — kept apart from actual cost:
            </p>
          )}
          {report.cost.estimated.map((total) => (
            <p className="smart-routing__line" key={`cost-estimate-${total.currency}`}>
              {currencyTotalLine(total)}
            </p>
          ))}
          {report.cost.distribution.map((distribution) => (
            <p className="smart-routing__line" key={`cost-distribution-${distribution.currency}`}>
              {costDistributionLine(distribution)}
            </p>
          ))}
          {report.cost.perCompletedJob.map((entry) => (
            <p className="smart-routing__line" key={`cost-completed-${entry.currency}`}>
              {completedJobCostLine(entry)}
            </p>
          ))}
          {report.cost.sourceAvailable &&
            report.cost.byProvider.map((stratum) => (
              <p
                className="smart-routing__line"
                key={`cost-provider-${stratum.task}-${stratum.provider}`}
              >
                {costStratumLine(
                  `${stratum.provider} · ${taskCategoryLabel(stratum.task as RoutingTaskCategory)}`,
                  stratum,
                )}
              </p>
            ))}
          {report.cost.sourceAvailable &&
            report.cost.byModel.map((stratum) => (
              <p
                className="smart-routing__line"
                key={`cost-model-${stratum.task}-${stratum.provider}-${stratum.model ?? "unknown"}`}
              >
                {costStratumLine(
                  `${stratum.provider} · ${stratum.model ?? "model unknown"} · ${taskCategoryLabel(
                    stratum.task as RoutingTaskCategory,
                  )}`,
                  stratum,
                )}
              </p>
            ))}
          {report.cost.sourceAvailable &&
            report.cost.byTask.map((stratum) => (
              <p className="smart-routing__line" key={`cost-task-${stratum.task}`}>
                {costStratumLine(taskCategoryLabel(stratum.task as RoutingTaskCategory), stratum)}
              </p>
            ))}
          {report.cost.sourceAvailable &&
            report.cost.byOutcome.map((entry) => (
              <p className="smart-routing__line" key={`cost-outcome-${entry.outcome}`}>
                {costOutcomeLine(entry)}
              </p>
            ))}
          <p className="smart-routing__line smart-routing__line--unknown">
            {costIntegrityLine(report.cost.integrity)}
          </p>
          {!report.cost.sourceAvailable &&
            report.cost.futureRequirements.map((requirement) => (
              <p className="smart-routing__line smart-routing__line--unknown" key={requirement}>
                To record actual cost: {requirement}
              </p>
            ))}
          {report.cost.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>
              {note}
            </p>
          ))}
        </div>
      )}
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">CONFIDENCE CALIBRATION</div>
          <p className="smart-routing__line">
            {calibrationSemanticsLine(report.calibration.semantics)}
          </p>
          <p className="smart-routing__line smart-routing__line--unknown">
            {report.calibration.semantics.numericBins.reason}
          </p>
          <p className="smart-routing__line">
            {calibrationCoverageLine(report.calibration.coverage)}
          </p>
          {calibrationExclusions(report.calibration.coverage) && (
            <p className="smart-routing__line smart-routing__line--unknown">
              Not in the success rate: {calibrationExclusions(report.calibration.coverage)}
            </p>
          )}
          {report.calibration.levels.map((level) => (
            <p className="smart-routing__line" key={`calibration-${level.level}`}>
              {calibrationLevelLine(level)}
            </p>
          ))}
          <p className="smart-routing__line">{calibrationOrderingLine(report.calibration.ordering)}</p>
          {report.calibration.byTask.map((stratum) => (
            <p className="smart-routing__line" key={`calibration-task-${stratum.label}`}>
              {calibrationStratumLine(
                taskCategoryLabel(stratum.label as RoutingTaskCategory),
                stratum,
              )}
            </p>
          ))}
          {report.calibration.byProvider.map((stratum) => (
            <p className="smart-routing__line" key={`calibration-provider-${stratum.label}`}>
              {calibrationStratumLine(stratum.label, stratum)}
            </p>
          ))}
          {report.calibration.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>
              {note}
            </p>
          ))}
        </div>
      )}
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">OFFLINE REPLAY</div>
          <p className="smart-routing__line">{replayScopeLine(report.replay)}</p>
          <p className="smart-routing__line">
            {replayCoverageLine(report.replay.coverage)}
          </p>
          <p className="smart-routing__line">{replayCheckCountsLine(report.replay.checks)}</p>
          <p className="smart-routing__line">{replayOutcomeLine(report.replay.outcomes)}</p>
          <p className="smart-routing__line">{replayDigestLine(report.replay)}</p>
          {report.replay.modes.map((mode) => (
            <p
              className={`smart-routing__line${
                mode.performed ? "" : " smart-routing__line--unknown"
              }`}
              key={`replay-mode-${mode.mode}`}
            >
              {replayModeLine(mode)}
            </p>
          ))}
          {report.replay.decisions.map((decision) => (
            <div className="smart-routing__candidate" key={`replay-${decision.decisionId}`}>
              <strong>{replayIntegrityLabel(decision.integrity)}</strong>
              <span className="smart-routing__meta"> · {decision.recordedOutcome}</span>
              <p className="smart-routing__line">{replayDecisionLine(decision)}</p>
              {decision.findings.map((finding) => (
                <p
                  className="smart-routing__line smart-routing__line--unknown"
                  key={`${decision.decisionId}-${finding}`}
                >
                  {finding}
                </p>
              ))}
            </div>
          ))}
          {report.replay.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>
              {note}
            </p>
          ))}
        </div>
      )}
      {report && (
        <div className="smart-routing__list">
          <div className="panel-label">SHADOW RANKING</div>
          <p className="smart-routing__line">{shadowScopeLine(report.shadowRanking)}</p>
          <p className="smart-routing__line">{shadowStatusLine(report.shadowRanking)}</p>
          {shadowAvailabilityLine(report.shadowRanking) && (
            <p className="smart-routing__line smart-routing__line--unknown">
              {shadowAvailabilityLine(report.shadowRanking)}
            </p>
          )}
          <p className="smart-routing__line">
            {shadowCoverageLine(report.shadowRanking.coverage)}
          </p>
          <p className="smart-routing__line">
            {shadowEvidenceLine(report.shadowRanking.evidence)}
          </p>
          {report.shadowRanking.strategies.map((strategy) => (
            <div key={`shadow-strategy-${strategy.strategy}`}>
              <p className="smart-routing__line">{shadowStrategyDocLine(strategy)}</p>
              <p className="smart-routing__line smart-routing__line--unknown">
                {shadowStrategyLimitLine(strategy)}
              </p>
            </div>
          ))}
          {report.shadowRanking.results.map((result) => (
            <p className="smart-routing__line" key={`shadow-result-${result.strategy}`}>
              {shadowResultLine(result)}
            </p>
          ))}
          {report.shadowRanking.decisions.map((decision) => (
            <div className="smart-routing__candidate" key={`shadow-${decision.decisionId}`}>
              <strong>
                {taskCategoryLabel(decision.taskCategory as RoutingTaskCategory)}
              </strong>
              <span className="smart-routing__meta"> · shadowed</span>
              <p className="smart-routing__line">{shadowDecisionLine(decision)}</p>
              {decision.comparisons
                .filter((comparison) => comparison.strategy !== "recorded_baseline")
                .map((comparison) => (
                  <p
                    className={`smart-routing__line${
                      comparison.ranked ? "" : " smart-routing__line--unknown"
                    }`}
                    key={`shadow-order-${decision.decisionId}-${comparison.strategy}`}
                  >
                    {shadowOrderLine(decision, comparison)}
                  </p>
                ))}
            </div>
          ))}
          {report.shadowRanking.notes.map((note) => (
            <p className="smart-routing__line smart-routing__line--unknown" key={note}>
              {note}
            </p>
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
