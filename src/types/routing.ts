/** Phase 2A.13 — Smart Brain routing payloads (decision only, nothing runs). */

export type RoutingTaskCategory =
  | "chat"
  | "coding"
  | "text_to_image"
  | "image_to_image"
  | "text_to_video"
  | "image_to_video"
  | "text_to_3d"
  | "image_to_3d"
  | "mesh_processing"
  | "prompt_generation";

export type RoutingOutcome =
  | "recommended"
  | "multiple_suitable_candidates"
  | "needs_user_choice"
  | "needs_more_information"
  | "needs_review"
  | "no_compatible_provider"
  | "resource_blocked"
  | "unsupported_task";

export type RoutingConfidence = "high" | "medium" | "low" | "unknown";

export type ClassificationConfidence = "explicit" | "inferred" | "ambiguous" | "missing";

export type CandidateEligibility = "eligible" | "blocked";

export interface RouteClassification {
  category: RoutingTaskCategory | null;
  supported: boolean;
  confidence: ClassificationConfidence;
  evidence: string[];
  alternatives: RoutingTaskCategory[];
  missingInformation: string[];
  needsClarification: boolean;
}

export interface CandidateScore {
  compatibility: number;
  availability: number;
  admission: number;
  preference: number;
  total: number;
}

export interface CandidateBlocker {
  kind: string;
  detail: string;
}

export interface RouteCandidate {
  providerId: string;
  providerLabel: string;
  modelId: string | null;
  registryId: string | null;
  capability: string | null;
  capabilityStatus: string | null;
  eligibility: CandidateEligibility;
  admission: string | null;
  availability: string | null;
  remote: boolean;
  score: CandidateScore | null;
  confidence: RoutingConfidence;
  rank: number | null;
  advantages: string[];
  limitations: string[];
  missingEvidence: string[];
  blockers: CandidateBlocker[];
}

export interface RouteRequirements {
  quality?: "higher" | "balanced" | "lower";
  speed?: "higher" | "balanced" | "lower";
  cost?: "higher" | "balanced" | "lower";
  privacy?: "local_only" | "cloud_allowed";
  allowCloud?: boolean;
  requiredModelFeatures?: string[];
  preferredProvider?: string;
  preferredModel?: string;
}

export interface RouteEvidenceFreshness {
  snapshotAgeMs: number;
  snapshotStale: boolean;
  snapshotAvailable: boolean;
  modelsDiscovered: boolean;
  decidedAtMs: number;
}

export interface RouteRecommendation {
  schemaVersion: number;
  /** Set when the backend persisted this decision as evidence. */
  decisionId?: string;
  classification: RouteClassification;
  requirements: RouteRequirements;
  outcome: RoutingOutcome;
  recommended: RouteCandidate | null;
  alternatives: RouteCandidate[];
  blocked: RouteCandidate[];
  reasons: string[];
  tradeOffs: string[];
  unknowns: string[];
  confidence: RoutingConfidence;
  evidence: RouteEvidenceFreshness;
  advisory: string;
}

export interface RouteIntent {
  category?: RoutingTaskCategory;
  description?: string;
  inputHasImage?: boolean;
  inputHasVideo?: boolean;
}

/** Phase 2A.14 — recorded routing decision evidence (read-only history). */

export type RoutingSelection = "none" | "recommended" | "alternative" | "dismissed";

export type OutputEvaluation = "unreviewed" | "accepted" | "rejected" | "unknown";

export type RecordedJobOutcome =
  | "queued"
  | "running"
  | "succeeded"
  | "failed"
  | "cancelled"
  | "unknown";

export interface RoutingIdentity {
  providerId: string;
  modelId: string | null;
}

export interface DecisionSummary {
  candidates: RoutingIdentity[];
  blockedCount: number;
  reasons: string[];
  unknowns: string[];
  snapshotAgeMs: number;
  snapshotStale: boolean;
  snapshotAvailable: boolean;
  modelsDiscovered: boolean;
}

export interface RoutingDecision {
  decisionId: string;
  schemaVersion: number;
  decidedAtMs: number;
  taskCategory: RoutingTaskCategory | string;
  outcome: RoutingOutcome | string;
  confidence: RoutingConfidence | string;
  recommended: RoutingIdentity | null;
  selected: RoutingIdentity | null;
  selection: RoutingSelection;
  jobId: string | null;
  jobStatus: string | null;
  jobOutcome: RecordedJobOutcome;
  outputEvaluation: OutputEvaluation;
  rating: number | null;
  feedbackNote: string | null;
  updatedAtMs: number;
  summary: DecisionSummary;
}

export type EvidenceLevel = "insufficient" | "preliminary" | "usable";

export interface Ratio {
  numerator: number;
  denominator: number;
  percent: number | null;
  level: EvidenceLevel;
}

export interface SelectionCounts {
  none: number;
  recommended: number;
  alternative: number;
  dismissed: number;
}

export interface OutcomeCounts {
  queuedOrRunning: number;
  succeeded: number;
  failed: number;
  cancelled: number;
  unknown: number;
}

export interface OutputCounts {
  /** Judgements that can no longer be attached to a real, successful output. */
  invalid: number;
  unreviewed: number;
  accepted: number;
  rejected: number;
  unknown: number;
}

export interface TaskQuality {
  taskCategory: string;
  decisions: number;
  selection: SelectionCounts;
  linkedJobs: number;
  outcomes: OutcomeCounts;
  acceptance: Ratio;
  jobSuccess: Ratio;
}

export interface ProviderQuality {
  providerId: string;
  linkedJobs: number;
  unknownModelIdentities: number;
  outcomes: OutcomeCounts;
  jobSuccess: Ratio;
  retry: Ratio;
}

/** Phase 2A.15 — how much of the recorded evidence is verified. Read-only. */
export type CoverageStatus = "unavailable" | "insufficient_data" | "complete" | "low" | "partial";

export interface IdentityCoverage {
  verified: number;
  unknown: number;
  unverifiable: number;
  invalid: number;
  notRecorded: number;
  ratio: Ratio;
  status: CoverageStatus;
}

export interface CorrelationCoverage {
  linkedVerified: number;
  unlinked: number;
  deletedJob: number;
  unverifiable: number;
  notApplicable: number;
  ratio: Ratio;
  status: CoverageStatus;
}

export interface OutcomeCoverage {
  succeeded: number;
  failed: number;
  cancelled: number;
  unknown: number;
  nonTerminal: number;
  deletedJob: number;
  ratio: Ratio;
  status: CoverageStatus;
}

export interface DurationCoverage {
  valid: number;
  missing: number;
  invalid: number;
  pending: number;
  deletedJob: number;
  ratio: Ratio;
  status: CoverageStatus;
}

export interface OutputCoverage {
  reviewed: number;
  accepted: number;
  rejected: number;
  declaredUnknown: number;
  unreviewed: number;
  invalid: number;
  noReviewableOutput: number;
  ratio: Ratio;
  status: CoverageStatus;
}

export interface ModelCoverage {
  /** `null` is the genuine unknown model bucket, never a placeholder id. */
  modelId: string | null;
  decisions: number;
  linkedJobs: number;
  succeededJobs: number;
  unverified: number;
}

export interface ProviderCoverage {
  providerId: string;
  decisions: number;
  verifiedModelIdentities: number;
  unknownModelIdentities: number;
  unverifiedModelIdentities: number;
  models: ModelCoverage[];
}

export interface TaskCoverage {
  taskCategory: string;
  decisions: number;
  providerVerified: number;
  providerNotRecorded: number;
  providerUnverified: number;
  providerRatio: Ratio;
  providerStatus: CoverageStatus;
  providers: ProviderCoverage[];
}

export interface EvidenceCoverage {
  decisions: number;
  provider: IdentityCoverage;
  model: IdentityCoverage;
  correlation: CorrelationCoverage;
  outcomes: OutcomeCoverage;
  duration: DurationCoverage;
  outputs: OutputCoverage;
  jobsWithoutDecision: number;
  byTask: TaskCoverage[];
  notes: string[];
}

// Phase 2A.25 — one reconciled view of whether the recorded decisions can
// support learning at all. Every decision lands in exactly one bucket.
export interface EvidenceHealth {
  decisions: number;
  complete: number;
  incomplete: number;
  missingScores: number;
  noChoice: number;
  unattributable: number;
  notLinked: number;
  jobDeleted: number;
  unfinished: number;
  outcomeUnknown: number;
  unverifiableIdentity: number;
  outcomeAttributable: number;
  learningEligible: number;
  latestDecidedAtMs: number | null;
  notes: string[];
}

/** A real, unlinked job that may honestly be attributed to one decision. */
export interface LinkableJob {
  jobId: string;
  jobType: string;
  status: string;
  createdAtMs: number;
  providerId: string | null;
  modelId: string | null;
  attemptCount: number;
  terminal: boolean;
}

export interface RoutingQualityReport {
  generatedAtMs: number;
  decisions: number;
  selection: SelectionCounts;
  linkedJobs: number;
  outcomes: OutcomeCounts;
  outputs: OutputCounts;
  unknownModelIdentities: number;
  recommendationAcceptance: Ratio;
  jobSuccess: Ratio;
  retry: Ratio;
  outputAcceptance: Ratio;
  averageDurationMs: number | null;
  durationSamples: number;
  coverage: EvidenceCoverage;
  /** Phase 2A.25 — complete/incomplete evidence counts and exclusion reasons. */
  health: EvidenceHealth;
  /** Phase 2A.16 — measured latency, from stored job timestamps only. */
  latency: LatencyReport;
  /** Phase 2A.17 — reconciled retry and attempt evidence. */
  retries: RetryReport;
  /** Phase 2A.18 — cost evidence: actual cost unavailable without a source. */
  cost: CostReport;
  /** Phase 2A.19 — confidence calibration: ordinal reliability, not probability. */
  calibration: CalibrationReport;
  /** Phase 2A.20 — offline replay: read-only, historical, no live execution. */
  replay: ReplayReport;
  /** Phase 2A.21 — shadow ranking: alternative orders, production unaffected. */
  shadowRanking: ShadowRankingReport;
  byTask: TaskQuality[];
  byProvider: ProviderQuality[];
  notes: string[];
}
/** One measured interval's distribution. Present only at the sample policy. */
export interface LatencyDistribution {
  samples: number;
  minimumMs: number;
  medianMs: number;
  p75Ms: number;
  p90Ms: number;
  maximumMs: number;
  meanMs: number;
  method: string;
}

/**
 * Valid samples, and every reason a job did not produce one. A metric with
 * no samples is not a zero: it is an absence, and the counts say why.
 */
export interface LatencyMetric {
  samples: number;
  pending: number;
  missing: number;
  invalid: number;
  unmeasurable: number;
  distribution: LatencyDistribution | null;
  status: EvidenceLevel;
}

/** A task, provider or model slice. `model: null` is the honest unknown. */
export interface LatencyStratum {
  task: string;
  provider: string | null;
  model: string | null;
  jobs: number;
  queue: LatencyMetric;
  execution: LatencyMetric;
  endToEnd: LatencyMetric;
}

/** Stage timing is reported unavailable when no boundary is authoritative. */
export interface StageEvidence {
  available: boolean;
  stages: string[];
  reason: string;
}

export interface LatencyReport {
  schemaVersion: number;
  jobs: number;
  queue: LatencyMetric;
  execution: LatencyMetric;
  endToEnd: LatencyMetric;
  stages: StageEvidence;
  byTask: LatencyStratum[];
  byProvider: LatencyStratum[];
  byModel: LatencyStratum[];
  notes: string[];
}
export interface FirstAttemptCounts {
  completed: number;
  failed: number;
  cancelled: number;
  running: number;
  waitingForQuota: number;
  unverified: number;
  contradictory: number;
}

export interface RetryCounts {
  jobsWithRetries: number;
  retries: number;
  jobsWithMultipleRetries: number;
  requeueEvents: number;
  parkRequeues: number;
  unverifiedRequeues: number;
  completedAfterRetry: number;
  failedAfterRetry: number;
  cancelledAfterRetry: number;
}

export interface AttemptCounts {
  observed: number;
  open: number;
  closed: number;
  claimEvents: number;
  failedEvents: number;
  completedEvents: number;
  cancelledEvents: number;
  missingTerminalEvidence: number;
  duplicateEvents: number;
  outOfOrderEvents: number;
}

export interface FailureCounts {
  failedJobs: number;
  retryable: number;
  nonRetryable: number;
  unclassified: number;
  retryAvailable: number;
  exhausted: number;
  exhaustedShare: Ratio;
}

export interface QuotaCounts {
  parks: number;
  parkedJobs: number;
  parkedThenCompleted: number;
  parkedThenFailed: number;
  parkedStillWaiting: number;
}

export interface RetryWait {
  samples: number;
  invalid: number;
  unverified: number;
  distribution: LatencyDistribution | null;
  status: EvidenceLevel;
}

export interface RetryIntegrity {
  jobsWithoutEvents: number;
  legacyJobs: number;
  missingHistoryJobs: number;
  contradictoryJobs: number;
  duplicateEvents: number;
  outOfOrderEvents: number;
  unverifiedRequeues: number;
}

export interface RetryStratum {
  task: string;
  provider: string | null;
  model: string | null;
  jobs: number;
  eligible: number;
  retried: number;
  retryRate: Ratio;
  firstAttemptCompleted: number;
  exhausted: number;
}

export interface RetryReport {
  schemaVersion: number;
  jobs: number;
  eligible: number;
  neverStarted: number;
  firstAttempt: FirstAttemptCounts;
  retries: RetryCounts;
  retryRate: Ratio;
  firstAttemptCompletion: Ratio;
  attempts: AttemptCounts;
  failures: FailureCounts;
  quota: QuotaCounts;
  retryWait: RetryWait;
  integrity: RetryIntegrity;
  byTask: RetryStratum[];
  byProvider: RetryStratum[];
  byModel: RetryStratum[];
  notes: string[];
}

/** Phase 2A.18 — what a candidate financial source actually is. */
export type CostSourceClass =
  | "provider_reported"
  | "stored_amount"
  | "public_price_list"
  | "app_estimate"
  | "token_count"
  | "free_text"
  | "absent";

export interface CostSourceAudit {
  name: string;
  location: string;
  classification: CostSourceClass;
  available: boolean;
  attributable: boolean;
  usableForActualCost: boolean;
  reason: string;
}

export type CostBucket =
  | "verified"
  | "estimated"
  | "pending"
  | "missing"
  | "unknown"
  | "invalid"
  | "conflicting"
  | "unattributable"
  | "legacy";

export interface CostBucketCount {
  bucket: CostBucket;
  jobs: number;
}

export interface CostPopulation {
  jobs: number;
  completed: number;
  failed: number;
  cancelled: number;
  open: number;
  withVerifiedCost: number;
  estimated: number;
  pending: number;
  missing: number;
  unknown: number;
  invalid: number;
  conflicting: number;
  unattributable: number;
  legacy: number;
  records: number;
  buckets: CostBucketCount[];
}

export type CostCoverageState =
  | "no_source"
  | "no_jobs"
  | "insufficient_data"
  | "complete"
  | "low"
  | "partial";

export interface CostCoverage {
  covered: number;
  denominator: number;
  ratio: Ratio;
  state: CostCoverageState;
  missing: number;
  unknown: number;
  invalid: number;
  conflicting: number;
  unattributable: number;
  legacy: number;
  pending: number;
  estimated: number;
  denominatorDefinition: string;
}

/** Verified actual cost for one currency. Currencies are never combined. */
export interface CurrencyTotal {
  currency: string;
  records: number;
  jobs: number;
  total: string | null;
  scale: number;
  overflowed: boolean;
  sources: string[];
}

export interface CurrencyDistribution {
  currency: string;
  samples: number;
  minimum: string;
  median: string;
  maximum: string;
  mean: string;
  method: string;
}

export interface CompletedJobCost {
  currency: string;
  completedJobs: number;
  coveredCompletedJobs: number;
  total: string | null;
  perCompletedJob: string | null;
  status: EvidenceLevel;
  denominatorDefinition: string;
}

export interface CostStratum {
  task: string;
  provider: string | null;
  model: string | null;
  jobs: number;
  covered: number;
  coverage: Ratio;
  totals: CurrencyTotal[];
}

export type CostOutcome = "completed" | "failed" | "cancelled" | "open";

export interface OutcomeCost {
  outcome: CostOutcome;
  jobs: number;
  covered: number;
  coverage: Ratio;
  totals: CurrencyTotal[];
}

export interface CostIntegrity {
  records: number;
  duplicates: number;
  conflictingRecords: number;
  conflictingJobs: number;
  invalidAmounts: number;
  negativeAmounts: number;
  missingCurrency: number;
  unknownCurrency: number;
  missingJobAttribution: number;
  deletedJob: number;
  providerAttributionUncertain: number;
  modelAttributionUncertain: number;
  pendingRecords: number;
  estimatedRecords: number;
  legacyRecords: number;
  unknownSourceRecords: number;
  zeroAmountRecords: number;
  overflowedGroups: number;
}

export interface CostReport {
  schemaVersion: number;
  queries: number;
  sourceAvailable: boolean;
  sources: CostSourceAudit[];
  population: CostPopulation;
  coverage: CostCoverage;
  actual: CurrencyTotal[];
  estimated: CurrencyTotal[];
  distribution: CurrencyDistribution[];
  perCompletedJob: CompletedJobCost[];
  byTask: CostStratum[];
  byProvider: CostStratum[];
  byModel: CostStratum[];
  byOutcome: OutcomeCost[];
  integrity: CostIntegrity;
  futureRequirements: string[];
  notes: string[];
}

/**
 * Phase 2A.19 — confidence calibration evidence.
 *
 * The Brain's confidence is an ordinal label (`high`/`medium`/`low`/`unknown`),
 * not a probability. The report measures each label's observed reliability and
 * whether the labels separate outcomes; `numericBins`, `expectedCalibrationError`
 * and `brierScore` are reported unavailable rather than computed over an
 * invented numeric mapping.
 */
export type ConfidenceScale = "ordinal" | "missing";

export interface MetricAvailability {
  available: boolean;
  reason: string;
}

export interface CalibrationSemantics {
  scale: ConfidenceScale;
  probabilistic: boolean;
  declaredLabels: string[];
  storedAs: string;
  derivedFrom: string;
  comparableAcrossTasks: boolean;
  comparableAcrossProviders: boolean;
  numericBins: MetricAvailability;
  expectedCalibrationError: MetricAvailability;
  brierScore: MetricAvailability;
  reason: string;
}

export type OrdinalLevel = "high" | "medium" | "low" | "unknown";

export type CalibrationStatus =
  | "unavailable"
  | "insufficient_data"
  | "tentative"
  | "measured";

export interface LevelCalibration {
  level: OrdinalLevel;
  declaredRank: number;
  ranked: boolean;
  decisions: number;
  eligible: number;
  succeeded: number;
  failed: number;
  cancelled: number;
  nonTerminal: number;
  deletedJob: number;
  unlinked: number;
  unknownOutcome: number;
  success: Ratio;
  status: CalibrationStatus;
  observedRank: number | null;
  rankGap: number | null;
}

export type PairVerdict = "supports" | "contradicts" | "no_separation" | "inconclusive";

export interface PairComparison {
  higher: OrdinalLevel;
  lower: OrdinalLevel;
  higherSuccess: Ratio;
  lowerSuccess: Ratio;
  verdict: PairVerdict;
}

export type OrderingVerdict =
  | "unavailable"
  | "insufficient_data"
  | "consistent"
  | "partially_consistent"
  | "not_discriminating"
  | "contradicted";

export interface OrderingAssessment {
  verdict: OrderingVerdict;
  pairs: PairComparison[];
  reason: string;
}

export interface CalibrationCoverage {
  decisions: number;
  recognizedConfidence: number;
  invalidConfidence: number;
  unlinked: number;
  deletedJob: number;
  nonTerminal: number;
  unknownOutcome: number;
  cancelled: number;
  eligible: number;
  succeeded: number;
  failed: number;
}

export interface StratumCalibration {
  label: string;
  decisions: number;
  eligible: number;
  success: Ratio;
  levels: LevelCalibration[];
}

export interface CalibrationReport {
  schemaVersion: number;
  generatedAtMs: number;
  semantics: CalibrationSemantics;
  coverage: CalibrationCoverage;
  levels: LevelCalibration[];
  ordering: OrderingAssessment;
  byTask: StratumCalibration[];
  byProvider: StratumCalibration[];
  notes: string[];
}

/**
 * Phase 2A.20 — offline replay of recorded routing decisions.
 *
 * Replay re-evaluates each stored decision against the evidence stored with it.
 * It does not re-run the router: the requirements, provider facts, model
 * evidence, admission verdicts and candidate scores behind a decision were
 * never persisted, so `route_rederivation` is reported unavailable rather than
 * faked. A recommendation is therefore always "partially replayable" — its
 * conclusion is checked, its ranking is not.
 *
 * Missing evidence is never a failure and a missing outcome is never a replay
 * error: both are counted apart from succeeded and failed.
 */
export type ReplayModeId =
  | "recorded_decision_audit"
  | "outcome_reconciliation"
  | "determinism"
  | "evidence_completeness"
  | "run_comparison"
  | "route_rederivation";

export interface ReplayMode {
  mode: ReplayModeId;
  performed: boolean;
  reason: string;
}

export type ReplayIntegrity =
  | "replayable"
  | "partially_replayable"
  | "not_replayable"
  | "invalid_evidence";

export type ReplayCheckVerdict =
  | "holds"
  | "violated"
  | "missing"
  | "invalid"
  | "unverifiable"
  | "not_applicable";

export type ReplayCheckId =
  | "schema_version_supported"
  | "recorded_outcome_recognized"
  | "recorded_confidence_recognized"
  | "task_category_consistency"
  | "recommendation_presence"
  | "candidate_snapshot_presence"
  | "recommended_identity_matches_snapshot"
  | "confidence_matches_outcome"
  | "user_choice_confidence_low"
  | "blocked_candidate_evidence"
  | "reasons_recorded"
  | "selection_attribution"
  | "ranking_reproducible";

export interface ReplayCheck {
  check: ReplayCheckId;
  verdict: ReplayCheckVerdict;
  detail: string;
}

export type ReplayOutcomeState =
  | "succeeded"
  | "failed"
  | "cancelled"
  | "pending"
  | "unlinked"
  | "deleted"
  | "unknown";

export interface ReplayedDecision {
  decisionId: string;
  decidedAtMs: number;
  taskCategory: string;
  recordedOutcome: string;
  recordedConfidence: string;
  integrity: ReplayIntegrity;
  outcomeState: ReplayOutcomeState;
  attemptCount: number | null;
  retried: boolean;
  checks: ReplayCheck[];
  findings: string[];
}

export interface ReplayCoverage {
  decisions: number;
  replayable: number;
  partiallyReplayable: number;
  notReplayable: number;
  invalidEvidence: number;
}

export interface ReplayCheckCounts {
  held: number;
  violated: number;
  missing: number;
  invalid: number;
  unverifiable: number;
  notApplicable: number;
}

export interface ReplayOutcomes {
  succeeded: number;
  failed: number;
  cancelled: number;
  pending: number;
  unlinked: number;
  deleted: number;
  unknown: number;
}

export interface ReplayReport {
  schemaVersion: number;
  generatedAtMs: number;
  readOnly: boolean;
  liveInfluence: boolean;
  modes: ReplayMode[];
  coverage: ReplayCoverage;
  checks: ReplayCheckCounts;
  outcomes: ReplayOutcomes;
  digest: string;
  deterministic: boolean;
  detailLimit: number;
  detailOmitted: number;
  decisions: ReplayedDecision[];
  notes: string[];
}

/**
 * Phase 2A.21 — shadow ranking.
 *
 * The baseline is the candidate order the router recorded; candidate scores were
 * never stored, so orders are compared and no score or margin is claimed. The
 * two shadow strategies re-order the same candidate set using only evidence
 * recorded before each decision. Missing history is never a zero rate: a
 * strategy that needs it declines and says which candidate it lacked.
 *
 * Nothing here can change production ranking, and no strategy is ever declared
 * the winner.
 */
export type ShadowStrategyId =
  | "recorded_baseline"
  | "historical_outcome"
  | "latency_aware";

export interface ShadowStrategyDoc {
  strategy: ShadowStrategyId;
  label: string;
  baseline: boolean;
  uses: string[];
  ignores: string[];
  limitation: string;
  minSamplePerCandidate: number;
}

export type ShadowStatus =
  | "no_evidence"
  | "no_rankable_decision"
  | "insufficient_evidence"
  | "partial_evidence"
  | "evaluated";

export type ShadowStrategyStatus = "unavailable" | "preliminary" | "evaluated";

export type ShadowCandidateEvidence = "sufficient" | "insufficient" | "none";

export interface ShadowCandidate {
  providerId: string;
  modelId: string | null;
  baselineRank: number;
  priorDecided: number;
  priorSuccess: Ratio | null;
  priorMedianDurationMs: number | null;
  evidence: ShadowCandidateEvidence;
}

export interface ShadowStrategyComparison {
  strategy: ShadowStrategyId;
  ranked: boolean;
  /** Indices into the decision's `candidates`, best first. */
  order: number[];
  top1Changed: boolean;
  identicalOrder: boolean;
  rankDisplacement: number;
  pairsAgreed: number;
  pairsDisagreed: number;
  evidenceTies: number;
  detail: string;
}

export interface ShadowDecision {
  decisionId: string;
  decidedAtMs: number;
  taskCategory: string;
  recordedOutcome: string;
  candidates: ShadowCandidate[];
  comparisons: ShadowStrategyComparison[];
  selectedProviderId: string | null;
  selectedModelId: string | null;
  executedOutcome: ReplayOutcomeState;
}

export interface ShadowStrategyResult {
  strategy: ShadowStrategyId;
  status: ShadowStrategyStatus;
  comparisons: number;
  declined: number;
  top1Changed: number;
  identicalOrder: number;
  rankDisplacement: number;
  pairsAgreed: number;
  pairsDisagreed: number;
  evidenceTies: number;
  agreement: Ratio;
  shadowTop1Succeeded: number;
  shadowTop1Failed: number;
  shadowTop1NeverRan: number;
  baselineTop1Succeeded: number;
  baselineTop1Failed: number;
  reason: string;
}

export interface ShadowCoverage {
  decisions: number;
  rankable: number;
  singleCandidate: number;
  withoutCandidates: number;
  duplicateIdentity: number;
  oversized: number;
}

export interface ShadowEvidence {
  identities: number;
  identitiesWithDecidedOutcomes: number;
  identitiesWithEnoughOutcomes: number;
  identitiesWithDurations: number;
  identitiesWithEnoughDurations: number;
  decidedObservations: number;
  excludedObservations: number;
  withoutExecution: number;
  unattributable: number;
  durationSamples: number;
  minSample: number;
  usableSample: number;
  thresholdRationale: string;
}

export interface ShadowRankingReport {
  schemaVersion: number;
  generatedAtMs: number;
  readOnly: boolean;
  liveInfluence: boolean;
  productionRankingChanged: boolean;
  strategies: ShadowStrategyDoc[];
  status: ShadowStatus;
  statusReason: string;
  coverage: ShadowCoverage;
  evidence: ShadowEvidence;
  results: ShadowStrategyResult[];
  sufficientForInvestigation: boolean;
  digest: string;
  deterministic: boolean;
  detailLimit: number;
  detailOmitted: number;
  decisions: ShadowDecision[];
  notes: string[];
}

// ---------------------------------------------------------------------------
// Phase 2A.22 — explicit user routing preferences
// ---------------------------------------------------------------------------

/**
 * The four things a user can state. `prefer_*` is a soft preference (it can
 * only break a tie between already-eligible candidates); `avoid_*` is a hard
 * exclusion the router honours.
 */
export type RoutingPreferenceKind =
  | "prefer_provider"
  | "avoid_provider"
  | "prefer_model"
  | "avoid_model";

/** One user statement. `task: null` means "for every task". */
export interface RoutingPreferenceEntry {
  kind: RoutingPreferenceKind;
  target: string;
  task: RoutingTaskCategory | null;
}

/**
 * The whole saved configuration (Rust `RoutingPreferences`). An empty entry
 * list is the default and means the feature changes nothing.
 */
export interface RoutingPreferences {
  entries: RoutingPreferenceEntry[];
}

// ---------------------------------------------------------------------------
// Phase 2A.23 — learned weight proposals
// ---------------------------------------------------------------------------

/** The three evidence channels a proposal may touch. `preference` is the user's
 * own statement and is never proposable. */
export type WeightDimension = "compatibility" | "availability" | "admission";

/** Exactly the production score vector the router uses. */
export interface RankingWeights {
  compatibility: number;
  availability: number;
  admission: number;
  preference: number;
}

export interface WeightChange {
  dimension: WeightDimension;
  from: number;
  to: number;
  delta: number;
}

export type EvidenceStatus = "no_evidence" | "insufficient_evidence" | "ready";

/** What the stored routing records actually contain. Every scanned decision
 * lands in exactly one bucket. */
export interface EvidenceScan {
  decisionsScanned: number;
  withoutScores: number;
  singleCandidate: number;
  withoutExecution: number;
  unattributable: number;
  duplicateIdentity: number;
  oversized: number;
  evaluable: number;
  withSuccess: number;
  withFailure: number;
  digest: string;
}

export interface EvidenceGate {
  status: EvidenceStatus;
  passed: boolean;
  available: number;
  required: number;
  reasons: string[];
  rationale: string;
}

export interface ProposalSideMetrics {
  top1Succeeded: number;
  top1Failed: number;
  top1NeverRan: number;
  rankDisplacement: number;
  pairsAgreedWithRecorded: number;
  pairsDisagreedWithRecorded: number;
}

export interface ProposalEvaluation {
  samples: number;
  baseline: ProposalSideMetrics;
  proposed: ProposalSideMetrics;
  top1Changed: number;
  identicalOrders: number;
  rankDisplacement: number;
  top1SucceededDelta: number;
  top1FailedDelta: number;
  top1NeverRanDelta: number;
  agreementWithRecordedPercent: number | null;
  metricNotes: string[];
  unavailableMetrics: string[];
}

export type ProposalStatus =
  | "pending_approval"
  | "approved"
  | "rejected"
  | "stale";

export interface ProposalEvidence {
  digest: string;
  samples: number;
  withSuccess: number;
  withFailure: number;
  required: number;
  method: string;
  gateRationale: string;
}

// Phase 2A.24 — prospective validation.
// ---------------------------------------------------------------------------

/**
 * The result of evaluating a frozen proposal on routing decisions recorded
 * strictly after its own evidence boundary.
 */
export type ValidationStatus =
  | "no_validation_evidence"
  | "insufficient_validation_evidence"
  | "invalid_validation_evidence"
  | "validation_inconclusive"
  | "validation_passed"
  | "validation_failed"
  | "validation_stale";

/** Every post-boundary decision lands in exactly one bucket. */
export interface ValidationScan {
  cutoffMs: number;
  decisionsScanned: number;
  atOrBeforeCutoff: number;
  generationOverlap: number;
  invalidTimestamp: number;
  outOfScope: number;
  duplicateDecision: number;
  withoutScores: number;
  singleCandidate: number;
  oversized: number;
  duplicateIdentity: number;
  withoutExecution: number;
  unattributable: number;
  eligible: number;
  withSuccess: number;
  withFailure: number;
  digest: string;
}

/** A recorded validation, bound to one proposal fingerprint and one digest. */
export interface ProspectiveValidation {
  schemaVersion: number;
  status: ValidationStatus;
  evaluatedAtMs: number;
  evaluatorVersion: number;
  proposalFingerprint: string;
  generationDigest: string;
  validationDigest: string;
  cutoffMs: number;
  baselineDigest: string;
  proposedDigest: string;
  samples: number;
  required: number;
  baseline: ProposalSideMetrics;
  proposed: ProposalSideMetrics;
  top1Changed: number;
  identicalOrders: number;
  agreementWithRecordedPercent: number | null;
  top1SucceededDelta: number;
  top1FailedDelta: number;
  scan: ValidationScan;
  reasons: string[];
  metricNotes: string[];
  unavailableMetrics: string[];
}

/** Backend-computed approval eligibility, so the UI cannot invent a pass. */
export interface ProposalValidationView {
  proposalId: string;
  validationStatus: ValidationStatus | null;
  approvalEligible: boolean;
  blockedReason: string | null;
}

/**
 * An evaluated suggestion. Approving one records a decision about an artifact:
 * it never changes a production weight.
 */
export interface WeightProposal {
  schemaVersion: number;
  proposalId: string;
  createdAtMs: number;
  status: ProposalStatus;
  baseline: RankingWeights;
  proposed: RankingWeights;
  changes: WeightChange[];
  evidence: ProposalEvidence;
  evaluation: ProposalEvaluation;
  rationale: string[];
  limitations: string[];
  appliesToProduction: boolean;
  productionWeightsChanged: boolean;
  liveInfluence: boolean;
  notice: string;
  fingerprint: string;
  generationCutoffMs: number;
  generationDecisions: string[];
  scope: string[];
  evaluatorVersion: number;
  validation: ProspectiveValidation | null;
  approvedAtMs: number | null;
  rejectedAtMs: number | null;
  rejectionReason: string | null;
}

/** One read: production baseline, what the evidence contains, the history. */
export interface ProposalReport {
  schemaVersion: number;
  generatedAtMs: number;
  readOnly: boolean;
  liveInfluence: boolean;
  productionWeightsChanged: boolean;
  baseline: RankingWeights;
  proposableDimensions: WeightDimension[];
  required: number;
  projectOpen: boolean;
  evidenceStatus: EvidenceStatus;
  evidenceReasons: string[];
  evidence: EvidenceScan | null;
  gate: EvidenceGate | null;
  proposals: WeightProposal[];
  storeCapacity: number;
  validationMinimum: number;
  validation: ValidationScan | null;
  validationStates: ProposalValidationView[];
  validationNotice: string;
  approvalNotice: string;
  notice: string;
}

// ---------------------------------------------------------------------------
// Phase 2A.26 — operational learning readiness
// ---------------------------------------------------------------------------

/** The furthest stage the stored evidence provably supports. */
export type ReadinessState =
  | "no_project"
  | "no_decisions"
  | "evidence_incomplete"
  | "collecting_evidence"
  | "analysis_ready"
  | "validation_collecting"
  | "validation_blocked"
  | "validation_stale"
  | "approval_pending"
  | "approved"
  | "rejected";

/** Done only from a stored fact; never from elapsed time or effort. */
export type GuideStatus = "done" | "next" | "pending";

export interface GuideStep {
  id: string;
  title: string;
  detail: string;
  status: GuideStatus;
}

/**
 * What one existing capability consumes, requires and can never do. Returned by
 * the backend so the UI cannot describe a capability as more than it is.
 */
export interface LearningFeature {
  id: string;
  name: string;
  purpose: string;
  consumes: string;
  requirement: string;
  produces: string;
  cannot: string;
  readOnly: boolean;
  /** Always "none": no listed capability changes production routing. */
  affectsProduction: string;
}

export interface ReadinessProposalSummary {
  status: ProposalStatus;
  validationStatus: ValidationStatus | null;
  approvalEligible: boolean;
  pending: number;
  approved: number;
  rejected: number;
  stale: number;
}

export interface LearningReadiness {
  schemaVersion: number;
  generatedAtMs: number;
  readOnly: boolean;
  liveInfluence: boolean;
  productionWeightsChanged: boolean;
  projectOpen: boolean;
  state: ReadinessState;
  headline: string;
  detail: string;
  blockingGate: string | null;
  nextAction: string;
  evidence: {
    decisions: number;
    complete: number;
    incomplete: number;
    learningEligible: number;
    required: number;
    gateAvailable: number;
    gatePassed: boolean;
  };
  steps: GuideStep[];
  features: LearningFeature[];
  proposal: ReadinessProposalSummary | null;
  validationMinimum: number;
  notices: string[];
}

// ---------------------------------------------------------------------------
// Phase 2A.27 — bounded record-level evidence inspection
// ---------------------------------------------------------------------------

/** The mutually exclusive completeness buckets reported by the backend. */
export type EvidenceBucket =
  | "complete"
  | "missing_scores"
  | "no_choice"
  | "unattributable"
  | "not_linked"
  | "job_deleted"
  | "unfinished"
  | "outcome_unknown"
  | "unverifiable_identity";

/** The stored score snapshot, with its identity, as the decision recorded it. */
export interface ScoredCandidate {
  providerId: string;
  modelId: string | null;
  compatibility: number;
  availability: number;
  admission: number;
  preference: number;
  total: number;
}

export interface InspectionCounts {
  decisions: number;
  complete: number;
  missingScores: number;
  noChoice: number;
  unattributable: number;
  notLinked: number;
  jobDeleted: number;
  unfinished: number;
  outcomeUnknown: number;
  unverifiableIdentity: number;
}

export interface InspectionExclusion {
  code: EvidenceBucket;
  label: string;
  detail: string;
  action: string;
}

export interface InspectionJob {
  jobId: string;
  status: string | null;
  outcome: RecordedJobOutcome;
  exists: boolean;
}

/** One real decision, reduced to safe evidence metadata. */
export interface EvidenceRecordView {
  decisionId: string;
  decidedAtMs: number;
  taskCategory: string;
  selection: RoutingSelection;
  recommended: RoutingIdentity | null;
  selected: RoutingIdentity | null;
  choiceValid: boolean;
  candidates: ScoredCandidate[];
  job: InspectionJob | null;
  bucket: EvidenceBucket;
  complete: boolean;
  learningEligible: boolean;
  outcomeAttributable: boolean;
  exclusion: InspectionExclusion | null;
  analyses: string[];
}

export interface EvidenceInspectionReport {
  readOnly: boolean;
  generatedAtMs: number;
  bucket: EvidenceBucket | null;
  bucketLabel: string | null;
  decisionsScanned: number;
  scanLimit: number;
  scanTruncated: boolean;
  healthReconciled: boolean;
  bucketTotal: number;
  returned: number;
  offset: number;
  limit: number;
  pageTruncated: boolean;
  counts: InspectionCounts;
  records: EvidenceRecordView[];
  notes: string[];
}

// ---------------------------------------------------------------------------
// Phase 2A.27 — real job candidates for one decision
// ---------------------------------------------------------------------------

export interface AttributionJobCandidate {
  jobId: string;
  jobType: string;
  status: string;
  createdAtMs: number;
  providerId: string | null;
  modelId: string | null;
  terminal: boolean;
  linkable: boolean;
  reason: string | null;
}

export interface AttributionJobReport {
  decisionId: string;
  selected: RoutingIdentity;
  taskCategory: string;
  scanned: number;
  truncated: boolean;
  candidates: AttributionJobCandidate[];
  notes: string[];
}

// ---------------------------------------------------------------------------
// Phase 2A.28 — evidence integrity audit
// ---------------------------------------------------------------------------

export type IntegrityCheckStatus = "clean" | "issues" | "unverified" | "not_checked";
export type IntegrityFindingSeverity = "contradiction" | "unverified";

export interface IntegrityCheck {
  id: string;
  label: string;
  status: IntegrityCheckStatus;
  examined: number;
  contradictions: number;
  unverified: number;
  detail: string;
}

export interface IntegrityFinding {
  decisionId: string | null;
  kind: string;
  severity: IntegrityFindingSeverity;
  detail: string;
  action: string;
}

export interface EvidenceIntegrityReport {
  readOnly: boolean;
  generatedAtMs: number;
  decisionsScanned: number;
  scanLimit: number;
  scanTruncated: boolean;
  checksPerformed: number;
  contradictoryRecords: number;
  unverifiedRecords: number;
  checks: IntegrityCheck[];
  findings: IntegrityFinding[];
  findingsTruncated: boolean;
  notes: string[];
}
