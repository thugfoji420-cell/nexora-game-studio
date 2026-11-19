import { useState } from "react";
import {
  ROUTING_TASKS,
  candidateBlockerLines,
  candidateMissingLines,
  candidateReasonLines,
  candidateScoreLine,
  candidateStatusLabel,
  candidateTitle,
  evidenceFreshnessLine,
  presentRoutingError,
  recommendRoute,
  routingConfidenceLabel,
  routingOutcomeLabel,
  routingOutcomeTone,
  taskCategoryLabel,
} from "../services/routing";
import type { RouteRecommendation, RoutingTaskCategory } from "../types/routing";

/**
 * Phase 2A.13 — inspect the routing recommendation.
 *
 * This panel only asks the decision service what it would recommend. It has no
 * run button and never creates a job: choosing a candidate here does nothing
 * until the user starts that task themselves on its own page.
 */
export function SmartRoutingPanel() {
  const [category, setCategory] = useState<RoutingTaskCategory>("text_to_image");
  const [recommendation, setRecommendation] = useState<RouteRecommendation | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const requestRecommendation = async () => {
    setPending(true);
    setError(null);
    try {
      setRecommendation(await recommendRoute({ category }));
    } catch (reason) {
      setError(presentRoutingError(reason));
    } finally {
      setPending(false);
    }
  };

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
    </div>
  );
}
