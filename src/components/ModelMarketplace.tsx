import { useCallback, useEffect, useMemo, useState } from "react";
import {
  getEcosystem,
  filterMarketplaceModels,
  groupMarketplaceModels,
  marketplaceHeadline,
  filterPlatforms,
  groupPlatforms,
  availabilityTone,
  ecosystemTotalsLine,
  MARKETPLACE_FILTERS,
  type EcosystemSnapshot,
  type MarketplaceFilter,
} from "../services/ecosystem";
import { openExternalUrl } from "../services/llm";

/** Rows rendered per modality before the "+N more" control. */
const ROWS_PER_GROUP = 8;

const hasTauri = (): boolean =>
  Boolean((window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);

/**
 * The universal AI ecosystem panel inside the existing Providers page.
 *
 * It renders what the backend registry actually knows: every chat provider's
 * models (routable from the composer), and every image/video/audio/3D/search/
 * document/embedding model NEXORA has cataloged (not routable — they need their
 * own adapters). Platform rows carry an honest integration class, so nothing
 * here can look "Ready" without a real request path behind it.
 */
export default function ModelMarketplace({ version = 0 }: { version?: number }) {
  const [snapshot, setSnapshot] = useState<EcosystemSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<MarketplaceFilter>("all");
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});

  const load = useCallback(async () => {
    if (!hasTauri()) {
      setError("Browser design preview — the ecosystem registry needs Nexora desktop.");
      return;
    }
    try {
      setSnapshot(await getEcosystem());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  // `version` changes when the page refreshes model catalogs: the registry reads
  // the on-disk catalog, so the panel must re-read it too or it would keep
  // showing the pre-refresh slate next to a freshly expanded dropdown.
  useEffect(() => {
    void load();
  }, [load, version]);

  const models = useMemo(
    () => (snapshot ? filterMarketplaceModels(snapshot.models, { query, filter }) : []),
    [snapshot, query, filter],
  );
  const groups = useMemo(() => groupMarketplaceModels(models), [models]);
  const platforms = useMemo(
    () => (snapshot ? filterPlatforms(snapshot.platforms, { query }) : []),
    [snapshot, query],
  );
  const platformGroups = useMemo(() => groupPlatforms(platforms), [platforms]);

  const headline = snapshot ? marketplaceHeadline(models, snapshot.counts) : "loading…";

  return (
    <div className="llm-market" aria-label="Universal AI ecosystem">
      <div className="llm-market__head">
        <div className="llm-settings-active__label">AI ECOSYSTEM — EVERY MODEL FAMILY</div>
        <div className="llm-catalog__sub">{headline}</div>
        {snapshot && (
          <div className="llm-market__totals">{ecosystemTotalsLine(snapshot.counts)}</div>
        )}
      </div>

      <div className="llm-market__controls">
        <input
          type="search"
          className="llm-market__search"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="Search models, providers, capabilities — e.g. coder, flux, video, tts, 3d"
          aria-label="Search the AI ecosystem"
        />
        <div className="llm-market__filters" role="group" aria-label="Filter models">
          {MARKETPLACE_FILTERS.map((entry) => (
            <button
              key={entry.id}
              type="button"
              className={`llm-market__chip${filter === entry.id ? " llm-market__chip--on" : ""}`}
              aria-pressed={filter === entry.id}
              onClick={() => setFilter(entry.id)}
            >
              {entry.label}
            </button>
          ))}
        </div>
      </div>

      {error && (
        <div className="llm-market__empty" role="status">
          {error}
        </div>
      )}

      {!error && groups.length === 0 && (
        <div className="llm-market__empty" role="status">
          {snapshot ? "No model matches this search/filter." : "Reading the ecosystem registry…"}
        </div>
      )}

      {groups.map((group) => {
        const isOpen = expanded[group.modality] === true;
        const shown = isOpen ? group.models : group.models.slice(0, ROWS_PER_GROUP);
        const hidden = group.models.length - shown.length;
        return (
          <div key={group.modality} className="llm-market__group">
            <div className="llm-market__group-head">
              <span>
                <span aria-hidden>{group.icon}</span> {group.label}
              </span>
              <span className="llm-catalog__group-counts">{group.models.length} models</span>
            </div>
            <ul className="llm-market__list">
              {shown.map((model) => (
                <li
                  key={`${model.providerId}|${model.id}`}
                  className="llm-market__row"
                  title={[model.note, model.verificationLabel, model.freeEvidence]
                    .filter(Boolean)
                    .join(" · ")}
                >
                  <span className="llm-market__model">{model.name}</span>
                  <span className="llm-market__provider">{model.providerName}</span>
                  <span className="llm-market__tasks">{model.tasks.slice(0, 3).join(" · ")}</span>
                  <span className={`llm-market__cost llm-market__cost--${model.cost}`}>
                    {model.costLabel}
                  </span>
                </li>
              ))}
            </ul>
            {hidden > 0 && (
              <button
                type="button"
                className="llm-market__more"
                onClick={() =>
                  setExpanded((prev) => ({ ...prev, [group.modality]: !isOpen }))
                }
              >
                {isOpen ? "show fewer" : `+${hidden} more ${group.label.toLowerCase()}`}
              </button>
            )}
          </div>
        );
      })}

      {platformGroups.length > 0 && (
        <details className="llm-market__platforms">
          <summary>
            PLATFORMS &amp; TOOLS — {platforms.length} of {snapshot?.counts.platforms ?? 0}
          </summary>
          {platformGroups.map((group) => (
            <div key={group.category} className="llm-market__platform-group">
              <div className="llm-market__group-head">
                <span>{group.label}</span>
                <span className="llm-catalog__group-counts">{group.platforms.length}</span>
              </div>
              <ul className="llm-market__list">
                {group.platforms.map((platform) => (
                  <li
                    key={platform.id}
                    className="llm-market__platform"
                    title={[platform.description, platform.notes, platform.apiProtocol]
                      .filter(Boolean)
                      .join(" · ")}
                  >
                    <span className="llm-market__model">{platform.name}</span>
                    <span className="llm-market__provider">{platform.subcategory}</span>
                    <span
                      className={`llm-market__status llm-market__status--${availabilityTone(platform.availability)}`}
                      title={platform.integrationLabel}
                    >
                      {platform.availabilityLabel}
                    </span>
                    {platform.docsUrl && (
                      <button
                        type="button"
                        className="llm-market__docs"
                        onClick={() => {
                          if (platform.docsUrl) void openExternalUrl(platform.docsUrl).catch(() => undefined);
                        }}
                      >
                        docs ↗
                      </button>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </details>
      )}

      <p className="llm-market__note">
        <strong>Live callable</strong> means NEXORA has a request path it can execute today; that is
        the only status counted as integrated. <strong>Catalog only</strong> platforms have a real
        API but no adapter yet — the API being documented is not execution. Only rows marked
        <strong> routable from the composer</strong> are chat models the Dashboard selector can send.
        Costs marked “price unknown” are never assumed free.
      </p>
    </div>
  );
}
