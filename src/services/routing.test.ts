import { describe, expect, it } from "vitest";
import type {
  AttributionJobCandidate,
  EvidenceBucket,
  EvidenceIntegrityReport,
  IntegrityCheck,
  EvidenceHealth,
  EvidenceInspectionReport,
  GuideStep,
  LearningFeature,
  ReadinessState,
} from "../types/routing";
import {
  attemptsLine,
  candidateBlockerLines,
  candidateMissingLines,
  candidateScoreLine,
  candidateStatusLabel,
  integrityCheckLine,
  integrityFindingLine,
  integrityOutcomeLine,
  integrityScopeLine,
  integrityStatusLabel,
  candidateTitle,
  calibrationCoverageLine,
  calibrationExclusions,
  calibrationLevelLine,
  calibrationOrderingLabel,
  calibrationOrderingLine,
  calibrationSemanticsLine,
  calibrationStratumLine,
  calibrationStatusLabel,
  coverageExclusions,
  COST_EVIDENCE_UNAVAILABLE,
  completedJobCostLine,
  costCoverageLine,
  costDistributionLine,
  costEvidenceExclusions,
  costIntegrityLine,
  costOutcomeLine,
  costStratumLine,
  costStatusLine,
  currencyTotalLine,
  coverageLine,
  coverageStatusLabel,
  decisionLinkLine,
  evidenceBucketLabel,
  evidenceFreshnessLine,
  evidenceLevelLabel,
  failureLine,
  firstAttemptLine,
  formatDuration,
  featureCannotLine,
  guideProgressLine,
  healthAttributionLine,
  healthExclusionLine,
  healthLatestLine,
  healthNextStepLines,
  healthSummaryLine,
  inspectionPageLine,
  inspectionScanLine,
  jobCandidateSummary,
  jobCandidateVerdict,
  jobOutcomeLabel,
  latencyExclusions,
  latencyLine,
  outputEvaluationLabel,
  outputFeedbackAvailability,
  ratioLine,
  readinessStateLabel,
  recordAnalysisLine,
  recordEligibilityLabel,
  replayCheckCountsLine,
  replayCoverageLine,
  replayDecisionLine,
  replayDigestLine,
  replayIntegrityLabel,
  replayModeLabel,
  replayModeLine,
  replayOutcomeLine,
  replayScopeLine,
  retryIntegrityLine,
  retryRateLine,
  retryWaitLine,
  selectionLabel,
  shadowAvailabilityLine,
  shortDecisionId,
  shortJobId,
  shadowCoverageLine,
  shadowDecisionLine,
  shadowEvidenceLine,
  shadowOrderLine,
  shadowResultLine,
  shadowScopeLine,
  shadowStatusLabel,
  shadowStrategyDocLine,
  shadowStrategyLabel,
  shadowStrategyLimitLine,
  stepStatusLabel,
  shadowStrategyStatusLabel,
  stageEvidenceLine,
  presentRoutingError,
  routingConfidenceLabel,
  routingOutcomeLabel,
  routingOutcomeTone,
  taskCategoryLabel,
  routingPreferenceEffectLine,
  routingPreferenceKindLabel,
  routingPreferenceLine,
  routingPreferenceScopeLabel,
  routingPreferencesSummaryLine,
} from "./routing";
import type {
  AttemptCounts,
  CalibrationCoverage,
  CalibrationSemantics,
  CompletedJobCost,
  CostCoverage,
  CostIntegrity,
  CostReport,
  CostStratum,
  CurrencyDistribution,
  CurrencyTotal,
  OutcomeCost,
  FailureCounts,
  FirstAttemptCounts,
  LatencyMetric,
  LevelCalibration,
  OrderingAssessment,
  Ratio,
  ReplayCheckCounts,
  ReplayCoverage,
  ReplayMode,
  ReplayOutcomes,
  ReplayReport,
  ReplayedDecision,
  RetryIntegrity,
  RetryWait,
  StratumCalibration,
  RouteCandidate,
  RouteRecommendation,
  RoutingPreferenceEntry,
  RoutingDecision,
  ShadowCandidate,
  ShadowCoverage,
  ShadowDecision,
  ShadowEvidence,
  ShadowRankingReport,
  ShadowStrategyDoc,
  ShadowStrategyResult,
} from "../types/routing";

const candidate = (overrides: Partial<RouteCandidate> = {}): RouteCandidate => ({
  providerId: "local.a1111",
  providerLabel: "Local Automatic1111",
  modelId: "sdxl.safetensors",
  registryId: "local.a1111:sdxl.safetensors",
  capability: "text_to_image",
  capabilityStatus: "discovered",
  eligibility: "eligible",
  admission: "safe",
  availability: "authenticated",
  remote: false,
  score: { compatibility: 3, availability: 2, admission: 3, preference: 0, total: 19 },
  confidence: "high",
  rank: 1,
  advantages: ["task compatibility is backed by the provider's own model listing"],
  limitations: [],
  missingEvidence: [],
  blockers: [],
  ...overrides,
});

const recommendation = (overrides: Partial<RouteRecommendation> = {}): RouteRecommendation => ({
  schemaVersion: 1,
  decisionId: "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60",
  classification: {
    category: "text_to_image",
    supported: true,
    confidence: "explicit",
    evidence: ["the caller named text to image"],
    alternatives: [],
    missingInformation: [],
    needsClarification: false,
  },
  requirements: {},
  outcome: "recommended",
  recommended: candidate(),
  alternatives: [],
  blocked: [],
  reasons: ["sdxl.safetensors matches text to image"],
  tradeOffs: [],
  unknowns: [],
  confidence: "high",
  evidence: {
    snapshotAgeMs: 400,
    snapshotStale: false,
    snapshotAvailable: true,
    modelsDiscovered: true,
    decidedAtMs: 1_700_000_000_000,
  },
  advisory: "Recommendation only. NEXORA has not started an engine, loaded a model, spent credit or created a job.",
  ...overrides,
});

describe("routing presenters", () => {
  it("labels every outcome without softening it", () => {
    expect(routingOutcomeLabel("recommended")).toBe("RECOMMENDED");
    expect(routingOutcomeLabel("resource_blocked")).toBe("RESOURCE BLOCKED");
    expect(routingOutcomeLabel("unsupported_task")).toBe("UNSUPPORTED");
    expect(routingOutcomeLabel("needs_user_choice")).toBe("NEEDS YOUR CHOICE");
    expect(routingOutcomeLabel("no_compatible_provider")).toBe("NO COMPATIBLE PROVIDER");
    expect(routingOutcomeLabel("something_new")).toBe("SOMETHING NEW");
  });

  it("gives blocked and recommended visually distinct tones", () => {
    expect(routingOutcomeTone("recommended")).toBe("recommended");
    expect(routingOutcomeTone("resource_blocked")).toBe("blocked");
    expect(routingOutcomeTone("unsupported_task")).toBe("unsupported");
    expect(routingOutcomeTone("needs_user_choice")).toBe("choice");
    expect(routingOutcomeTone("needs_review")).toBe("unknown");
  });

  it("shows confidence as a word, never as a number", () => {
    expect(routingConfidenceLabel("high")).toBe("HIGH CONFIDENCE");
    expect(routingConfidenceLabel("unknown")).toBe("UNKNOWN CONFIDENCE");
  });

  it("names an unknown model as unknown instead of borrowing the provider's name", () => {
    expect(candidateTitle(candidate())).toBe("sdxl.safetensors");
    const unknown = candidate({ modelId: null, registryId: null });
    expect(candidateTitle(unknown)).toContain("model unknown");
    expect(candidateTitle(unknown)).toContain("Local Automatic1111");
  });

  it("labels eligibility and rank separately", () => {
    expect(candidateStatusLabel(candidate())).toBe("RECOMMENDED");
    expect(candidateStatusLabel(candidate({ rank: 2 }))).toBe("ALTERNATIVE #2");
    expect(candidateStatusLabel(candidate({ rank: null }))).toBe("ELIGIBLE");
    expect(candidateStatusLabel(candidate({ eligibility: "blocked", rank: null }))).toBe("BLOCKED");
  });

  it("prints the recorded score components, or nothing when unscored", () => {
    expect(candidateScoreLine(candidate())).toBe(
      "score 19 (compat 3 · availability 2 · admission 3 · preference 0)",
    );
    expect(candidateScoreLine(candidate({ score: null }))).toBeNull();
  });

  it("keeps missing evidence and blockers in their own lists", () => {
    const partial = candidate({
      missingEvidence: ["no resource admission was computed", "installed state is unknown"],
      blockers: [{ kind: "privacy", detail: "the request is local-only and this provider is a cloud service" }],
    });
    expect(candidateMissingLines(partial)).toHaveLength(2);
    expect(candidateBlockerLines(partial)[0]).toContain("local-only");
    expect(candidateBlockerLines(candidate())).toHaveLength(0);
  });

  it("reports unmeasured evidence honestly in the freshness line", () => {
    expect(evidenceFreshnessLine(recommendation())).toBe("snapshot 0s old · models discovered");
    expect(
      evidenceFreshnessLine(
        recommendation({
          evidence: {
            snapshotAgeMs: 90_000,
            snapshotStale: true,
            snapshotAvailable: true,
            modelsDiscovered: false,
            decidedAtMs: 1,
          },
        }),
      ),
    ).toBe("stale snapshot · models not discovered");
    expect(
      evidenceFreshnessLine(
        recommendation({
          evidence: {
            snapshotAgeMs: 0,
            snapshotStale: false,
            snapshotAvailable: false,
            modelsDiscovered: false,
            decidedAtMs: 1,
          },
        }),
      ),
    ).toContain("no machine measurement");
  });

  it("explains an unsupported task in the task label", () => {
    expect(taskCategoryLabel("image_to_image")).toBe("Image to image (unsupported)");
    expect(taskCategoryLabel("mesh_processing")).toBe("Mesh processing");
    expect(taskCategoryLabel(null)).toBe("Unclassified task");
  });

  it("surfaces routing errors as readable text", () => {
    expect(presentRoutingError("allowCloud=false conflicts")).toContain("conflicts");
    expect(presentRoutingError(new Error("boom"))).toBe("boom");
    expect(presentRoutingError({})).toBe("Routing failed");
  });

  it("labels every selection state distinctly", () => {
    expect(selectionLabel("recommended")).toBe("RECOMMENDED CANDIDATE CHOSEN");
    expect(selectionLabel("alternative")).toBe("ALTERNATIVE CHOSEN");
    expect(selectionLabel("dismissed")).toBe("DISMISSED");
    expect(selectionLabel("none")).toBe("NO CHOICE RECORDED");
  });

  it("keeps job success and output judgement separate", () => {
    expect(jobOutcomeLabel("succeeded")).toBe("JOB SUCCEEDED");
    expect(jobOutcomeLabel("teleported")).toBe("JOB OUTCOME UNKNOWN");
    expect(outputEvaluationLabel("unreviewed")).toBe("OUTPUT UNREVIEWED");
    expect(outputEvaluationLabel("rejected")).toBe("OUTPUT REJECTED");
  });

  it("never renders a zero denominator as 0 percent", () => {
    const empty: Ratio = { numerator: 0, denominator: 0, percent: null, level: "insufficient" };
    expect(ratioLine("Job success", empty)).toBe("Job success: insufficient evidence (0 of 0)");
    const small: Ratio = { numerator: 3, denominator: 4, percent: 75, level: "insufficient" };
    expect(ratioLine("Acceptance", small)).toBe("Acceptance: 75% (3/4, insufficient evidence)");
    const usable: Ratio = { numerator: 18, denominator: 20, percent: 90, level: "usable" };
    expect(ratioLine("Acceptance", usable)).toContain("usable sample");
  });

  it("names the evidence level instead of hiding it", () => {
    expect(evidenceLevelLabel("preliminary")).toBe("preliminary only");
    expect(evidenceLevelLabel("nonsense")).toBe("insufficient evidence");
  });

  it("calls an unlinked job history, not a failure", () => {
    expect(decisionLinkLine(null)).toBe("No routing decision recorded");
    expect(decisionLinkLine(undefined)).toBe("No routing decision recorded");
  });

  it("summarises a recorded decision without inventing a job outcome", () => {
    const decision: RoutingDecision = {
      decisionId: "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60",
      schemaVersion: 1,
      decidedAtMs: 1_700_000_000_000,
      taskCategory: "text_to_image",
      outcome: "recommended",
      confidence: "high",
      recommended: { providerId: "local.a1111", modelId: "sdxl.safetensors" },
      selected: null,
      selection: "none",
      jobId: null,
      jobStatus: null,
      jobOutcome: "unknown",
      outputEvaluation: "unreviewed",
      rating: null,
      feedbackNote: null,
      updatedAtMs: 1_700_000_000_000,
      summary: {
        candidates: [{ providerId: "local.a1111", modelId: "sdxl.safetensors" }],
        blockedCount: 0,
        reasons: ["sdxl.safetensors matches text to image"],
        unknowns: [],
        snapshotAgeMs: 400,
        snapshotStale: false,
        snapshotAvailable: true,
        modelsDiscovered: true,
      },
    };
    expect(decisionLinkLine(decision)).toContain("0192f1c9");
    expect(decisionLinkLine(decision)).toContain("NO CHOICE RECORDED");
    expect(decisionLinkLine(decision)).toContain("JOB OUTCOME UNKNOWN");
    const unlinked = decisionLinkLine({ ...decision, jobOutcome: "succeeded" });
    expect(unlinked).toContain("JOB SUCCEEDED");
    expect(decision.summary.reasons.join(" ")).not.toContain("a lighthouse");
  });

  it("carries the persisted decision id from the recommendation", () => {
    expect(recommendation().decisionId).toBe("0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60");
  });

  it("keeps the advisory boundary visible", () => {
    expect(recommendation().advisory).toContain("Recommendation only");
    expect(recommendation().advisory).toContain("has not started an engine");
  });
});

describe("output quality feedback availability", () => {
  const recorded = (overrides: Partial<RoutingDecision> = {}): RoutingDecision => ({
    decisionId: "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60",
    schemaVersion: 1,
    decidedAtMs: 1_700_000_000_000,
    taskCategory: "text_to_image",
    outcome: "recommended",
    confidence: "high",
    recommended: { providerId: "local.a1111", modelId: "sdxl.safetensors" },
    selected: { providerId: "local.a1111", modelId: "sdxl.safetensors" },
    selection: "recommended",
    jobId: null,
    jobStatus: null,
    jobOutcome: "unknown",
    outputEvaluation: "unreviewed",
    rating: null,
    feedbackNote: null,
    updatedAtMs: 1_700_000_000_000,
    summary: {
      candidates: [{ providerId: "local.a1111", modelId: "sdxl.safetensors" }],
      blockedCount: 0,
      reasons: ["sdxl.safetensors matches text to image"],
      unknowns: [],
      snapshotAgeMs: 400,
      snapshotStale: false,
      snapshotAvailable: true,
      modelsDiscovered: true,
    },
    ...overrides,
  });

  it("offers output feedback only for a linked job that succeeded", () => {
    const ready = outputFeedbackAvailability(
      recorded({ jobId: "job-1", jobStatus: "completed", jobOutcome: "succeeded" }),
    );
    expect(ready.available).toBe(true);
    expect(ready.reason).toBe("");
  });

  it("refuses output feedback when no valid job exists", () => {
    const none = outputFeedbackAvailability(null);
    expect(none.available).toBe(false);
    expect(none.reason).toBe("No routing decision recorded");

    const unlinked = outputFeedbackAvailability(recorded());
    expect(unlinked.available).toBe(false);
    expect(unlinked.reason).toBe("Link a finished job before judging its output");

    const queued = outputFeedbackAvailability(
      recorded({ jobId: "job-1", jobStatus: "queued", jobOutcome: "queued" }),
    );
    expect(queued.available).toBe(false);
    expect(queued.reason).toContain("has not finished");

    const running = outputFeedbackAvailability(
      recorded({ jobId: "job-1", jobStatus: "running", jobOutcome: "running" }),
    );
    expect(running.available).toBe(false);
    expect(running.reason).toContain("has not finished");

    const failed = outputFeedbackAvailability(
      recorded({ jobId: "job-1", jobStatus: "failed", jobOutcome: "failed" }),
    );
    expect(failed.available).toBe(false);
    expect(failed.reason).toContain("failed");

    const cancelled = outputFeedbackAvailability(
      recorded({ jobId: "job-1", jobStatus: "cancelled", jobOutcome: "cancelled" }),
    );
    expect(cancelled.available).toBe(false);
    expect(cancelled.reason).toContain("cancelled");

    const unknown = outputFeedbackAvailability(
      recorded({ jobId: "job-1", jobStatus: null, jobOutcome: "unknown" }),
    );
    expect(unknown.available).toBe(false);
    expect(unknown.reason).toContain("unknown");
  });

  it("keeps recommendation feedback available without a job", () => {
    const dismissed = recorded({ selection: "dismissed", selected: null, jobId: null });
    expect(selectionLabel(dismissed.selection)).toBe("DISMISSED");
    expect(outputFeedbackAvailability(dismissed).available).toBe(false);

    const alternative = recorded({
      selection: "alternative",
      selected: { providerId: "cloud.gemini", modelId: "gemini-nano-banana-2.1" },
      jobId: null,
    });
    expect(selectionLabel(alternative.selection)).toBe("ALTERNATIVE CHOSEN");
    expect(outputFeedbackAvailability(alternative).available).toBe(false);
  });

  it("never reports unavailable output as accepted or rejected", () => {
    const waiting = recorded({ jobId: "job-1", jobStatus: "queued", jobOutcome: "queued" });
    expect(outputFeedbackAvailability(waiting).available).toBe(false);
    expect(outputEvaluationLabel(waiting.outputEvaluation)).toBe("OUTPUT UNREVIEWED");
    expect(decisionLinkLine(waiting)).toContain("JOB QUEUED");
  });
});

describe("evidence coverage presentation", () => {
  const ratio = (numerator: number, denominator: number, percent: number | null): Ratio => ({
    numerator,
    denominator,
    percent,
    level: denominator < 5 ? "insufficient" : denominator < 20 ? "preliminary" : "usable",
  });

  it("reports complete coverage with its own counts", () => {
    expect(coverageLine("Provider identity", ratio(5, 5, 100), "complete")).toBe(
      "Provider identity: 100% (5/5) · COMPLETE",
    );
  });

  it("reports partial and low coverage without inflating them", () => {
    expect(coverageLine("Model identity", ratio(8, 10, 80), "partial")).toBe(
      "Model identity: 80% (8/10) · PARTIAL",
    );
    expect(coverageLine("Job correlation", ratio(2, 9, 22), "low")).toContain("LOW COVERAGE");
  });

  it("labels a small sample as insufficient instead of a result", () => {
    expect(coverageLine("Measured duration", ratio(3, 3, 100), "insufficient_data")).toBe(
      "Measured duration: 100% (3/3) · INSUFFICIENT DATA",
    );
  });

  it("never renders a zero denominator as zero percent", () => {
    const line = coverageLine("Output reviewed", ratio(0, 0, null), "unavailable");
    expect(line).toBe("Output reviewed: no eligible evidence");
    expect(line).not.toContain("0%");
    expect(line).not.toContain("100");
  });

  it("keeps unknown, unverifiable and invalid counts visible", () => {
    const line = coverageExclusions([
      { label: "unknown", count: 2 },
      { label: "unverifiable", count: 1 },
      { label: "invalid", count: 0 },
    ]);
    expect(line).toBe("2 unknown · 1 unverifiable");
    expect(line).not.toContain("invalid");
    expect(coverageExclusions([{ label: "unknown", count: 0 }])).toBe("");
  });

  it("names the coverage state and falls back honestly", () => {
    expect(coverageStatusLabel("complete")).toBe("COMPLETE");
    expect(coverageStatusLabel("insufficient_data")).toBe("INSUFFICIENT DATA");
    expect(coverageStatusLabel("unavailable")).toBe("NO ELIGIBLE EVIDENCE");
    expect(coverageStatusLabel("nonsense")).toBe("NO ELIGIBLE EVIDENCE");
  });

  it("renders separate task strata from separate inputs", () => {
    const image = coverageLine("providers verified", ratio(12, 15, 80), "partial");
    const mesh = coverageLine("providers verified", ratio(3, 4, 75), "insufficient_data");
    expect(image).toBe("providers verified: 80% (12/15) · PARTIAL");
    expect(mesh).toBe("providers verified: 75% (3/4) · INSUFFICIENT DATA");
    expect(image).not.toBe(mesh);
  });
});

const metric = (overrides: Partial<LatencyMetric> = {}): LatencyMetric => ({
  samples: 0,
  pending: 0,
  missing: 0,
  invalid: 0,
  unmeasurable: 0,
  distribution: null,
  status: "insufficient",
  ...overrides,
});

const measured = (samples: number, medianMs = 3200): LatencyMetric =>
  metric({
    samples,
    status: samples >= 20 ? "usable" : "preliminary",
    distribution: {
      samples,
      minimumMs: 1200,
      medianMs,
      p75Ms: 4000,
      p90Ms: 9800,
      maximumMs: 9800,
      meanMs: 3600,
      method: "nearest rank",
    },
  });

describe("latency evidence presentation", () => {
  it("formats milliseconds, seconds and minutes without false precision", () => {
    expect(formatDuration(820)).toBe("820 ms");
    expect(formatDuration(3_400)).toBe("3.4 s");
    expect(formatDuration(12_400)).toBe("12 s");
    expect(formatDuration(125_000)).toBe("2 min 5 s");
    expect(formatDuration(120_000)).toBe("2 min");
    expect(formatDuration(-1)).toBe("unavailable");
  });

  it("never renders an unmeasured metric as zero", () => {
    const line = latencyLine("Queue wait", metric({ pending: 2 }));
    expect(line).toBe("Queue wait: no measurement · 2 pending excluded");
    expect(line).not.toContain("0 ms");
    expect(line).not.toContain("0 s");
    expect(latencyLine("Execution", metric())).toBe("Execution: no measurement (no eligible job)");
  });

  it("reports a small sample as insufficient instead of a percentile", () => {
    const line = latencyLine("Execution", metric({ samples: 3, status: "insufficient" }));
    expect(line).toBe("Execution: 3 samples · insufficient data");
    expect(line).not.toContain("median");
  });

  it("shows median, sample count and range when the policy permits", () => {
    const line = latencyLine("Execution", measured(8));
    expect(line).toContain("3.2 s median");
    expect(line).toContain("8 samples");
    expect(line).toContain("1.2 s–9.8 s");
    expect(line).toContain("preliminary only");
    expect(line).not.toContain("p90");
  });

  it("counts every excluded bucket that holds a job", () => {
    const line = latencyExclusions(metric({ pending: 2, missing: 1, invalid: 3 }));
    expect(line).toBe("2 pending · 1 missing · 3 invalid");
    expect(latencyExclusions(metric())).toBe("");
  });

  it("separates a usable sample from insufficient data", () => {
    expect(latencyLine("Execution", measured(25))).toContain("usable sample");
    expect(latencyLine("Execution", measured(6))).toContain("preliminary only");
  });

  it("declares stage timing unavailable instead of inventing stages", () => {
    expect(
      stageEvidenceLine({ available: false, stages: [], reason: "free-text progress only" }),
    ).toBe("Stages: unavailable — free-text progress only");
    expect(stageEvidenceLine({ available: true, stages: ["generate 1.2 s"], reason: "" })).toBe(
      "Stages: generate 1.2 s",
    );
  });

  it("keeps separate strata separate", () => {
    expect(latencyLine("execution", measured(8, 3200))).not.toBe(
      latencyLine("execution", measured(8, 6400)),
    );
  });
});

const ratio = (numerator: number, denominator: number): Ratio => ({
  numerator,
  denominator,
  percent: denominator > 0 ? Math.round((numerator / denominator) * 100) : null,
  level: denominator >= 20 ? "usable" : denominator >= 5 ? "preliminary" : "insufficient",
});

const firstAttempts = (overrides: Partial<FirstAttemptCounts> = {}): FirstAttemptCounts => ({
  completed: 0,
  failed: 0,
  cancelled: 0,
  running: 0,
  waitingForQuota: 0,
  unverified: 0,
  contradictory: 0,
  ...overrides,
});

const attemptCounts = (overrides: Partial<AttemptCounts> = {}): AttemptCounts => ({
  observed: 0,
  open: 0,
  closed: 0,
  claimEvents: 0,
  failedEvents: 0,
  completedEvents: 0,
  cancelledEvents: 0,
  missingTerminalEvidence: 0,
  duplicateEvents: 0,
  outOfOrderEvents: 0,
  ...overrides,
});

const failures = (overrides: Partial<FailureCounts> = {}): FailureCounts => ({
  failedJobs: 0,
  retryable: 0,
  nonRetryable: 0,
  unclassified: 0,
  retryAvailable: 0,
  exhausted: 0,
  exhaustedShare: ratio(0, 0),
  ...overrides,
});

const integrity = (overrides: Partial<RetryIntegrity> = {}): RetryIntegrity => ({
  jobsWithoutEvents: 0,
  legacyJobs: 0,
  missingHistoryJobs: 0,
  contradictoryJobs: 0,
  duplicateEvents: 0,
  outOfOrderEvents: 0,
  unverifiedRequeues: 0,
  ...overrides,
});

const retryWait = (overrides: Partial<RetryWait> = {}): RetryWait => ({
  samples: 0,
  invalid: 0,
  unverified: 0,
  distribution: null,
  status: "insufficient",
  ...overrides,
});

describe("retry and attempt evidence presentation", () => {
  it("shows the retry rate with its denominator and exclusions", () => {
    expect(retryRateLine(ratio(2, 6), 4)).toBe(
      "Retry rate: 33% (2/6, preliminary only) · 4 never started excluded",
    );
    expect(retryRateLine(ratio(0, 3), 0)).toContain("0% (0/3");
  });
  it("never renders a zero denominator as a percentage", () => {
    const line = retryRateLine(ratio(0, 0), 2);
    expect(line).toContain("insufficient evidence (0 of 0)");
    expect(line).not.toContain("0%");
  });
  it("lists first-attempt outcomes and drops empty buckets", () => {
    expect(firstAttemptLine(firstAttempts({ completed: 4, failed: 2 }))).toBe(
      "First attempt: 4 completed · 2 failed",
    );
    expect(firstAttemptLinesEmpty()).toBe("First attempt: no attempt yet");
  });
  it("separates unverified and contradictory first attempts", () => {
    const line = firstAttemptLine(firstAttempts({ completed: 1, unverified: 2, contradictory: 1 }));
    expect(line).toContain("2 unverified");
    expect(line).toContain("1 contradictory");
  });
  it("states attempts, claims and missing closing events", () => {
    const line = attemptsLine(
      attemptCounts({ observed: 9, closed: 8, open: 1, claimEvents: 8, missingTerminalEvidence: 2 }),
    );
    expect(line).toBe(
      "Attempts: 9 observed (8 closed, 1 in progress) · 8 claims recorded · 2 without a closing event",
    );
  });
  it("distinguishes retryable, non-retryable and unclassified failures", () => {
    const line = failureLine(failures({ failedJobs: 5, retryable: 2, nonRetryable: 2, unclassified: 1, exhausted: 3 }));
    expect(line).toBe(
      "Failed jobs: 5 · 2 retryable · 2 non-retryable · 1 unclassified · 3 spent every attempt",
    );
  });
  it("shows a retry wait only at the sample policy", () => {
    expect(retryWaitLine(retryWait())).toBe("Retry wait: no measurement");
    expect(retryWaitLine(retryWait({ samples: 2 }))).toBe(
      "Retry wait: 2 samples · insufficient data",
    );
    const measured = retryWait({
      samples: 6,
      status: "preliminary",
      distribution: {
        samples: 6,
        minimumMs: 900,
        medianMs: 2_400,
        p75Ms: 3_000,
        p90Ms: 4_000,
        maximumMs: 4_000,
        meanMs: 2_500,
        method: "nearest rank",
      },
    });
    expect(retryWaitLine(measured)).toBe("Retry wait: 2.4 s median · 6 samples");
  });
  it("counts invalid and unverified waits as exclusions", () => {
    expect(retryWaitLine(retryWait({ samples: 0, invalid: 1, unverified: 2 }))).toBe(
      "Retry wait: no measurement · 2 unverified · 1 invalid excluded",
    );
  });
  it("reports integrity honestly, including the clean case", () => {
    expect(retryIntegrityLine(integrity(), 3)).toBe(
      "Evidence integrity: attempt history complete for every job",
    );
    expect(retryIntegrityLine(integrity(), 0)).toBe("Evidence integrity: no jobs recorded yet");
    const line = retryIntegrityLine(
      integrity({ legacyJobs: 1, missingHistoryJobs: 2, contradictoryJobs: 1, duplicateEvents: 3 }),
      6,
    );
    expect(line).toContain("1 legacy");
    expect(line).toContain("2 with retry history missing");
    expect(line).toContain("1 contradictory");
    expect(line).toContain("3 duplicate events");
  });
});

function firstAttemptLinesEmpty(): string {
  return firstAttemptLine(firstAttempts());
}

const costTotal = (overrides: Partial<CurrencyTotal> = {}): CurrencyTotal => ({
  currency: "USD",
  records: 1,
  jobs: 1,
  total: "12.34",
  scale: 2,
  overflowed: false,
  sources: ["provider_reported"],
  ...overrides,
});

const costCoverage = (overrides: Partial<CostCoverage> = {}): CostCoverage => ({
  covered: 0,
  denominator: 0,
  ratio: ratio(0, 0),
  state: "no_source",
  missing: 0,
  unknown: 0,
  invalid: 0,
  conflicting: 0,
  unattributable: 0,
  legacy: 0,
  pending: 0,
  estimated: 0,
  denominatorDefinition: "Every job row in the store.",
  ...overrides,
});

const costIntegrity = (overrides: Partial<CostIntegrity> = {}): CostIntegrity => ({
  records: 0,
  duplicates: 0,
  conflictingRecords: 0,
  conflictingJobs: 0,
  invalidAmounts: 0,
  negativeAmounts: 0,
  missingCurrency: 0,
  unknownCurrency: 0,
  missingJobAttribution: 0,
  deletedJob: 0,
  providerAttributionUncertain: 0,
  modelAttributionUncertain: 0,
  pendingRecords: 0,
  estimatedRecords: 0,
  legacyRecords: 0,
  unknownSourceRecords: 0,
  zeroAmountRecords: 0,
  overflowedGroups: 0,
  ...overrides,
});

const costReport = (overrides: Partial<CostReport> = {}): CostReport => ({
  schemaVersion: 1,
  queries: 1,
  sourceAvailable: false,
  sources: [],
  population: {
    jobs: 0,
    completed: 0,
    failed: 0,
    cancelled: 0,
    open: 0,
    withVerifiedCost: 0,
    estimated: 0,
    pending: 0,
    missing: 0,
    unknown: 0,
    invalid: 0,
    conflicting: 0,
    unattributable: 0,
    legacy: 0,
    records: 0,
    buckets: [],
  },
  coverage: costCoverage(),
  actual: [],
  estimated: [],
  distribution: [],
  perCompletedJob: [],
  byTask: [],
  byProvider: [],
  byModel: [],
  byOutcome: [],
  integrity: costIntegrity(),
  futureRequirements: [],
  notes: [],
  ...overrides,
});

const costStratum = (overrides: Partial<CostStratum> = {}): CostStratum => ({
  task: "text_to_image",
  provider: "provider-a",
  model: "model-a",
  jobs: 2,
  covered: 0,
  coverage: ratio(0, 2),
  totals: [],
  ...overrides,
});

describe("cost evidence presentation", () => {
  it("states that actual cost is unavailable instead of rendering zero", () => {
    const line = costStatusLine(costReport());
    expect(line).toBe(COST_EVIDENCE_UNAVAILABLE);
    expect(line).toContain("Actual cost data unavailable");
    expect(line).not.toContain("0.00");
    expect(line).not.toContain("$");
  });

  it("never presents a missing source as a coverage result", () => {
    const line = costCoverageLine(
      costCoverage({ state: "no_source", denominator: 4, ratio: ratio(0, 4) }),
    );
    expect(line).toBe(COST_EVIDENCE_UNAVAILABLE);
    expect(line).not.toContain("0%");
  });

  it("reports coverage with its denominator and state", () => {
    expect(
      costCoverageLine(
        costCoverage({ covered: 5, denominator: 5, ratio: ratio(5, 5), state: "complete" }),
      ),
    ).toBe("Cost coverage: 100% (5 of 5 jobs) · COMPLETE");
    expect(
      costCoverageLine(
        costCoverage({ covered: 3, denominator: 6, ratio: ratio(3, 6), state: "partial" }),
      ),
    ).toBe("Cost coverage: 50% (3 of 6 jobs) · PARTIAL");
  });

  it("never renders a zero denominator as zero percent", () => {
    const line = costCoverageLine(
      costCoverage({ state: "no_jobs", covered: 0, denominator: 0, ratio: ratio(0, 0) }),
    );
    expect(line).toBe("Cost coverage: no jobs in the population");
    expect(line).not.toContain("0%");
  });

  it("shows an exact recorded total with its record and job counts", () => {
    expect(currencyTotalLine(costTotal())).toBe("USD 12.34 · 1 record · 1 job");
    expect(currencyTotalLine(costTotal({ records: 3, jobs: 2 }))).toBe(
      "USD 12.34 · 3 records · 2 jobs",
    );
  });

  it("keeps currencies apart and never adds them together", () => {
    const usd = currencyTotalLine(costTotal({ currency: "USD", total: "5.00" }));
    const eur = currencyTotalLine(costTotal({ currency: "EUR", total: "7.50" }));
    expect(usd).toContain("USD 5.00");
    expect(eur).toContain("EUR 7.50");
    expect(usd).not.toBe(eur);
    expect(usd).not.toContain("EUR");
  });

  it("says a total is unavailable rather than showing a fabricated zero", () => {
    const line = currencyTotalLine(costTotal({ total: null, overflowed: true, records: 2 }));
    expect(line).toContain("total unavailable");
    expect(line).toContain("sum overflowed, excluded");
    expect(line).not.toContain("0.00");
  });

  it("publishes cost per completed job only at the sample policy", () => {
    const entry: CompletedJobCost = {
      currency: "USD",
      completedJobs: 5,
      coveredCompletedJobs: 5,
      total: "5.00",
      perCompletedJob: "1",
      status: "preliminary",
      denominatorDefinition: "Completed jobs with a verified actual cost record.",
    };
    expect(completedJobCostLine(entry)).toBe(
      "Cost per completed job (USD): 1 · 5 of 5 completed jobs carry a verified cost · preliminary only",
    );
    expect(completedJobCostLine({ ...entry, perCompletedJob: null, coveredCompletedJobs: 2 })).toBe(
      "Cost per completed job (USD): not published · 2 of 5 completed jobs carry a verified cost · preliminary only",
    );
  });

  it("formats a distribution with its sample count", () => {
    const distribution: CurrencyDistribution = {
      currency: "USD",
      samples: 5,
      minimum: "1.00",
      median: "3.00",
      maximum: "5.00",
      mean: "3",
      method: "exact decimal",
    };
    expect(costDistributionLine(distribution)).toBe(
      "USD 1.00–5.00 · median 3.00 · mean 3 · 5 samples",
    );
  });

  it("counts only the exclusion buckets that hold jobs", () => {
    expect(costEvidenceExclusions(costCoverage({ missing: 3, conflicting: 1 }))).toBe(
      "3 missing · 1 conflicting",
    );
    expect(costEvidenceExclusions(costCoverage())).toBe("");
  });

  it("reports integrity honestly, including the empty case", () => {
    expect(costIntegrityLine(costIntegrity())).toBe(
      "Financial integrity: no cost record exists to check",
    );
    expect(
      costIntegrityLine(costIntegrity({ records: 4, duplicates: 1, conflictingRecords: 2 })),
    ).toBe("Financial integrity: 1 duplicate · 2 conflicting");
  });

  it("marks an unmeasured stratum as such instead of as zero cost", () => {
    const line = costStratumLine("provider-a · model unknown", costStratum({ model: null }));
    expect(line).toContain("2 jobs · 0 cost-covered · no verified cost");
  });

  it("does not assume failed jobs are free", () => {
    const entry: OutcomeCost = {
      outcome: "failed",
      jobs: 2,
      covered: 1,
      coverage: ratio(1, 2),
      totals: [costTotal({ total: "2.00" })],
    };
    expect(costOutcomeLine(entry)).toBe(
      "Failed jobs · 2 jobs · 1 cost-covered · USD 2.00 · 1 record · 1 job",
    );
  });

  it("keeps estimates out of the actual-cost list", () => {
    const report = costReport({
      estimated: [costTotal({ total: "9.00", sources: ["estimated"] })],
    });
    expect(report.actual).toHaveLength(0);
    expect(currencyTotalLine(report.estimated[0])).toContain("9.00");
  });

  it("renders null and empty reports without a fabricated figure", () => {
    const report = costReport();
    const lines = [
      costStatusLine(report),
      costCoverageLine(report.coverage),
      costIntegrityLine(report.integrity),
      costEvidenceExclusions(report.coverage),
    ];
    for (const line of lines) {
      expect(line).not.toContain("$0.00");
      expect(line).not.toContain("0.00");
    }
  });
});

const calibrationSemantics = (
  overrides: Partial<CalibrationSemantics> = {},
): CalibrationSemantics => ({
  scale: "ordinal",
  probabilistic: false,
  declaredLabels: ["high", "medium", "low", "unknown"],
  storedAs: "routing_decisions.confidence (TEXT NOT NULL)",
  derivedFrom: "routing::confidence_of",
  comparableAcrossTasks: false,
  comparableAcrossProviders: false,
  numericBins: { available: false, reason: "No numeric confidence score exists." },
  expectedCalibrationError: { available: false, reason: "ECE needs a probability." },
  brierScore: { available: false, reason: "The Brier score needs a probability." },
  reason: "Ordinal heuristic label.",
  ...overrides,
});

const levelCalibration = (overrides: Partial<LevelCalibration> = {}): LevelCalibration => ({
  level: "high",
  declaredRank: 3,
  ranked: true,
  decisions: 24,
  eligible: 24,
  succeeded: 18,
  failed: 6,
  cancelled: 0,
  nonTerminal: 0,
  deletedJob: 0,
  unlinked: 0,
  unknownOutcome: 0,
  success: ratio(18, 24),
  status: "tentative",
  observedRank: 1,
  rankGap: -2,
  ...overrides,
});

const calibrationCoverage = (
  overrides: Partial<CalibrationCoverage> = {},
): CalibrationCoverage => ({
  decisions: 8,
  recognizedConfidence: 7,
  invalidConfidence: 1,
  unlinked: 1,
  deletedJob: 1,
  nonTerminal: 1,
  unknownOutcome: 1,
  cancelled: 1,
  eligible: 2,
  succeeded: 1,
  failed: 1,
  ...overrides,
});

const orderingAssessment = (
  overrides: Partial<OrderingAssessment> = {},
): OrderingAssessment => ({
  verdict: "contradicted",
  pairs: [],
  reason: "1 of 1 comparable pair(s) show the lower-ranked level succeeding more often.",
  ...overrides,
});

const calibrationStratum = (
  overrides: Partial<StratumCalibration> = {},
): StratumCalibration => ({
  label: "text_to_image",
  decisions: 10,
  eligible: 8,
  success: ratio(6, 8),
  levels: [levelCalibration()],
  ...overrides,
});

describe("confidence calibration presentation", () => {
  it("states that confidence is ordinal, never a probability", () => {
    const line = calibrationSemanticsLine(calibrationSemantics());
    expect(line).toContain("ordinal label");
    expect(line).toContain("not a probability");
    expect(line).toContain("ECE");
    expect(line).toContain("Brier");
    expect(line).not.toContain("%");
  });

  it("has no calibration to present without a stored confidence", () => {
    const line = calibrationSemanticsLine(calibrationSemantics({ scale: "missing" }));
    expect(line).toContain("unavailable");
  });

  it("shows each level with its own sample and success rate", () => {
    const line = calibrationLevelLine(levelCalibration());
    expect(line).toBe(
      "HIGH · 24 decisions · 75% success (18/24) · 24 observations decided · TENTATIVE",
    );
    expect(line).not.toContain("pp");
    expect(line).not.toContain("% of");
  });

  it("never renders an empty denominator as zero percent", () => {
    const line = calibrationLevelLine(
      levelCalibration({ eligible: 0, succeeded: 0, failed: 0, success: ratio(0, 0), status: "unavailable" }),
    );
    expect(line).toContain("no decided outcome");
    expect(line).not.toContain("0%");
    expect(line).toContain("UNAVAILABLE");
  });

  it("says a cancellation was excluded rather than counted as a failure", () => {
    const line = calibrationLevelLine(
      levelCalibration({ cancelled: 2, eligible: 5, succeeded: 4, failed: 1, success: ratio(4, 5) }),
    );
    expect(line).toContain("2 cancelled, excluded");
    expect(line).toContain("4/5");
  });

  it("labels evidence sufficiency instead of implying a verdict", () => {
    expect(calibrationStatusLabel("insufficient_data")).toBe("INSUFFICIENT DATA");
    expect(calibrationStatusLabel("tentative")).toBe("TENTATIVE");
    expect(calibrationStatusLabel("measured")).toBe("MEASURED");
    expect(calibrationStatusLabel("unavailable")).toBe("UNAVAILABLE");
  });

  it("presents the ordering verdict with its reason", () => {
    expect(calibrationOrderingLabel("contradicted")).toBe("CONTRADICTED");
    expect(calibrationOrderingLabel("not_discriminating")).toBe("NOT DISCRIMINATING");
    expect(calibrationOrderingLabel("consistent")).toBe("CONSISTENT");
    const line = calibrationOrderingLine(orderingAssessment());
    expect(line).toContain("CONTRADICTED");
    expect(line).toContain("lower-ranked");
  });

  it("reports coverage and every exclusion without hiding one", () => {
    expect(calibrationCoverageLine(calibrationCoverage())).toBe(
      "8 decisions · 2 eligible (1 succeeded, 1 failed) · 7 with a declared label",
    );
    const exclusions = calibrationExclusions(calibrationCoverage());
    expect(exclusions).toContain("1 with invalid confidence text");
    expect(exclusions).toContain("1 with no linked job");
    expect(exclusions).toContain("1 whose job no longer exists");
    expect(exclusions).toContain("1 not finished yet");
    expect(exclusions).toContain("1 with an unknown outcome");
    expect(exclusions).toContain("1 cancelled");
  });

  it("reports nothing excluded as an empty string", () => {
    expect(
      calibrationExclusions(
        calibrationCoverage({
          invalidConfidence: 0,
          unlinked: 0,
          deletedJob: 0,
          nonTerminal: 0,
          unknownOutcome: 0,
          cancelled: 0,
        }),
      ),
    ).toBe("");
  });

  it("describes a task or provider slice with its own denominator", () => {
    expect(calibrationStratumLine("Text to image", calibrationStratum())).toBe(
      "Text to image · 10 decisions · 75% success (6/8) · 8 observations decided",
    );
    expect(
      calibrationStratumLine("Local A1111", calibrationStratum({ eligible: 0, success: ratio(0, 0) })),
    ).toContain("no decided outcome");
  });
});

describe("offline replay presentation", () => {
  const replayCoverage = (overrides: Partial<ReplayCoverage> = {}): ReplayCoverage => ({
    decisions: 4,
    replayable: 1,
    partiallyReplayable: 2,
    notReplayable: 0,
    invalidEvidence: 1,
    ...overrides,
  });

  const replayChecks = (overrides: Partial<ReplayCheckCounts> = {}): ReplayCheckCounts => ({
    held: 40,
    violated: 2,
    missing: 0,
    invalid: 3,
    unverifiable: 8,
    notApplicable: 39,
    ...overrides,
  });

  const replayOutcomes = (overrides: Partial<ReplayOutcomes> = {}): ReplayOutcomes => ({
    succeeded: 1,
    failed: 1,
    cancelled: 1,
    pending: 0,
    unlinked: 1,
    deleted: 0,
    unknown: 0,
    ...overrides,
  });

  const replayedDecision = (overrides: Partial<ReplayedDecision> = {}): ReplayedDecision => ({
    decisionId: "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60",
    decidedAtMs: 1_700_000_000_000,
    taskCategory: "text_to_image",
    recordedOutcome: "recommended",
    recordedConfidence: "high",
    integrity: "partially_replayable",
    outcomeState: "succeeded",
    attemptCount: 1,
    retried: false,
    checks: [],
    findings: ["ranking: the candidate scores were not stored"],
    ...overrides,
  });

  const replayReport = (overrides: Partial<ReplayReport> = {}): ReplayReport => ({
    schemaVersion: 1,
    generatedAtMs: 3_000,
    readOnly: true,
    liveInfluence: false,
    modes: [],
    coverage: replayCoverage(),
    checks: replayChecks(),
    outcomes: replayOutcomes(),
    digest: "0123456789abcdef",
    deterministic: true,
    detailLimit: 200,
    detailOmitted: 0,
    decisions: [replayedDecision()],
    notes: [],
    ...overrides,
  });

  it("labels every replay mode", () => {
    expect(replayModeLabel("recorded_decision_audit")).toBe("RECORDED DECISION AUDIT");
    expect(replayModeLabel("outcome_reconciliation")).toBe("OUTCOME RECONCILIATION");
    expect(replayModeLabel("evidence_completeness")).toBe("EVIDENCE COMPLETENESS");
    expect(replayModeLabel("route_rederivation")).toBe("FULL ROUTE RE-DERIVATION");
    expect(replayModeLabel("something-new")).toBe("UNKNOWN MODE");
  });

  it("says whether a mode ran and always carries its reason", () => {
    const skipped: ReplayMode = {
      mode: "route_rederivation",
      performed: false,
      reason: "the candidate scores were never stored",
    };
    expect(replayModeLine(skipped)).toBe(
      "UNAVAILABLE · FULL ROUTE RE-DERIVATION — the candidate scores were never stored",
    );
    expect(
      replayModeLine({ mode: "determinism", performed: true, reason: "evaluated twice" }),
    ).toBe("PERFORMED · DETERMINISM — evaluated twice");
  });

  it("announces offline, historical, read-only and no live execution", () => {
    const line = replayScopeLine(replayReport());
    expect(line).toContain("OFFLINE");
    expect(line).toContain("HISTORICAL");
    expect(line).toContain("READ-ONLY");
    expect(line).toContain("NO LIVE EXECUTION");
    expect(line).toContain("4 recorded decisions");
  });

  it("counts each integrity bucket without hiding invalid evidence", () => {
    expect(replayCoverageLine(replayCoverage())).toBe(
      "4 decisions · 1 replayable · 2 partially replayable · 0 not replayable · 1 invalid evidence",
    );
    expect(replayCoverageLine(replayCoverage({ decisions: 1, replayable: 1 }))).toContain(
      "1 decision · ",
    );
  });

  it("counts the checks, including missing and unverifiable evidence", () => {
    expect(replayCheckCountsLine(replayChecks())).toBe(
      "Checks: 40 held · 2 contradicted · 0 missing evidence · 3 invalid · 8 unverifiable · 39 not applicable",
    );
  });

  it("separates decided outcomes from unavailable ones", () => {
    expect(replayOutcomeLine(replayOutcomes())).toBe(
      "Outcomes: 1 succeeded · 1 failed · 1 cancelled · 1 with no linked job · 2 decided, 2 without an available outcome",
    );
    expect(
      replayOutcomeLine(replayOutcomes({ cancelled: 0, unlinked: 0, succeeded: 0, failed: 0 })),
    ).toBe("Outcomes: 0 succeeded · 0 failed · 0 decided, 0 without an available outcome");
  });

  it("describes a replayed decision with its attempts and never as two observations", () => {
    expect(replayDecisionLine(replayedDecision())).toBe(
      "text to image · recommended · high confidence · outcome succeeded",
    );
    expect(
      replayDecisionLine(replayedDecision({ attemptCount: 3, retried: true })),
    ).toBe("text to image · recommended · high confidence · outcome succeeded · 3 attempts");
    expect(replayIntegrityLabel("partially_replayable")).toBe("PARTIALLY REPLAYABLE");
    expect(replayIntegrityLabel("unexpected")).toBe("NOT REPLAYABLE");
  });

  it("shows the digest and whether the replay was deterministic", () => {
    expect(replayDigestLine(replayReport())).toContain("0123456789abcdef");
    expect(replayDigestLine(replayReport())).toContain("deterministic");
    expect(replayDigestLine(replayReport({ deterministic: false }))).toContain(
      "NOT deterministic",
    );
  });
});

describe("shadow ranking presentation", () => {
  const shadowCoverage = (overrides: Partial<ShadowCoverage> = {}): ShadowCoverage => ({
    decisions: 6,
    rankable: 4,
    singleCandidate: 1,
    withoutCandidates: 1,
    duplicateIdentity: 0,
    oversized: 0,
    ...overrides,
  });

  const shadowEvidence = (overrides: Partial<ShadowEvidence> = {}): ShadowEvidence => ({
    identities: 3,
    identitiesWithDecidedOutcomes: 2,
    identitiesWithEnoughOutcomes: 1,
    identitiesWithDurations: 1,
    identitiesWithEnoughDurations: 0,
    decidedObservations: 7,
    excludedObservations: 2,
    withoutExecution: 1,
    unattributable: 0,
    durationSamples: 3,
    minSample: 5,
    usableSample: 20,
    thresholdRationale: "Five is an engineering floor.",
    ...overrides,
  });

  const shadowDoc = (overrides: Partial<ShadowStrategyDoc> = {}): ShadowStrategyDoc => ({
    strategy: "historical_outcome",
    label: "Historical outcome (success rate)",
    baseline: false,
    uses: ["earlier outcomes for that identity"],
    ignores: ["compatibility evidence, which was never stored"],
    limitation: "Only the candidate that ran produces outcome evidence.",
    minSamplePerCandidate: 5,
    ...overrides,
  });

  const shadowResult = (
    overrides: Partial<ShadowStrategyResult> = {},
  ): ShadowStrategyResult => ({
    strategy: "historical_outcome",
    status: "preliminary",
    comparisons: 2,
    declined: 2,
    top1Changed: 1,
    identicalOrder: 1,
    rankDisplacement: 2,
    pairsAgreed: 1,
    pairsDisagreed: 1,
    evidenceTies: 0,
    agreement: { numerator: 1, denominator: 2, percent: 50, level: "insufficient" },
    shadowTop1Succeeded: 1,
    shadowTop1Failed: 0,
    shadowTop1NeverRan: 0,
    baselineTop1Succeeded: 1,
    baselineTop1Failed: 0,
    reason: "Ranked 2 of 4 rankable decision(s); preliminary and anecdotal.",
    ...overrides,
  });

  const shadowCandidate = (
    overrides: Partial<ShadowCandidate> = {},
  ): ShadowCandidate => ({
    providerId: "local.a1111",
    modelId: "sdxl.safetensors",
    baselineRank: 1,
    priorDecided: 5,
    priorSuccess: { numerator: 5, denominator: 5, percent: 100, level: "preliminary" },
    priorMedianDurationMs: 900,
    evidence: "sufficient",
    ...overrides,
  });

  const shadowDecision = (
    overrides: Partial<ShadowDecision> = {},
  ): ShadowDecision => ({
    decisionId: "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60",
    decidedAtMs: 1_700_000_000_000,
    taskCategory: "text_to_image",
    recordedOutcome: "recommended",
    candidates: [
      shadowCandidate(),
      shadowCandidate({ providerId: "remote.gemini", modelId: null, baselineRank: 2 }),
    ],
    comparisons: [
      {
        strategy: "recorded_baseline",
        ranked: true,
        order: [0, 1],
        top1Changed: false,
        identicalOrder: true,
        rankDisplacement: 0,
        pairsAgreed: 1,
        pairsDisagreed: 0,
        evidenceTies: 0,
        detail: "the order the router recorded",
      },
      {
        strategy: "historical_outcome",
        ranked: true,
        order: [1, 0],
        top1Changed: true,
        identicalOrder: false,
        rankDisplacement: 2,
        pairsAgreed: 0,
        pairsDisagreed: 1,
        evidenceTies: 0,
        detail: "ordered by earlier success rate",
      },
      {
        strategy: "latency_aware",
        ranked: false,
        order: [],
        top1Changed: false,
        identicalOrder: false,
        rankDisplacement: 0,
        pairsAgreed: 0,
        pairsDisagreed: 0,
        evidenceTies: 0,
        detail: "declined: remote.gemini has no 5 duration samples yet",
      },
    ],
    selectedProviderId: "local.a1111",
    selectedModelId: "sdxl.safetensors",
    executedOutcome: "succeeded",
    ...overrides,
  });

  const shadowReport = (
    overrides: Partial<ShadowRankingReport> = {},
  ): ShadowRankingReport => ({
    schemaVersion: 1,
    generatedAtMs: 3_000,
    readOnly: true,
    liveInfluence: false,
    productionRankingChanged: false,
    strategies: [shadowDoc({ baseline: true, strategy: "recorded_baseline" })],
    status: "partial_evidence",
    statusReason: "At most 2 comparison(s) could be calculated.",
    coverage: shadowCoverage(),
    evidence: shadowEvidence(),
    results: [shadowResult()],
    sufficientForInvestigation: false,
    digest: "0123456789abcdef",
    deterministic: true,
    detailLimit: 100,
    detailOmitted: 0,
    decisions: [shadowDecision()],
    notes: [],
    ...overrides,
  });

  it("always states that production routing is unaffected", () => {
    const line = shadowScopeLine(shadowReport());
    expect(line).toContain("SHADOW ONLY");
    expect(line).toContain("READ-ONLY");
    expect(line).toContain("PRODUCTION ROUTING UNAFFECTED");
  });

  it("labels every evaluation state", () => {
    expect(shadowStatusLabel("no_evidence")).toBe("NO EVIDENCE");
    expect(shadowStatusLabel("no_rankable_decision")).toBe("NO RANKABLE DECISION");
    expect(shadowStatusLabel("insufficient_evidence")).toBe("INSUFFICIENT EVIDENCE");
    expect(shadowStatusLabel("partial_evidence")).toBe("PARTIAL EVIDENCE");
    expect(shadowStatusLabel("evaluated")).toBe("EVALUATED");
    expect(shadowStatusLabel("unexpected")).toBe("NO EVIDENCE");
    expect(shadowStrategyStatusLabel("unavailable")).toBe("UNAVAILABLE");
    expect(shadowStrategyStatusLabel("preliminary")).toBe("PRELIMINARY");
    expect(shadowStrategyLabel("latency_aware")).toBe("LATENCY AWARE");
  });

  it("states the empty state truthfully and never claims a result", () => {
    expect(shadowAvailabilityLine(shadowReport({ status: "no_evidence" }))).toBe(
      "Shadow ranking is available, but cannot yet evaluate real historical performance because eligible routing evidence is unavailable.",
    );
    expect(
      shadowAvailabilityLine(shadowReport({ status: "partial_evidence" })),
    ).toContain("evidence is insufficient.");
    expect(
      shadowAvailabilityLine(
        shadowReport({ sufficientForInvestigation: true, status: "evaluated" }),
      ),
    ).toBeNull();
  });

  it("reports the evidence scope with real counts", () => {
    expect(shadowCoverageLine(shadowCoverage())).toBe(
      "6 recorded · 4 rankable · 1 single-candidate · 1 no-candidate · 0 repeated-identity · 0 oversized",
    );
    const line = shadowEvidenceLine(shadowEvidence());
    expect(line).toContain("7 decided observations across 3 identities");
    expect(line).toContain("1 with ≥5 outcomes");
    expect(line).toContain("0 with ≥5 durations (3 samples)");
    expect(line).toContain("2 excluded");
  });

  it("documents what each strategy uses and what it cannot use", () => {
    const doc = shadowDoc();
    const uses = shadowStrategyDocLine(doc);
    expect(uses).toContain("SHADOW · needs ≥5 observations per candidate");
    expect(uses).toContain("earlier outcomes for that identity");
    expect(shadowStrategyDocLine(shadowDoc({ baseline: true }))).toContain(
      "BASELINE (reference, not a contender)",
    );
    expect(shadowStrategyLimitLine(doc)).toContain("never stored");
  });

  it("describes a comparison as a difference, never as an improvement", () => {
    const line = shadowResultLine(shadowResult());
    expect(line).toContain("HISTORICAL OUTCOME · PRELIMINARY");
    expect(line).toContain("2 comparisons");
    expect(line).toContain("1 top-1 change");
    expect(line).toContain("50% pairwise agreement (1/2)");
    expect(line).toContain("shadow top-1 ran: 1 succeeded, 0 failed, 0 never ran");
    expect(line).not.toContain("better");
    expect(line).not.toContain("improved");
  });

  it("shows a declined strategy as declined rather than as an empty order", () => {
    const decision = shadowDecision();
    const declined = decision.comparisons[2];
    const line = shadowOrderLine(decision, declined);
    expect(line).toContain("LATENCY AWARE · declined");
    expect(line).toContain("no 5 duration samples");
    expect(line).not.toContain(" > ");
  });

  it("renders the alternative order with the candidate labels", () => {
    const decision = shadowDecision();
    expect(shadowOrderLine(decision, decision.comparisons[1])).toBe(
      "HISTORICAL OUTCOME · remote.gemini · model unknown > local.a1111 · sdxl.safetensors · top-1 differs from the recorded order",
    );
    expect(shadowDecisionLine(decision)).toContain("executed succeeded");
    expect(shadowDecisionLine(decision)).toContain(
      "recorded order local.a1111 · sdxl.safetensors > remote.gemini · model unknown",
    );
  });

  it("handles a report with no decisions at all", () => {
    const empty = shadowReport({
      status: "no_evidence",
      coverage: shadowCoverage({
        decisions: 0,
        rankable: 0,
        singleCandidate: 0,
        withoutCandidates: 0,
      }),
      evidence: shadowEvidence({
        identities: 0,
        identitiesWithDecidedOutcomes: 0,
        identitiesWithEnoughOutcomes: 0,
        identitiesWithDurations: 0,
        identitiesWithEnoughDurations: 0,
        decidedObservations: 0,
        excludedObservations: 0,
        withoutExecution: 0,
        durationSamples: 0,
      }),
      results: [
        shadowResult({
          comparisons: 0,
          declined: 0,
          status: "unavailable",
          top1Changed: 0,
          rankDisplacement: 0,
          pairsAgreed: 0,
          pairsDisagreed: 0,
          evidenceTies: 0,
          agreement: { numerator: 0, denominator: 0, percent: null, level: "insufficient" },
        }),
      ],
      decisions: [],
    });
    expect(shadowCoverageLine(empty.coverage)).toBe(
      "0 recorded · 0 rankable · 0 single-candidate · 0 no-candidate · 0 repeated-identity · 0 oversized",
    );
    expect(shadowResultLine(empty.results[0])).toBe(
      "HISTORICAL OUTCOME · UNAVAILABLE · no comparison possible · 0 decisions declined",
    );
    expect(empty.decisions).toHaveLength(0);
  });
});

describe("explicit routing preferences presentation", () => {
  const entry = (
    kind: RoutingPreferenceEntry["kind"],
    target: string,
    task: RoutingPreferenceEntry["task"] = null,
  ): RoutingPreferenceEntry => ({ kind, target, task });

  it("labels every preference kind", () => {
    expect(routingPreferenceKindLabel("prefer_provider")).toBe("PREFER PROVIDER");
    expect(routingPreferenceKindLabel("avoid_provider")).toBe("AVOID PROVIDER");
    expect(routingPreferenceKindLabel("prefer_model")).toBe("PREFER MODEL");
    expect(routingPreferenceKindLabel("avoid_model")).toBe("AVOID MODEL");
    expect(routingPreferenceKindLabel("unexpected" as never)).toBe(
      "UNKNOWN PREFERENCE",
    );
  });

  it("names the scope of a saved preference", () => {
    expect(routingPreferenceScopeLabel(null)).toBe("every task");
    expect(routingPreferenceScopeLabel("text_to_image")).toBe(
      "Text to image only",
    );
    expect(routingPreferenceLine(entry("avoid_model", "flux"))).toBe(
      "AVOID MODEL · flux · every task",
    );
    expect(
      routingPreferenceLine(entry("prefer_provider", "local.a1111", "text_to_3d")),
    ).toBe("PREFER PROVIDER · local.a1111 · Text to 3D only");
  });

  it("never describes a soft preference as an exclusion", () => {
    const soft = routingPreferenceEffectLine("prefer_provider");
    expect(soft).toContain("Soft preference");
    expect(soft).not.toContain("Hard exclusion");
    expect(soft).toContain("cannot outrank better evidence");
    const hard = routingPreferenceEffectLine("avoid_model");
    expect(hard).toContain("Hard exclusion");
    expect(hard).toContain("never run as a fallback");
  });

  it("states the empty default instead of inventing preferences", () => {
    expect(routingPreferencesSummaryLine({ entries: [] })).toBe(
      "No explicit routing preferences are configured. Routing behaves exactly as it does without them.",
    );
  });

  it("counts each kind of saved preference", () => {
    const line = routingPreferencesSummaryLine({
      entries: [
        entry("prefer_provider", "local.a1111"),
        entry("prefer_provider", "cloud.gemini"),
        entry("avoid_provider", "cloud.other"),
        entry("prefer_model", "sdxl"),
        entry("avoid_model", "flux"),
      ],
    });
    expect(line).toBe(
      "5 saved preferences · 2 preferred providers · 1 excluded provider · 1 preferred model · 1 excluded model",
    );
    expect(
      routingPreferencesSummaryLine({ entries: [entry("avoid_model", "flux")] }),
    ).toBe(
      "1 saved preference · 0 preferred providers · 0 excluded providers · 0 preferred models · 1 excluded model",
    );
  });
});

describe("Phase 2A.25 evidence health presentation", () => {
  const health = (overrides: Partial<EvidenceHealth> = {}): EvidenceHealth => ({
    decisions: 0,
    complete: 0,
    incomplete: 0,
    missingScores: 0,
    noChoice: 0,
    unattributable: 0,
    notLinked: 0,
    jobDeleted: 0,
    unfinished: 0,
    outcomeUnknown: 0,
    unverifiableIdentity: 0,
    outcomeAttributable: 0,
    learningEligible: 0,
    latestDecidedAtMs: null,
    notes: [],
    ...overrides,
  });

  it("says nothing was recorded instead of showing a zero", () => {
    expect(healthSummaryLine(health())).toContain(
      "No routing decision has been recorded",
    );
  });

  it("reports complete and incomplete counts from the reported fields", () => {
    expect(healthSummaryLine(health({ decisions: 5, complete: 2, incomplete: 3 }))).toBe(
      "5 recorded decisions · 2 complete · 3 incomplete",
    );
    expect(healthSummaryLine(health({ decisions: 1, complete: 1 }))).toBe(
      "1 recorded decision · 1 complete · 0 incomplete",
    );
  });

  it("names only the exclusions that actually happened", () => {
    expect(healthExclusionLine(health({ decisions: 1, complete: 1 }))).toBeNull();
    const line = healthExclusionLine(
      health({
        decisions: 3,
        incomplete: 3,
        notLinked: 2,
        missingScores: 1,
      }),
    );
    expect(line).toContain("2 no linked job");
    expect(line).toContain("1 missing candidate scores");
    expect(line).not.toContain("job deleted");
  });

  it("keeps verified execution separate from learning eligibility", () => {
    expect(
      healthAttributionLine(health({ outcomeAttributable: 2, learningEligible: 1 })),
    ).toBe("2 with a verified execution and a decided outcome · 1 eligible for learning");
  });

  it("shows a latest decision time only when one exists", () => {
    expect(healthLatestLine(health())).toContain("No decision timestamp");
    expect(
      healthLatestLine(health({ latestDecidedAtMs: 1_700_000_000_000 })),
    ).toContain("Most recent decision");
  });
});

// ---------------------------------------------------------------------------
// Phase 2A.26 — operational learning readiness presentation
// ---------------------------------------------------------------------------

describe("learning readiness presentation", () => {
  // Test fixture only: these counts are not operational evidence.
  const health = (overrides: Partial<EvidenceHealth> = {}): EvidenceHealth => ({
    decisions: 0,
    complete: 0,
    incomplete: 0,
    missingScores: 0,
    noChoice: 0,
    unattributable: 0,
    notLinked: 0,
    jobDeleted: 0,
    unfinished: 0,
    outcomeUnknown: 0,
    unverifiableIdentity: 0,
    outcomeAttributable: 0,
    learningEligible: 0,
    latestDecidedAtMs: null,
    notes: [],
    ...overrides,
  });

  const step = (id: string, status: GuideStep["status"]): GuideStep => ({
    id,
    title: id,
    detail: "",
    status,
  });

  it("labels every backend state without implying activation", () => {
    const states: ReadinessState[] = [
      "no_project",
      "no_decisions",
      "evidence_incomplete",
      "collecting_evidence",
      "analysis_ready",
      "validation_collecting",
      "validation_blocked",
      "validation_stale",
      "approval_pending",
      "approved",
      "rejected",
    ];
    for (const state of states) {
      expect(readinessStateLabel(state)).not.toBe("Unknown state");
    }
    expect(readinessStateLabel("approval_pending")).toBe("Awaiting your decision");
    expect(readinessStateLabel("approved")).toBe("Approved (not activated)");
  });

  it("counts only done steps and never estimates a percentage", () => {
    expect(
      guideProgressLine([step("a", "done"), step("b", "next"), step("c", "pending")]),
    ).toBe("1 of 3 steps done");
    expect(guideProgressLine([])).toBe("0 of 0 steps done");
  });

  it("labels the three guide statuses plainly", () => {
    expect(stepStatusLabel("done")).toBe("Done");
    expect(stepStatusLabel("next")).toBe("Next");
    expect(stepStatusLabel("pending")).toBe("Pending");
  });

  it("turns each real exclusion into one actionable line with its count", () => {
    const lines = healthNextStepLines(
      health({ decisions: 3, incomplete: 3, notLinked: 2, unfinished: 1 }),
    );
    expect(lines).toHaveLength(2);
    expect(lines[0]).toContain("2× no linked job");
    expect(lines[0]).toContain("link each recorded choice");
    expect(lines[1]).toContain("1× job still running");
    expect(lines[1]).toContain("wait for the job to finish");
  });

  it("says nothing when every record is complete", () => {
    expect(healthNextStepLines(health({ decisions: 2, complete: 2 }))).toEqual([]);
  });

  it("states the hard limit of a capability in its own words", () => {
    const feature: LearningFeature = {
      id: "learned_weight_proposal",
      name: "Learned-weight proposal",
      purpose: "Suggest a bounded change.",
      consumes: "Evaluable decisions.",
      requirement: "20 evaluable decisions.",
      produces: "A stored proposal artifact.",
      cannot: "apply, promote or activate a weight.",
      readOnly: false,
      affectsProduction: "none",
    };
    const line = featureCannotLine(feature);
    expect(line).toContain("Cannot: apply, promote or activate a weight.");
    expect(line).toContain("Production: none.");
  });
});

// ---------------------------------------------------------------------------
// Phase 2A.27 — record inspection presentation
// ---------------------------------------------------------------------------

describe("evidence record inspection presentation", () => {
  // Test fixture only: these counts are not operational evidence.
  const report = (
    overrides: Partial<EvidenceInspectionReport> = {},
  ): EvidenceInspectionReport => ({
    readOnly: true,
    generatedAtMs: 1_700_000_000_000,
    bucket: null,
    bucketLabel: null,
    decisionsScanned: 0,
    scanLimit: 2000,
    scanTruncated: false,
    healthReconciled: true,
    bucketTotal: 0,
    returned: 0,
    offset: 0,
    limit: 10,
    pageTruncated: false,
    counts: {
      decisions: 0,
      complete: 0,
      missingScores: 0,
      noChoice: 0,
      unattributable: 0,
      notLinked: 0,
      jobDeleted: 0,
      unfinished: 0,
      outcomeUnknown: 0,
      unverifiableIdentity: 0,
    },
    records: [],
    notes: [],
    ...overrides,
  });

  it("labels every backend bucket", () => {
    const buckets: EvidenceBucket[] = [
      "complete",
      "missing_scores",
      "no_choice",
      "unattributable",
      "not_linked",
      "job_deleted",
      "unfinished",
      "outcome_unknown",
      "unverifiable_identity",
    ];
    for (const bucket of buckets) {
      expect(evidenceBucketLabel(bucket)).not.toBe("Unknown bucket");
    }
    expect(evidenceBucketLabel("job_deleted")).toBe("Linked job deleted");
  });

  it("shortens identifiers without changing short ones", () => {
    expect(shortDecisionId("0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e60")).toBe("0192f1c9…");
    expect(shortDecisionId("short")).toBe("short");
    expect(shortJobId("job-1234567890123")).toBe("job-12345678…");
  });

  it("states the scanned population and reconciliation honestly", () => {
    expect(inspectionScanLine(report({ decisionsScanned: 1 }))).toBe(
      "1 decision scanned · counts reconcile with Evidence Health.",
    );
    expect(inspectionScanLine(report({ decisionsScanned: 3 }))).toContain(
      "3 decisions scanned",
    );
    const truncated = inspectionScanLine(
      report({ decisionsScanned: 2000, scanTruncated: true, healthReconciled: false }),
    );
    expect(truncated).toContain("newest 2000");
    expect(truncated).toContain("do not reconcile");
  });

  it("reports empty, partial and complete pages from real counts", () => {
    expect(inspectionPageLine(report())).toBe("No record in this bucket.");
    const partial = report({
      bucketTotal: 12,
      returned: 10,
      pageTruncated: true,
      records: Array.from({ length: 10 }, (_, index) => ({
        decisionId: `d-${index}`,
      })) as EvidenceInspectionReport["records"],
    });
    expect(inspectionPageLine(partial)).toBe("Showing 10 of 12 records · more exist.");
    const complete = report({
      bucketTotal: 1,
      returned: 1,
      records: [{ decisionId: "d-1" }] as EvidenceInspectionReport["records"],
    });
    expect(inspectionPageLine(complete)).toBe("Showing 1 of 1 record.");
  });

  it("keeps completeness, learning eligibility and attribution separate", () => {
    expect(
      recordEligibilityLabel({
        complete: true,
        learningEligible: true,
        outcomeAttributable: true,
      }),
    ).toBe("Complete · learning-eligible · verified execution and decided outcome");
    expect(
      recordEligibilityLabel({
        complete: true,
        learningEligible: false,
        outcomeAttributable: true,
      }),
    ).toBe("Complete · not learning-eligible · verified execution and decided outcome");
    expect(
      recordEligibilityLabel({
        complete: false,
        learningEligible: false,
        outcomeAttributable: false,
      }),
    ).toBe("Incomplete · not learning-eligible · execution not attributable");
  });

  it("names only the read-only analyses the backend listed", () => {
    expect(recordAnalysisLine({ analyses: [] })).toBe(
      "No read-only analysis can use this record.",
    );
    expect(
      recordAnalysisLine({ analyses: ["Offline replay", "Learning observation"] }),
    ).toBe("Read-only feeds: Offline replay · Learning observation.");
  });
});

describe("job candidate attribution presentation", () => {
  // Test fixture only.
  const candidate = (overrides: Partial<AttributionJobCandidate> = {}): AttributionJobCandidate => ({
    jobId: "job-1234567890123",
    jobType: "image.generate",
    status: "completed",
    createdAtMs: 1_700_000_000_000,
    providerId: "local.a1111",
    modelId: "sdxl.safetensors",
    terminal: true,
    linkable: true,
    reason: null,
    ...overrides,
  });

  it("shows the real job identity and lifecycle without inventing values", () => {
    expect(jobCandidateSummary(candidate())).toBe(
      "image.generate · completed · local.a1111/sdxl.safetensors · terminal",
    );
    expect(jobCandidateSummary(candidate({ providerId: null, modelId: null }))).toContain(
      "no provider/model unknown",
    );
    expect(jobCandidateSummary(candidate({ terminal: false }))).toContain("not terminal");
  });

  it("states the backend's linkability verdict and its reason", () => {
    expect(jobCandidateVerdict(candidate())).toContain("Linkable:");
    expect(
      jobCandidateVerdict(
        candidate({ linkable: false, reason: "job ran on cloud, not the selected provider" }),
      ),
    ).toBe("Not linkable: job ran on cloud, not the selected provider");
    expect(
      jobCandidateVerdict(candidate({ linkable: false, reason: null })),
    ).toBe("Not linkable: no reason was reported.");
  });
});

describe("evidence integrity presentation", () => {
  const check = (overrides: Partial<IntegrityCheck> = {}): IntegrityCheck => ({
    id: "candidate_membership",
    label: "Chosen identity is one of the candidates",
    status: "clean",
    examined: 3,
    contradictions: 0,
    unverified: 0,
    detail: "Membership is checked against the stored candidate snapshot.",
    ...overrides,
  });

  const report = (overrides: Partial<EvidenceIntegrityReport> = {}): EvidenceIntegrityReport => ({
    readOnly: true,
    generatedAtMs: 1_700_000_000_000,
    decisionsScanned: 3,
    scanLimit: 2000,
    scanTruncated: false,
    checksPerformed: 1,
    contradictoryRecords: 0,
    unverifiedRecords: 1,
    checks: [check()],
    findings: [],
    findingsTruncated: false,
    notes: ["This audit is read-only."],
    ...overrides,
  });

  it("never turns a skipped check into a clean state", () => {
    expect(integrityStatusLabel("not_checked")).toContain("Not checked");
    expect(integrityStatusLabel("clean")).toContain("No contradiction");
    expect(integrityStatusLabel("issues")).toBe("Contradiction found");
    expect(integrityStatusLabel("unverified")).toContain("unverified");
  });

  it("states the real scope and never implies the whole history when truncated", () => {
    expect(integrityScopeLine(report())).toBe(
      "3 decisions audited · whole stored history · 1 of 1 checks examined a record",
    );
    const truncated = integrityScopeLine(report({ scanTruncated: true, decisionsScanned: 2000 }));
    expect(truncated).toContain("older records were not audited");
    expect(truncated).not.toContain("whole stored history");
  });

  it("reports examined, contradictory and unverified counts without a percentage", () => {
    expect(integrityOutcomeLine(report())).toBe("0 records with contradictions · 1 with unverified facts");
    expect(integrityOutcomeLine(report())).not.toContain("%");
    expect(integrityCheckLine(check({ contradictions: 1, unverified: 2 }))).toBe(
      "3 examined · 1 contradictory · 2 unverified",
    );
  });

  it("names the decision and the next action for a finding", () => {
    expect(
      integrityFindingLine({
        decisionId: "00000000-0000-0000-0000-000000000001",
        kind: "choice_outside_candidates",
        severity: "contradiction",
        detail: "chosen provider is not in the candidate list",
        action: "Do not link a job.",
      }),
    ).toBe(
      "Decision 00000000-0000-0000-0000-000000000001 · chosen provider is not in the candidate list · Next: Do not link a job.",
    );
    expect(
      integrityFindingLine({
        decisionId: null,
        kind: "duplicate_job_attribution",
        severity: "contradiction",
        detail: "job is referenced twice",
        action: "Inspect directly.",
      }),
    ).toContain("Whole history ·");
  });
});
