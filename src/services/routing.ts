import { invoke } from "@tauri-apps/api/core";
import type {
  RoutingPreferenceEntry,
  RoutingPreferenceKind,
  RoutingPreferences,
} from "../types/routing";
import type {
  CalibrationCoverage,
  CalibrationSemantics,
  CalibrationStatus,
  CoverageStatus,
  LevelCalibration,
  OrderingAssessment,
  OrderingVerdict,
  OrdinalLevel,
  StratumCalibration,
  AttemptCounts,
  CompletedJobCost,
  CostCoverage,
  CostCoverageState,
  CostIntegrity,
  CostOutcome,
  CostReport,
  CostStratum,
  CurrencyDistribution,
  CurrencyTotal,
  FailureCounts,
  FirstAttemptCounts,
  AttributionJobCandidate,
  AttributionJobReport,
  EvidenceBucket,
  EvidenceIntegrityReport,
  IntegrityCheck,
  IntegrityCheckStatus,
  IntegrityFinding,
  EvidenceHealth,
  EvidenceInspectionReport,
  EvidenceLevel,
  EvidenceRecordView,
  GuideStatus,
  GuideStep,
  LatencyMetric,
  LearningFeature,
  LearningReadiness,
  LinkableJob,
  ReadinessState,
  LatencyReport,
  OutputEvaluation,
  OutcomeCost,
  Ratio,
  ReplayCheckCounts,
  ReplayCoverage,
  ReplayIntegrity,
  ReplayMode,
  ReplayModeId,
  ReplayOutcomes,
  ReplayReport,
  ReplayedDecision,
  RouteCandidate,
  RouteIntent,
  RouteRecommendation,
  RouteRequirements,
  RetryIntegrity,
  RetryWait,
  RecordedJobOutcome,
  RoutingConfidence,
  RoutingDecision,
  RoutingIdentity,
  RoutingOutcome,
  RoutingQualityReport,
  RoutingSelection,
  RoutingTaskCategory,
  ShadowCoverage,
  ShadowDecision,
  ShadowEvidence,
  ShadowRankingReport,
  ShadowStatus,
  ShadowStrategyComparison,
  ShadowStrategyDoc,
  ShadowStrategyId,
  ShadowStrategyResult,
  ShadowStrategyStatus,
  ShadowCandidate,
  StageEvidence,
} from "../types/routing";

/**
 * Phase 2A.13 — ask for a routing recommendation.
 *
 * Decision only: the backend classifies the task, reads the existing
 * capability/model/availability/admission evidence and explains its ranking.
 * It never creates a job, starts an engine or spends credit, so this call is
 * safe to make freely. `refreshModels` runs the existing read-only model scan;
 * the default keeps everything on the in-memory cache.
 */
export const recommendRoute = (
  intent: RouteIntent,
  requirements: RouteRequirements = {},
  refreshModels = false,
): Promise<RouteRecommendation> =>
  invoke<RouteRecommendation>("recommend_task_route", { intent, requirements, refreshModels });

export const ROUTING_TASKS: { value: RoutingTaskCategory; label: string }[] = [
  { value: "text_to_image", label: "Text to image" },
  { value: "text_to_video", label: "Text to video" },
  { value: "image_to_video", label: "Image to video" },
  { value: "text_to_3d", label: "Text to 3D" },
  { value: "image_to_3d", label: "Image to 3D" },
  { value: "mesh_processing", label: "Mesh processing" },
  { value: "image_to_image", label: "Image to image (unsupported)" },
];

const outcomeLabels: Record<RoutingOutcome, string> = {
  recommended: "RECOMMENDED",
  multiple_suitable_candidates: "MULTIPLE SUITABLE",
  needs_user_choice: "NEEDS YOUR CHOICE",
  needs_more_information: "NEEDS MORE INFO",
  needs_review: "NEEDS REVIEW",
  no_compatible_provider: "NO COMPATIBLE PROVIDER",
  resource_blocked: "RESOURCE BLOCKED",
  unsupported_task: "UNSUPPORTED",
};

export const routingOutcomeLabel = (outcome: RoutingOutcome | string): string =>
  outcomeLabels[outcome as RoutingOutcome] ?? String(outcome).toUpperCase().replace(/_/g, " ");

/** A tone per outcome so "blocked" and "recommended" can never look alike. */
export const routingOutcomeTone = (outcome: RoutingOutcome | string): string => {
  switch (outcome) {
    case "recommended":
      return "recommended";
    case "multiple_suitable_candidates":
    case "needs_user_choice":
      return "choice";
    case "resource_blocked":
    case "no_compatible_provider":
      return "blocked";
    case "unsupported_task":
      return "unsupported";
    default:
      return "unknown";
  }
};

const confidenceLabels: Record<RoutingConfidence, string> = {
  high: "HIGH CONFIDENCE",
  medium: "MEDIUM CONFIDENCE",
  low: "LOW CONFIDENCE",
  unknown: "UNKNOWN CONFIDENCE",
};

export const routingConfidenceLabel = (confidence: RoutingConfidence | string): string =>
  confidenceLabels[confidence as RoutingConfidence] ?? "UNKNOWN CONFIDENCE";

export const taskCategoryLabel = (category: RoutingTaskCategory | null | undefined): string => {
  if (!category) return "Unclassified task";
  return (
    ROUTING_TASKS.find((task) => task.value === category)?.label ??
    category.replace(/_/g, " ").replace(/\b\w/g, (letter) => letter.toUpperCase())
  );
};

/**
 * A candidate's title. A model id is shown only when the registry genuinely
 * holds one; otherwise the provider is named and the model stays unknown.
 */
export const candidateTitle = (candidate: RouteCandidate): string =>
  candidate.modelId ?? `${candidate.providerLabel} (model unknown)`;

export const candidateStatusLabel = (candidate: RouteCandidate): string => {
  if (candidate.eligibility === "blocked") return "BLOCKED";
  if (candidate.rank === 1) return "RECOMMENDED";
  return candidate.rank ? `ALTERNATIVE #${candidate.rank}` : "ELIGIBLE";
};

/** Facts the backend recorded, verbatim — never re-worded into a claim. */
export const candidateReasonLines = (candidate: RouteCandidate): string[] => [
  ...candidate.advantages,
  ...candidate.limitations,
];

export const candidateMissingLines = (candidate: RouteCandidate): string[] =>
  candidate.missingEvidence;

export const candidateBlockerLines = (candidate: RouteCandidate): string[] =>
  candidate.blockers.map((blocker) => `${blocker.kind}: ${blocker.detail}`);

export const candidateScoreLine = (candidate: RouteCandidate): string | null => {
  if (!candidate.score) return null;
  const score = candidate.score;
  return `score ${score.total} (compat ${score.compatibility} · availability ${score.availability} · admission ${score.admission} · preference ${score.preference})`;
};

export const evidenceFreshnessLine = (recommendation: RouteRecommendation): string => {
  const evidence = recommendation.evidence;
  const snapshot = !evidence.snapshotAvailable
    ? "no machine measurement"
    : evidence.snapshotStale
      ? "stale snapshot"
      : `snapshot ${Math.max(0, Math.round(evidence.snapshotAgeMs / 1000))}s old`;
  const models = evidence.modelsDiscovered ? "models discovered" : "models not discovered";
  return `${snapshot} · ${models}`;
};

export const presentRoutingError = (error: unknown): string =>
  typeof error === "string" ? error : error instanceof Error ? error.message : "Routing failed";

/**
 * Phase 2A.14 — record what the user chose, which user-created job ran, and
 * whether they accepted the output. Every call is evidence only: nothing here
 * starts, retries or switches anything.
 */
export const selectRoutingCandidate = (
  decisionId: string,
  selection: Exclude<RoutingSelection, "none">,
  candidate: RoutingIdentity | null = null,
): Promise<RoutingDecision> =>
  invoke<RoutingDecision>("select_routing_candidate", {
    decisionId,
    selection,
    providerId: candidate?.providerId ?? null,
    modelId: candidate?.modelId ?? null,
  });

export const linkRoutingDecisionJob = (decisionId: string, jobId: string): Promise<RoutingDecision> =>
  invoke<RoutingDecision>("link_routing_decision_job", { decisionId, jobId });

export const recordRoutingFeedback = (
  decisionId: string,
  evaluation: OutputEvaluation,
  rating: number | null = null,
  note: string | null = null,
): Promise<RoutingDecision> =>
  invoke<RoutingDecision>("record_routing_feedback", { decisionId, evaluation, rating, note });

export const listRoutingDecisions = (limit = 20, offset = 0): Promise<RoutingDecision[]> =>
  invoke<RoutingDecision[]>("list_routing_decisions", { limit, offset });

export const getRoutingQualityReport = (): Promise<RoutingQualityReport> =>
  invoke<RoutingQualityReport>("get_routing_quality_report");

/**
 * Phase 2A.25 — the real, already-created jobs that may be attributed to this
 * decision. Read only: it creates nothing and links nothing by itself.
 */
export const listLinkableJobs = (decisionId: string): Promise<LinkableJob[]> =>
  invoke<LinkableJob[]>("list_linkable_routing_jobs", { decisionId });

/** How much of the recorded evidence can actually support learning. */
export const healthSummaryLine = (health: EvidenceHealth): string => {
  if (health.decisions === 0)
    return "No routing decision has been recorded yet, so there is nothing to attribute.";
  return (
    `${health.decisions} recorded decision${health.decisions === 1 ? "" : "s"} · ` +
    `${health.complete} complete · ${health.incomplete} incomplete`
  );
};

const HEALTH_EXCLUSIONS: Array<[keyof EvidenceHealth, string]> = [
  ["missingScores", "missing candidate scores"],
  ["noChoice", "no choice recorded"],
  ["unattributable", "choice not among the candidates"],
  ["notLinked", "no linked job"],
  ["jobDeleted", "job deleted"],
  ["unfinished", "job still running"],
  ["outcomeUnknown", "outcome not recognised"],
  ["unverifiableIdentity", "provider identity unverified"],
];

/** Only the exclusion reasons that actually happened, with their counts. */
export const healthExclusionLine = (health: EvidenceHealth): string | null => {
  const parts = HEALTH_EXCLUSIONS.filter(([key]) => Number(health[key]) > 0).map(
    ([key, label]) => `${health[key]} ${label}`,
  );
  return parts.length === 0 ? null : parts.join(" · ");
};

/** Verified execution and a decided outcome, counted apart from completeness. */
export const healthAttributionLine = (health: EvidenceHealth): string =>
  `${health.outcomeAttributable} with a verified execution and a decided outcome · ` +
  `${health.learningEligible} eligible for learning`;

export const healthLatestLine = (health: EvidenceHealth): string =>
  health.latestDecidedAtMs === null
    ? "No decision timestamp to show."
    : `Most recent decision: ${new Date(health.latestDecidedAtMs).toLocaleString()}`;

/**
 * Phase 2A.26 — one next action for each exclusion that actually happened. The
 * text never suggests repairing a record by guessing.
 */
const HEALTH_NEXT_STEPS: Array<[keyof EvidenceHealth, string, string]> = [
  [
    "missingScores",
    "missing candidate scores",
    "historical decisions without at least two stored score components cannot be used for score-based learning; record a new decision.",
  ],
  [
    "noChoice",
    "no choice recorded",
    "choose one of the offered candidates, or dismiss the recommendation.",
  ],
  [
    "unattributable",
    "choice not among the candidates",
    "the chosen identity cannot be attributed; record a new choice from the offered candidates.",
  ],
  [
    "notLinked",
    "no linked job",
    "link each recorded choice to the real completed job that ran it.",
  ],
  [
    "jobDeleted",
    "job deleted",
    "the linked job no longer exists, so its outcome cannot be verified; nothing can recover this record.",
  ],
  [
    "unfinished",
    "job still running",
    "there is no terminal result yet; wait for the job to finish.",
  ],
  [
    "outcomeUnknown",
    "outcome not recognised",
    "check the job in Jobs before it can be read as success or failure.",
  ],
  [
    "unverifiableIdentity",
    "provider identity unverified",
    "execution could not be verified against the chosen provider; the record stays excluded from learning.",
  ],
];

export const healthNextStepLines = (health: EvidenceHealth): string[] =>
  HEALTH_NEXT_STEPS.filter(([key]) => Number(health[key]) > 0).map(
    ([key, label, message]) => `${health[key]}× ${label}: ${message}`,
  );

/** Readiness labels are presentation only; the state itself is backend-computed. */
const READINESS_STATE_LABELS: Record<ReadinessState, string> = {
  no_project: "No project open",
  no_decisions: "No routing decision recorded",
  evidence_incomplete: "Evidence incomplete",
  collecting_evidence: "Collecting evidence",
  analysis_ready: "Analysis available",
  validation_collecting: "Collecting prospective evidence",
  validation_blocked: "Validation did not pass",
  validation_stale: "Validation stale",
  approval_pending: "Awaiting your decision",
  approved: "Approved (not activated)",
  rejected: "Rejected",
};

export const readinessStateLabel = (state: ReadinessState): string =>
  READINESS_STATE_LABELS[state] ?? "Unknown state";

export const stepStatusLabel = (status: GuideStatus): string => {
  switch (status) {
    case "done":
      return "Done";
    case "next":
      return "Next";
    default:
      return "Pending";
  }
};

/** Done steps are counted, never estimated as a percentage. */
export const guideProgressLine = (steps: GuideStep[]): string => {
  const done = steps.filter((step) => step.status === "done").length;
  return `${done} of ${steps.length} steps done`;
};

/** The capability's hard limit, in its own words. */
export const featureCannotLine = (feature: LearningFeature): string =>
  `Cannot: ${feature.cannot} Production: ${feature.affectsProduction}.`;

export const getLearningReadiness = (): Promise<LearningReadiness> =>
  invoke<LearningReadiness>("get_learning_readiness");

// ---------------------------------------------------------------------------
// Phase 2A.27 — record inspection
// ---------------------------------------------------------------------------

/**
 * One bounded page of the real decisions behind an evidence bucket. Read-only:
 * it links nothing, repairs nothing and runs no analysis.
 */
export const inspectRoutingEvidence = (input: {
  bucket: EvidenceBucket | null;
  offset?: number;
  limit?: number;
}): Promise<EvidenceInspectionReport> =>
  invoke<EvidenceInspectionReport>("inspect_routing_evidence", {
    bucket: input.bucket,
    offset: input.offset ?? 0,
    limit: input.limit ?? 10,
  });

/** Bounded, read-only audit of the stored evidence. Nothing is repaired. */
export const checkEvidenceIntegrity = (): Promise<EvidenceIntegrityReport> =>
  invoke<EvidenceIntegrityReport>("check_evidence_integrity");

export const integrityStatusLabel = (status: IntegrityCheckStatus): string => {
  switch (status) {
    case "clean":
      return "No contradiction in the records examined";
    case "issues":
      return "Contradiction found";
    case "unverified":
      return "No contradiction, but a required fact is unverified";
    case "not_checked":
      return "Not checked — nothing in scope";
  }
};

export const integrityScopeLine = (report: EvidenceIntegrityReport): string =>
  `${report.decisionsScanned} decisions audited${
    report.scanTruncated
      ? ` · scan bound ${report.scanLimit}, older records were not audited`
      : " · whole stored history"
  } · ${report.checksPerformed} of ${report.checks.length} checks examined a record`;

export const integrityOutcomeLine = (report: EvidenceIntegrityReport): string =>
  `${report.contradictoryRecords} records with contradictions · ${report.unverifiedRecords} with unverified facts`;

export const integrityCheckLine = (check: IntegrityCheck): string =>
  `${check.examined} examined · ${check.contradictions} contradictory · ${check.unverified} unverified`;

export const integrityFindingLine = (finding: IntegrityFinding): string => {
  const where = finding.decisionId ? `Decision ${finding.decisionId}` : "Whole history";
  return `${where} · ${finding.detail} · Next: ${finding.action}`;
};

/** The real unlinked jobs considered for one decision, with reasons. */
export const listDecisionJobCandidates = (
  decisionId: string,
): Promise<AttributionJobReport> =>
  invoke<AttributionJobReport>("list_decision_job_candidates", { decisionId });

export const jobCandidateSummary = (candidate: AttributionJobCandidate): string =>
  `${candidate.jobType} · ${candidate.status} · ${candidate.providerId ?? "no provider"}/${
    candidate.modelId ?? "model unknown"
  } · ${candidate.terminal ? "terminal" : "not terminal"}`;

export const jobCandidateVerdict = (candidate: AttributionJobCandidate): string =>
  candidate.linkable
    ? "Linkable: it is not linked elsewhere, matches this task, provider and model."
    : `Not linkable: ${candidate.reason ?? "no reason was reported."}`;

export const EVIDENCE_BUCKET_LABELS: Record<EvidenceBucket, string> = {
  complete: "Complete",
  missing_scores: "Missing candidate scores",
  no_choice: "No choice recorded",
  unattributable: "Choice not among the candidates",
  not_linked: "No linked job",
  job_deleted: "Linked job deleted",
  unfinished: "Job still unfinished",
  outcome_unknown: "Outcome not recognised",
  unverifiable_identity: "Provider identity unverified",
};

export const evidenceBucketLabel = (bucket: EvidenceBucket | string): string =>
  EVIDENCE_BUCKET_LABELS[bucket as EvidenceBucket] ?? "Unknown bucket";

/** A stable short identifier for display; the full id remains in the payload. */
export const shortDecisionId = (decisionId: string): string =>
  decisionId.length > 8 ? `${decisionId.slice(0, 8)}…` : decisionId;

export const shortJobId = (jobId: string): string =>
  jobId.length > 12 ? `${jobId.slice(0, 12)}…` : jobId;

/** Scanned population, truncation and reconciliation in one honest line. */
export const inspectionScanLine = (report: EvidenceInspectionReport): string => {
  const population = `${report.decisionsScanned} decision${
    report.decisionsScanned === 1 ? "" : "s"
  } scanned`;
  if (report.scanTruncated)
    return `${population} of the newest ${report.scanLimit}; older records are not counted here, so these totals do not reconcile with Evidence Health.`;
  return report.healthReconciled
    ? `${population} · counts reconcile with Evidence Health.`
    : `${population} · this population does not reconcile with Evidence Health.`;
};

export const inspectionPageLine = (report: EvidenceInspectionReport): string =>
  report.bucketTotal === 0
    ? "No record in this bucket."
    : `Showing ${report.records.length} of ${report.bucketTotal} record${
        report.bucketTotal === 1 ? "" : "s"
      }${report.pageTruncated ? " · more exist" : ""}.`;

/** Complete is not the same as learning-eligible; say both facts. */
export const recordEligibilityLabel = (
  record: Pick<EvidenceRecordView, "complete" | "learningEligible" | "outcomeAttributable">,
): string => {
  const completeness = record.complete ? "Complete" : "Incomplete";
  const learning = record.learningEligible
    ? "learning-eligible"
    : "not learning-eligible";
  const execution = record.outcomeAttributable
    ? "verified execution and decided outcome"
    : "execution not attributable";
  return `${completeness} · ${learning} · ${execution}`;
};

export const recordAnalysisLine = (record: Pick<EvidenceRecordView, "analyses">): string =>
  record.analyses.length === 0
    ? "No read-only analysis can use this record."
    : `Read-only feeds: ${record.analyses.join(" · ")}.`;

const selectionLabels: Record<RoutingSelection, string> = {
  none: "NO CHOICE RECORDED",
  recommended: "RECOMMENDED CANDIDATE CHOSEN",
  alternative: "ALTERNATIVE CHOSEN",
  dismissed: "DISMISSED",
};

export const selectionLabel = (selection: RoutingSelection | string): string =>
  selectionLabels[selection as RoutingSelection] ?? String(selection).toUpperCase();

const outputLabels: Record<OutputEvaluation, string> = {
  unreviewed: "OUTPUT UNREVIEWED",
  accepted: "OUTPUT ACCEPTED",
  rejected: "OUTPUT REJECTED",
  unknown: "OUTPUT UNKNOWN",
};

export const outputEvaluationLabel = (evaluation: OutputEvaluation | string): string =>
  outputLabels[evaluation as OutputEvaluation] ?? "OUTPUT UNKNOWN";

export interface OutputFeedbackAvailability {
  available: boolean;
  reason: string;
}

/**
 * Output quality is a claim about a produced artifact, so it is only offered
 * for a job that is linked and finished successfully. Recommendation feedback
 * — choosing a candidate or dismissing the advice — never depends on this.
 * A missing or unknown job never becomes a positive judgement.
 */
export const outputFeedbackAvailability = (
  decision: RoutingDecision | null | undefined,
): OutputFeedbackAvailability => {
  if (!decision) {
    return { available: false, reason: "No routing decision recorded" };
  }
  if (!decision.jobId) {
    return { available: false, reason: "Link a finished job before judging its output" };
  }
  switch (decision.jobOutcome) {
    case "succeeded":
      return { available: true, reason: "" };
    case "queued":
    case "running":
      return { available: false, reason: "This job has not finished, so there is no output to judge yet" };
    case "cancelled":
      return { available: false, reason: "This job was cancelled, so it produced no output to judge" };
    case "failed":
      return { available: false, reason: "This job failed, so it produced no output to judge" };
    default:
      return { available: false, reason: "This job's outcome is unknown, so its output cannot be judged" };
  }
};

const jobOutcomeLabels: Record<RecordedJobOutcome, string> = {
  queued: "JOB QUEUED",
  running: "JOB RUNNING",
  succeeded: "JOB SUCCEEDED",
  failed: "JOB FAILED",
  cancelled: "JOB CANCELLED",
  unknown: "JOB OUTCOME UNKNOWN",
};

export const jobOutcomeLabel = (outcome: RecordedJobOutcome | string): string =>
  jobOutcomeLabels[outcome as RecordedJobOutcome] ?? "JOB OUTCOME UNKNOWN";

const evidenceLabels: Record<EvidenceLevel, string> = {
  insufficient: "insufficient evidence",
  preliminary: "preliminary only",
  usable: "usable sample",
};

export const evidenceLevelLabel = (level: EvidenceLevel | string): string =>
  evidenceLabels[level as EvidenceLevel] ?? "insufficient evidence";

/**
 * "62% (5/8, preliminary only)" or an explicit insufficient-evidence state.
 * A zero denominator never renders as 0%.
 */
export const ratioLine = (label: string, ratio: Ratio): string => {
  if (ratio.percent === null || ratio.denominator === 0) {
    return `${label}: insufficient evidence (0 of 0)`;
  }
  return `${label}: ${ratio.percent}% (${ratio.numerator}/${ratio.denominator}, ${evidenceLevelLabel(ratio.level)})`;
};

const coverageStatusLabels: Record<CoverageStatus, string> = {
  unavailable: "NO ELIGIBLE EVIDENCE",
  insufficient_data: "INSUFFICIENT DATA",
  complete: "COMPLETE",
  low: "LOW COVERAGE",
  partial: "PARTIAL",
};

export const coverageStatusLabel = (status: CoverageStatus | string): string =>
  coverageStatusLabels[status as CoverageStatus] ?? "NO ELIGIBLE EVIDENCE";

/**
 * "Provider identity: 60% (3/5) · LOW COVERAGE", or an explicit "no eligible
 * evidence" when nothing could be measured. A zero denominator never renders
 * as 0 %, and a status can never contradict its own counts.
 */
export const coverageLine = (
  label: string,
  ratio: Ratio,
  status: CoverageStatus | string,
): string => {
  if (status === "unavailable" || ratio.denominator === 0 || ratio.percent === null) {
    return `${label}: no eligible evidence`;
  }
  return `${label}: ${ratio.percent}% (${ratio.numerator}/${ratio.denominator}) · ${coverageStatusLabel(status)}`;
};

export interface CoverageExclusion {
  label: string;
  count: number;
}

/** "2 unknown · 1 unverifiable" — only buckets that actually hold evidence. */
export const coverageExclusions = (parts: CoverageExclusion[]): string =>
  parts
    .filter((part) => part.count > 0)
    .map((part) => `${part.count} ${part.label}`)
    .join(" · ");

/** A job with no recorded decision is history, not a failure. */
export const decisionLinkLine = (decision: RoutingDecision | null | undefined): string =>
  decision
    ? `decision ${decision.decisionId.slice(0, 8)} · ${selectionLabel(decision.selection)} · ${jobOutcomeLabel(decision.jobOutcome)}`
    : "No routing decision recorded";
/**
 * "820 ms", "3.4 s", "12 s", "2 min 5 s". Sub-second values keep whole
 * milliseconds, single-digit seconds keep one decimal, and longer values
 * drop the false precision a measurement does not have.
 */
export const formatDuration = (milliseconds: number): string => {
  if (!Number.isFinite(milliseconds) || milliseconds < 0) return "unavailable";
  if (milliseconds < 1000) return `${Math.round(milliseconds)} ms`;
  const seconds = milliseconds / 1000;
  if (seconds < 10) return `${seconds.toFixed(1)} s`;
  if (seconds < 60) return `${Math.round(seconds)} s`;
  const minutes = Math.floor(seconds / 60);
  const rest = Math.round(seconds - minutes * 60);
  return rest > 0 ? `${minutes} min ${rest} s` : `${minutes} min`;
};

/** "2 pending · 1 invalid" — only the buckets that actually hold jobs. */
export const latencyExclusions = (metric: LatencyMetric): string =>
  ([
    ["pending", metric.pending],
    ["missing", metric.missing],
    ["invalid", metric.invalid],
    ["unmeasurable", metric.unmeasurable],
  ] as const)
    .filter(([, count]) => count > 0)
    .map(([label, count]) => `${count} ${label}`)
    .join(" · ");

/**
 * "Queue wait: 3.4 s median · 8 samples · 1.2 s–9.8 s · usable sample".
 * Without the sample policy the line reports the count and "insufficient
 * data" instead of a percentile, and a metric with no valid sample never
 * renders as 0 ms.
 */
export const latencyLine = (label: string, metric: LatencyMetric): string => {
  const excluded = latencyExclusions(metric);
  const suffix = excluded ? ` · ${excluded} excluded` : "";
  if (metric.samples === 0) {
    return `${label}: no measurement${suffix || " (no eligible job)"}`;
  }
  const samples = `${metric.samples} sample${metric.samples === 1 ? "" : "s"}`;
  const distribution = metric.distribution;
  if (!distribution) {
    return `${label}: ${samples} · insufficient data${suffix}`;
  }
  return `${label}: ${formatDuration(distribution.medianMs)} median · ${samples} · ${formatDuration(
    distribution.minimumMs,
  )}–${formatDuration(distribution.maximumMs)} · ${evidenceLevelLabel(metric.status)}${suffix}`;
};

/** A stage duration is shown only when the backend calls it authoritative. */
export const stageEvidenceLine = (stages: StageEvidence): string =>
  stages.available && stages.stages.length > 0
    ? `Stages: ${stages.stages.join(" · ")}`
    : `Stages: unavailable — ${stages.reason}`;
/**
 * "Retry rate: 33% (2/6, preliminary only) · 4 never started excluded". The
 * denominator is every job that ran an attempt, and it is always shown.
 */
export const retryRateLine = (ratio: Ratio, neverStarted: number): string =>
  `${ratioLine("Retry rate", ratio)}${
    neverStarted > 0 ? ` · ${neverStarted} never started excluded` : ""
  }`;

/** "First attempt: 4 completed · 2 failed · 1 unverified" — only real buckets. */
export const firstAttemptLine = (counts: FirstAttemptCounts): string => {
  const parts = [
    `${counts.completed} completed`,
    `${counts.failed} failed`,
    `${counts.cancelled} cancelled`,
    `${counts.running} still running`,
    `${counts.waitingForQuota} waiting on quota`,
    `${counts.unverified} unverified`,
    `${counts.contradictory} contradictory`,
  ].filter((part) => !part.startsWith("0 "));
  return `First attempt: ${parts.length > 0 ? parts.join(" · ") : "no attempt yet"}`;
};

export const attemptsLine = (counts: AttemptCounts): string => {
  const open = counts.open > 0 ? `, ${counts.open} in progress` : "";
  const missing =
    counts.missingTerminalEvidence > 0
      ? ` · ${counts.missingTerminalEvidence} without a closing event`
      : "";
  return `Attempts: ${counts.observed} observed (${counts.closed} closed${open}) · ${counts.claimEvents} claims recorded${missing}`;
};

export const failureLine = (counts: FailureCounts): string => {
  const parts = [
    `${counts.retryable} retryable`,
    `${counts.nonRetryable} non-retryable`,
    `${counts.unclassified} unclassified`,
  ];
  return `Failed jobs: ${counts.failedJobs} · ${parts.join(" · ")} · ${counts.exhausted} spent every attempt`;
};

/** A retry wait is only shown when the sample policy permits it. */
export const retryWaitLine = (wait: RetryWait): string => {
  const excluded = [
    wait.unverified > 0 ? `${wait.unverified} unverified` : "",
    wait.invalid > 0 ? `${wait.invalid} invalid` : "",
  ].filter(Boolean);
  const suffix = excluded.length > 0 ? ` · ${excluded.join(" · ")} excluded` : "";
  if (wait.samples === 0) {
    return `Retry wait: no measurement${suffix}`;
  }
  const samples = `${wait.samples} sample${wait.samples === 1 ? "" : "s"}`;
  if (!wait.distribution) {
    return `Retry wait: ${samples} · insufficient data${suffix}`;
  }
  return `Retry wait: ${formatDuration(wait.distribution.medianMs)} median · ${samples}${suffix}`;
};

/** "Retry history missing for 2 jobs" — the honest integrity summary. */
export const retryIntegrityLine = (integrity: RetryIntegrity, jobs: number): string => {
  if (jobs === 0) return "Evidence integrity: no jobs recorded yet";
  const parts = [
    integrity.legacyJobs > 0 ? `${integrity.legacyJobs} legacy` : "",
    integrity.missingHistoryJobs > 0
      ? `${integrity.missingHistoryJobs} with retry history missing`
      : "",
    integrity.contradictoryJobs > 0
      ? `${integrity.contradictoryJobs} contradictory`
      : "",
    integrity.duplicateEvents > 0 ? `${integrity.duplicateEvents} duplicate events` : "",
    integrity.outOfOrderEvents > 0 ? `${integrity.outOfOrderEvents} out of order` : "",
    integrity.unverifiedRequeues > 0
      ? `${integrity.unverifiedRequeues} unverifiable requeues`
      : "",
  ].filter(Boolean);
  return parts.length > 0
    ? `Evidence integrity: ${parts.join(" · ")}`
    : "Evidence integrity: attempt history complete for every job";
};

/**
 * Phase 2A.18 — cost evidence presentation.
 *
 * The rules the copy enforces: a missing charge is never a zero charge, a
 * coverage ratio describes the population rather than the spending, currencies
 * are never added together, and an estimate is never shown as actual cost.
 */

/** Non-negotiable copy: nothing was captured, so no total exists. */
export const COST_EVIDENCE_UNAVAILABLE =
  "Actual cost data unavailable — no verified financial records exist in the current evidence.";

const costCoverageStateLabels: Record<CostCoverageState, string> = {
  no_source: "NO COST SOURCE",
  no_jobs: "NO JOBS",
  insufficient_data: "INSUFFICIENT DATA",
  complete: "COMPLETE",
  low: "LOW COVERAGE",
  partial: "PARTIAL",
};

export const costCoverageStateLabel = (state: CostCoverageState | string): string =>
  costCoverageStateLabels[state as CostCoverageState] ?? "NO COST SOURCE";

/** The report's one-line status: unavailable is stated, never rendered as 0.00. */
export const costStatusLine = (report: CostReport): string => {
  if (!report.sourceAvailable) return COST_EVIDENCE_UNAVAILABLE;
  if (report.population.jobs === 0) return "No jobs recorded yet, so there is no cost population.";
  return costCoverageLine(report.coverage);
};

/**
 * "Cost coverage: 50% (3 of 6 jobs) · PARTIAL". Coverage is a population fact:
 * the denominator is every job row, and no source at all is a capability gap,
 * not a spending figure.
 */
export const costCoverageLine = (coverage: CostCoverage): string => {
  if (coverage.state === "no_source") return COST_EVIDENCE_UNAVAILABLE;
  if (coverage.state === "no_jobs" || coverage.denominator === 0) {
    return "Cost coverage: no jobs in the population";
  }
  const counted = `${coverage.covered} of ${coverage.denominator} job${
    coverage.denominator === 1 ? "" : "s"
  }`;
  const head =
    coverage.ratio.percent === null
      ? `Cost coverage: ${counted}`
      : `Cost coverage: ${coverage.ratio.percent}% (${counted})`;
  return `${head} · ${costCoverageStateLabel(coverage.state)}`;
};

/** "USD 12.34 · 3 records · 2 jobs" — the backend's exact decimal text. */
export const currencyTotalLine = (total: CurrencyTotal): string => {
  const amount = total.total === null ? "total unavailable" : `${total.currency} ${total.total}`;
  const records = `${total.records} record${total.records === 1 ? "" : "s"}`;
  const jobs = `${total.jobs} job${total.jobs === 1 ? "" : "s"}`;
  return `${amount} · ${records} · ${jobs}${total.overflowed ? " · sum overflowed, excluded" : ""}`;
};

/** One distribution, already gated by the backend's sample policy. */
export const costDistributionLine = (distribution: CurrencyDistribution): string =>
  `${distribution.currency} ${distribution.minimum}–${distribution.maximum} · median ${distribution.median} · mean ${distribution.mean} · ${distribution.samples} samples`;

/** Cost per completed job is shown only when the sample policy publishes it. */
export const completedJobCostLine = (entry: CompletedJobCost): string => {
  const jobs = `${entry.completedJobs} completed job${entry.completedJobs === 1 ? "" : "s"}`;
  const covered = `${entry.coveredCompletedJobs} of ${jobs} carry a verified cost`;
  if (entry.perCompletedJob === null) {
    return `Cost per completed job (${entry.currency}): not published · ${covered} · ${evidenceLevelLabel(entry.status)}`;
  }
  return `Cost per completed job (${entry.currency}): ${entry.perCompletedJob} · ${covered} · ${evidenceLevelLabel(entry.status)}`;
};

/** One task/provider/model slice. An unmeasured slice says so. */
export const costStratumLine = (label: string, stratum: CostStratum): string => {
  const totals =
    stratum.totals.length > 0
      ? stratum.totals.map(currencyTotalLine).join(" · ")
      : "no verified cost";
  return `${label} · ${stratum.jobs} job${stratum.jobs === 1 ? "" : "s"} · ${
    stratum.covered
  } cost-covered · ${totals}`;
};

const costOutcomeLabels: Record<CostOutcome, string> = {
  completed: "Completed jobs",
  failed: "Failed jobs",
  cancelled: "Cancelled jobs",
  open: "Unfinished jobs",
};

/** A failed or cancelled job is not assumed free: it shows its own totals. */
export const costOutcomeLine = (entry: OutcomeCost): string => {
  const totals =
    entry.totals.length > 0 ? entry.totals.map(currencyTotalLine).join(" · ") : "no verified cost";
  return `${costOutcomeLabels[entry.outcome]} · ${entry.jobs} job${
    entry.jobs === 1 ? "" : "s"
  } · ${entry.covered} cost-covered · ${totals}`;
};

/** "3 missing · 1 conflicting" — only the buckets that hold jobs. */
export const costEvidenceExclusions = (coverage: CostCoverage): string =>
  ([
    ["missing", coverage.missing],
    ["pending", coverage.pending],
    ["invalid", coverage.invalid],
    ["conflicting", coverage.conflicting],
    ["unattributable", coverage.unattributable],
    ["unknown", coverage.unknown],
    ["legacy", coverage.legacy],
    ["estimated", coverage.estimated],
  ] as const)
    .filter(([, count]) => count > 0)
    .map(([label, count]) => `${count} ${label}`)
    .join(" · ");

export const costIntegrityLine = (integrity: CostIntegrity): string => {
  if (integrity.records === 0) return "Financial integrity: no cost record exists to check";
  const parts = [
    integrity.duplicates > 0 ? `${integrity.duplicates} duplicate` : "",
    integrity.conflictingRecords > 0 ? `${integrity.conflictingRecords} conflicting` : "",
    integrity.invalidAmounts > 0 ? `${integrity.invalidAmounts} invalid amount` : "",
    integrity.negativeAmounts > 0 ? `${integrity.negativeAmounts} negative` : "",
    integrity.missingCurrency > 0 ? `${integrity.missingCurrency} without a currency` : "",
    integrity.unknownCurrency > 0 ? `${integrity.unknownCurrency} with an unknown currency` : "",
    integrity.missingJobAttribution > 0
      ? `${integrity.missingJobAttribution} without a job`
      : "",
    integrity.deletedJob > 0 ? `${integrity.deletedJob} for a deleted job` : "",
    integrity.providerAttributionUncertain > 0
      ? `${integrity.providerAttributionUncertain} with unverified provider attribution`
      : "",
    integrity.modelAttributionUncertain > 0
      ? `${integrity.modelAttributionUncertain} with unverified model attribution`
      : "",
    integrity.pendingRecords > 0 ? `${integrity.pendingRecords} pending` : "",
    integrity.legacyRecords > 0 ? `${integrity.legacyRecords} legacy` : "",
    integrity.unknownSourceRecords > 0 ? `${integrity.unknownSourceRecords} of unknown source` : "",
    integrity.overflowedGroups > 0 ? `${integrity.overflowedGroups} overflowed` : "",
  ].filter(Boolean);
  return parts.length > 0
    ? `Financial integrity: ${parts.join(" · ")}`
    : "Financial integrity: every cost record reconciles";
};

/**
 * Phase 2A.19 — confidence calibration presentation.
 *
 * The rule the copy enforces: an ordinal confidence label is never dressed up
 * as a probability. No percentage points are shown, because no numeric score
 * exists to subtract from; ECE and the Brier score are stated as unavailable
 * rather than rendered as a number.
 */
const ordinalLevelLabels: Record<OrdinalLevel, string> = {
  high: "HIGH",
  medium: "MEDIUM",
  low: "LOW",
  unknown: "UNKNOWN",
};

export const calibrationLevelLabel = (level: OrdinalLevel | string): string =>
  ordinalLevelLabels[level as OrdinalLevel] ?? "UNKNOWN";

const calibrationStatusLabels: Record<CalibrationStatus, string> = {
  unavailable: "UNAVAILABLE",
  insufficient_data: "INSUFFICIENT DATA",
  tentative: "TENTATIVE",
  measured: "MEASURED",
};

export const calibrationStatusLabel = (status: CalibrationStatus | string): string =>
  calibrationStatusLabels[status as CalibrationStatus] ?? "UNAVAILABLE";

const orderingVerdictLabels: Record<OrderingVerdict, string> = {
  unavailable: "UNAVAILABLE",
  insufficient_data: "INSUFFICIENT DATA",
  consistent: "CONSISTENT",
  partially_consistent: "PARTIALLY CONSISTENT",
  not_discriminating: "NOT DISCRIMINATING",
  contradicted: "CONTRADICTED",
};

export const calibrationOrderingLabel = (verdict: OrderingVerdict | string): string =>
  orderingVerdictLabels[verdict as OrderingVerdict] ?? "UNAVAILABLE";

/** States the scale and the metrics that do not apply to it. */
export const calibrationSemanticsLine = (semantics: CalibrationSemantics): string => {
  if (semantics.scale !== "ordinal") {
    return "Confidence calibration unavailable — no confidence value is stored.";
  }
  const labels = semantics.declaredLabels.join(" / ");
  return `Confidence is an ordinal label (${labels}), not a probability · percentage bins, ECE and Brier score unavailable`;
};

const count = (value: number): string => `${value} observation${value === 1 ? "" : "s"}`;

/** One level: its sample, its observed success rate, and how much that is worth. */
export const calibrationLevelLine = (level: LevelCalibration): string => {
  const head = `${calibrationLevelLabel(level.level)} · ${level.decisions} decision${
    level.decisions === 1 ? "" : "s"
  }`;
  const rate =
    level.success.percent === null
      ? "no decided outcome"
      : `${level.success.percent}% success (${level.succeeded}/${level.eligible})`;
  const cancelled = level.cancelled > 0 ? ` · ${level.cancelled} cancelled, excluded` : "";
  return `${head} · ${rate} · ${count(level.eligible)} decided${cancelled} · ${calibrationStatusLabel(
    level.status,
  )}`;
};

/** The ordering verdict, with the backend's reason attached. */
export const calibrationOrderingLine = (ordering: OrderingAssessment): string =>
  `Ordering: ${calibrationOrderingLabel(ordering.verdict)} · ${ordering.reason}`;

/** "8 decisions · 2 eligible (1 succeeded, 1 failed) · 8 with a declared label". */
export const calibrationCoverageLine = (coverage: CalibrationCoverage): string =>
  `${coverage.decisions} decision${coverage.decisions === 1 ? "" : "s"} · ${
    coverage.eligible
  } eligible (${coverage.succeeded} succeeded, ${coverage.failed} failed) · ${
    coverage.recognizedConfidence
  } with a declared label`;

/** Everything kept out of the success rate, or "" when nothing was excluded. */
export const calibrationExclusions = (coverage: CalibrationCoverage): string => {
  const parts = [
    coverage.invalidConfidence > 0
      ? `${coverage.invalidConfidence} with invalid confidence text`
      : "",
    coverage.unlinked > 0 ? `${coverage.unlinked} with no linked job` : "",
    coverage.deletedJob > 0 ? `${coverage.deletedJob} whose job no longer exists` : "",
    coverage.nonTerminal > 0 ? `${coverage.nonTerminal} not finished yet` : "",
    coverage.unknownOutcome > 0 ? `${coverage.unknownOutcome} with an unknown outcome` : "",
    coverage.cancelled > 0 ? `${coverage.cancelled} cancelled` : "",
  ].filter(Boolean);
  return parts.join(" · ");
};

/** One task or provider slice. An undersampled slice says so. */
export const calibrationStratumLine = (label: string, stratum: StratumCalibration): string => {
  const rate =
    stratum.success.percent === null
      ? "no decided outcome"
      : `${stratum.success.percent}% success (${stratum.success.numerator}/${stratum.success.denominator})`;
  return `${label} · ${stratum.decisions} decision${
    stratum.decisions === 1 ? "" : "s"
  } · ${rate} · ${count(stratum.eligible)} decided`;
};

/**
 * Phase 2A.20 — offline replay presentation.
 *
 * The rule the copy enforces: replay always announces itself as offline,
 * historical, read-only and free of live execution, and a decision whose
 * evidence was never stored is described as unevaluable rather than as a bad
 * decision. A mode that cannot be implemented honestly is shown as UNAVAILABLE
 * with its reason, never rendered as an empty result.
 */
const replayModeLabels: Record<ReplayModeId, string> = {
  recorded_decision_audit: "RECORDED DECISION AUDIT",
  outcome_reconciliation: "OUTCOME RECONCILIATION",
  determinism: "DETERMINISM",
  evidence_completeness: "EVIDENCE COMPLETENESS",
  run_comparison: "RUN COMPARISON",
  route_rederivation: "FULL ROUTE RE-DERIVATION",
};

export const replayModeLabel = (mode: ReplayModeId | string): string =>
  replayModeLabels[mode as ReplayModeId] ?? "UNKNOWN MODE";

const replayIntegrityLabels: Record<ReplayIntegrity, string> = {
  replayable: "REPLAYABLE",
  partially_replayable: "PARTIALLY REPLAYABLE",
  not_replayable: "NOT REPLAYABLE",
  invalid_evidence: "INVALID EVIDENCE",
};

export const replayIntegrityLabel = (integrity: ReplayIntegrity | string): string =>
  replayIntegrityLabels[integrity as ReplayIntegrity] ?? "NOT REPLAYABLE";

/** The four honesty tags, always shown together with the scope of the replay. */
export const replayScopeLine = (report: ReplayReport): string =>
  `OFFLINE · HISTORICAL · READ-ONLY · NO LIVE EXECUTION · ${
    report.coverage.decisions
  } recorded decision${report.coverage.decisions === 1 ? "" : "s"}`;

/** One capability: whether it ran, and — always — what it means or why not. */
export const replayModeLine = (mode: ReplayMode): string =>
  `${mode.performed ? "PERFORMED" : "UNAVAILABLE"} · ${replayModeLabel(
    mode.mode,
  )} — ${mode.reason}`;

export const replayCoverageLine = (coverage: ReplayCoverage): string =>
  `${coverage.decisions} decision${coverage.decisions === 1 ? "" : "s"} · ${
    coverage.replayable
  } replayable · ${coverage.partiallyReplayable} partially replayable · ${
    coverage.notReplayable
  } not replayable · ${coverage.invalidEvidence} invalid evidence`;

/** Every check of every decision, so passing records do not hide missing evidence. */
export const replayCheckCountsLine = (checks: ReplayCheckCounts): string =>
  `Checks: ${checks.held} held · ${checks.violated} contradicted · ${checks.missing} missing evidence · ${checks.invalid} invalid · ${checks.unverifiable} unverifiable · ${checks.notApplicable} not applicable`;

/** Decided outcomes and, separately, everything without an available outcome. */
export const replayOutcomeLine = (outcomes: ReplayOutcomes): string => {
  const decided = outcomes.succeeded + outcomes.failed;
  const unavailable =
    outcomes.cancelled +
    outcomes.pending +
    outcomes.unlinked +
    outcomes.deleted +
    outcomes.unknown;
  const parts = [
    `${outcomes.succeeded} succeeded`,
    `${outcomes.failed} failed`,
    outcomes.cancelled > 0 ? `${outcomes.cancelled} cancelled` : "",
    outcomes.pending > 0 ? `${outcomes.pending} not finished` : "",
    outcomes.unlinked > 0 ? `${outcomes.unlinked} with no linked job` : "",
    outcomes.deleted > 0 ? `${outcomes.deleted} whose job no longer exists` : "",
    outcomes.unknown > 0 ? `${outcomes.unknown} with an unknown outcome` : "",
  ].filter(Boolean);
  return `Outcomes: ${parts.join(" · ")} · ${decided} decided, ${unavailable} without an available outcome`;
};

/** One replayed decision: what was recorded, and how far it could be checked. */
export const replayDecisionLine = (decision: ReplayedDecision): string => {
  const retried = decision.retried
    ? ` · ${decision.attemptCount ?? 0} attempts`
    : "";
  return `${decision.taskCategory.replace(/_/g, " ")} · ${decision.recordedOutcome.replace(
    /_/g,
    " ",
  )} · ${decision.recordedConfidence} confidence · outcome ${
    decision.outcomeState
  }${retried}`;
};

/** The digest is what makes a repeated replay comparable at all. */
export const replayDigestLine = (report: ReplayReport): string =>
  `Snapshot digest ${report.digest} · ${
    report.deterministic
      ? "deterministic: the same evidence replayed identically"
      : "NOT deterministic: treat the detail as unconfirmed"
  }`;

/**
 * Phase 2A.21 — shadow ranking presentation.
 *
 * The rule the copy enforces: shadow ranking always says that production
 * routing is unaffected, never names a winning strategy, and shows missing
 * history as missing. A rank difference is worded as a difference in the
 * recorded orders, never as an improvement.
 */
const shadowStatusLabels: Record<ShadowStatus, string> = {
  no_evidence: "NO EVIDENCE",
  no_rankable_decision: "NO RANKABLE DECISION",
  insufficient_evidence: "INSUFFICIENT EVIDENCE",
  partial_evidence: "PARTIAL EVIDENCE",
  evaluated: "EVALUATED",
};

export const shadowStatusLabel = (status: ShadowStatus | string): string =>
  shadowStatusLabels[status as ShadowStatus] ?? "NO EVIDENCE";

const shadowStrategyLabels: Record<ShadowStrategyId, string> = {
  recorded_baseline: "RECORDED BASELINE",
  historical_outcome: "HISTORICAL OUTCOME",
  latency_aware: "LATENCY AWARE",
};

export const shadowStrategyLabel = (strategy: ShadowStrategyId | string): string =>
  shadowStrategyLabels[strategy as ShadowStrategyId] ?? "UNKNOWN STRATEGY";

const shadowStrategyStatusLabels: Record<ShadowStrategyStatus, string> = {
  unavailable: "UNAVAILABLE",
  preliminary: "PRELIMINARY",
  evaluated: "EVALUATED",
};

export const shadowStrategyStatusLabel = (
  status: ShadowStrategyStatus | string,
): string =>
  shadowStrategyStatusLabels[status as ShadowStrategyStatus] ?? "UNAVAILABLE";

/** The three honesty tags, with the current evaluation state. */
export const shadowScopeLine = (report: ShadowRankingReport): string =>
  `SHADOW ONLY · READ-ONLY · PRODUCTION ROUTING UNAFFECTED · ${shadowStatusLabel(
    report.status,
  )}`;

/** The state with the backend's own reason attached. */
export const shadowStatusLine = (report: ShadowRankingReport): string =>
  `${shadowStatusLabel(report.status)} · ${report.statusReason}`;

/**
 * The truthful empty state, or `null` when a usable comparison exists. The
 * wording distinguishes "no evidence" from "not enough evidence" instead of
 * implying a failed evaluation.
 */
export const shadowAvailabilityLine = (
  report: ShadowRankingReport,
): string | null => {
  if (report.sufficientForInvestigation) {
    return null;
  }
  const cause =
    report.status === "partial_evidence" ? "insufficient" : "unavailable";
  return `Shadow ranking is available, but cannot yet evaluate real historical performance because eligible routing evidence is ${cause}.`;
};

/** Every recorded decision lands in exactly one of these buckets. */
export const shadowCoverageLine = (coverage: ShadowCoverage): string =>
  `${coverage.decisions} recorded · ${coverage.rankable} rankable · ${
    coverage.singleCandidate
  } single-candidate · ${coverage.withoutCandidates} no-candidate · ${
    coverage.duplicateIdentity
  } repeated-identity · ${coverage.oversized} oversized`;

/** What evidence exists, and what was kept out of the rates. */
export const shadowEvidenceLine = (evidence: ShadowEvidence): string =>
  `Eligible history: ${evidence.decidedObservations} decided observation${
    evidence.decidedObservations === 1 ? "" : "s"
  } across ${evidence.identities} identit${
    evidence.identities === 1 ? "y" : "ies"
  } · ${evidence.identitiesWithEnoughOutcomes} with ≥${evidence.minSample} outcomes · ${
    evidence.identitiesWithEnoughDurations
  } with ≥${evidence.minSample} durations (${evidence.durationSamples} sample${
    evidence.durationSamples === 1 ? "" : "s"
  }) · ${evidence.excludedObservations} excluded · ${
    evidence.withoutExecution
  } never executed · ${evidence.unattributable} unattributable`;

/** One strategy: whether it is the baseline, what it needs, what it uses. */
export const shadowStrategyDocLine = (doc: ShadowStrategyDoc): string => {
  const role = doc.baseline
    ? "BASELINE (reference, not a contender)"
    : `SHADOW · needs ≥${doc.minSamplePerCandidate} observations per candidate`;
  return `${shadowStrategyLabel(doc.strategy)} · ${role} · uses ${doc.uses.join("; ")}`;
};

/** What the strategy cannot use, and the limit of any conclusion drawn from it. */
export const shadowStrategyLimitLine = (doc: ShadowStrategyDoc): string =>
  `${doc.label} ignores ${doc.ignores.join("; ")}. ${doc.limitation}`;

/** One strategy's aggregate result. Never phrased as an improvement. */
export const shadowResultLine = (result: ShadowStrategyResult): string => {
  const head = `${shadowStrategyLabel(result.strategy)} · ${shadowStrategyStatusLabel(
    result.status,
  )}`;
  if (result.comparisons === 0) {
    return `${head} · no comparison possible · ${result.declined} decision${
      result.declined === 1 ? "" : "s"
    } declined`;
  }
  const agreement =
    result.agreement.percent === null
      ? "no comparable pair"
      : `${result.agreement.percent}% pairwise agreement (${result.pairsAgreed}/${
          result.pairsAgreed + result.pairsDisagreed
        })`;
  return `${head} · ${result.comparisons} comparison${
    result.comparisons === 1 ? "" : "s"
  } · ${result.top1Changed} top-1 change${
    result.top1Changed === 1 ? "" : "s"
  } · displacement ${result.rankDisplacement} · ${agreement} · ${
    result.evidenceTies
  } evidence tie${result.evidenceTies === 1 ? "" : "s"} · shadow top-1 ran: ${
    result.shadowTop1Succeeded
  } succeeded, ${result.shadowTop1Failed} failed, ${
    result.shadowTop1NeverRan
  } never ran`;
};

/** One candidate, identified the same way the decision history identifies it. */
export const shadowCandidateLabel = (candidate: ShadowCandidate): string =>
  `${candidate.providerId} · ${candidate.modelId ?? "model unknown"}`;

/** One re-ordered candidate list, or the reason the strategy declined. */
export const shadowOrderLine = (
  decision: ShadowDecision,
  comparison: ShadowStrategyComparison,
): string => {
  if (!comparison.ranked) {
    return `${shadowStrategyLabel(comparison.strategy)} · ${comparison.detail}`;
  }
  const order = comparison.order
    .map((index) => decision.candidates[index])
    .filter((candidate): candidate is ShadowCandidate => candidate !== undefined)
    .map(shadowCandidateLabel)
    .join(" > ");
  return `${shadowStrategyLabel(comparison.strategy)} · ${order} · ${
    comparison.top1Changed
      ? "top-1 differs from the recorded order"
      : "same top-1 as the recorded order"
  }`;
};

/** One shadowed decision: what ran, and the order it was recorded in. */
export const shadowDecisionLine = (decision: ShadowDecision): string =>
  `${decision.taskCategory.replace(/_/g, " ")} · executed ${
    decision.executedOutcome
  } · recorded order ${decision.candidates.map(shadowCandidateLabel).join(" > ")}`;

// ---------------------------------------------------------------------------
// Phase 2A.22 — explicit routing preferences
// ---------------------------------------------------------------------------

export const routingPreferenceKindLabel = (kind: RoutingPreferenceKind): string => {
  switch (kind) {
    case "prefer_provider":
      return "PREFER PROVIDER";
    case "avoid_provider":
      return "AVOID PROVIDER";
    case "prefer_model":
      return "PREFER MODEL";
    case "avoid_model":
      return "AVOID MODEL";
    default:
      return "UNKNOWN PREFERENCE";
  }
};

/** A saved preference applies to every task or to exactly one. */
export const routingPreferenceScopeLabel = (
  task: RoutingTaskCategory | null | undefined,
): string => (task ? `${taskCategoryLabel(task)} only` : "every task");

/** One saved entry, in the order the panel lists it. */
export const routingPreferenceLine = (entry: RoutingPreferenceEntry): string =>
  `${routingPreferenceKindLabel(entry.kind)} · ${entry.target} · ${routingPreferenceScopeLabel(entry.task)}`;

/**
 * The two kinds behave differently, so the UI must never describe them the
 * same way.
 */
export const routingPreferenceEffectLine = (kind: RoutingPreferenceKind): string =>
  kind.startsWith("avoid")
    ? "Hard exclusion: the router removes this candidate and reports it as not usable; it is never run as a fallback."
    : "Soft preference: one ranking point among otherwise eligible candidates — it cannot outrank better evidence.";

/** Real counts, or an honest empty state. */
export const routingPreferencesSummaryLine = (
  preferences: RoutingPreferences,
): string => {
  const total = preferences.entries.length;
  if (total === 0) {
    return "No explicit routing preferences are configured. Routing behaves exactly as it does without them.";
  }
  const count = (kind: RoutingPreferenceKind): number =>
    preferences.entries.filter((entry) => entry.kind === kind).length;
  const plural = (value: number, phrase: string): string =>
    `${value} ${phrase}${value === 1 ? "" : "s"}`;
  return [
    plural(total, "saved preference"),
    plural(count("prefer_provider"), "preferred provider"),
    plural(count("avoid_provider"), "excluded provider"),
    plural(count("prefer_model"), "preferred model"),
    plural(count("avoid_model"), "excluded model"),
  ].join(" · ");
};
