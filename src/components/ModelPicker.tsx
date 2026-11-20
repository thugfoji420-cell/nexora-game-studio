import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  buildPickerSections,
  describeSelection,
  formatPrice,
  type CatalogEntry,
  type ModelCatalog,
  type ModelTier,
  type PickerSection,
} from "../services/modelCatalog";

/**
 * The Dashboard composer's model selector.
 *
 * Structure is fixed by design: SMART AUTO first, then one consolidated FREE
 * MODELS section covering every connected provider, then PAID MODELS. Everything
 * comes from [`ModelCatalog`], the same object the AI Settings workspace renders,
 * so there is no composer-only list.
 *
 * A paid model is never called by accident: choosing one opens an explicit
 * confirmation naming the provider and the published price.
 */

const SECTION_LIMIT = 40;

export interface ModelPickerProps {
  catalog: ModelCatalog;
  smartAuto: boolean;
  activeModelId: string | null;
  disabled?: boolean;
  refreshing?: boolean;
  onSelectSmartAuto: () => void;
  onSelectModel: (entry: CatalogEntry) => void;
  onRefresh: () => void;
  onOpenSettings: () => void;
}

type Option = { kind: "auto" } | { kind: "model"; entry: CatalogEntry };

export default function ModelPicker({
  catalog,
  smartAuto,
  activeModelId,
  disabled = false,
  refreshing = false,
  onSelectSmartAuto,
  onSelectModel,
  onRefresh,
  onOpenSettings,
}: ModelPickerProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [tier, setTier] = useState<"all" | ModelTier>("all");
  const [providerId, setProviderId] = useState<string>("all");
  const [limit, setLimit] = useState(SECTION_LIMIT);
  const [activeIndex, setActiveIndex] = useState(0);
  const [pendingPaid, setPendingPaid] = useState<CatalogEntry | null>(null);

  const rootRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const searchRef = useRef<HTMLInputElement | null>(null);
  const optionRefs = useRef<(HTMLButtonElement | null)[]>([]);

  const selection = describeSelection(catalog, activeModelId, smartAuto);

  const providers = useMemo(() => {
    const map = new Map<string, string>();
    for (const entry of catalog.entries) map.set(entry.providerId, entry.providerName);
    return [...map.entries()].sort((a, b) => a[1].localeCompare(b[1]));
  }, [catalog.entries]);

  const view = useMemo(
    () =>
      buildPickerSections(
        catalog,
        { query, tier, providerId: providerId === "all" ? null : providerId },
        limit,
      ),
    [catalog, query, tier, providerId, limit],
  );

  // One flat keyboard order, identical to the visual order.
  const options: Option[] = useMemo(() => {
    const list: Option[] = [];
    if (view.auto) list.push({ kind: "auto" });
    for (const entry of view.free.entries) list.push({ kind: "model", entry });
    for (const entry of view.paid.entries) list.push({ kind: "model", entry });
    return list;
  }, [view]);

  const close = useCallback(() => {
    setOpen(false);
    setPendingPaid(null);
    triggerRef.current?.focus();
  }, []);

  // Fresh search each time it opens — a stale query hides half the catalog.
  const openPicker = () => {
    setQuery("");
    setTier("all");
    setProviderId("all");
    setLimit(SECTION_LIMIT);
    setActiveIndex(0);
    setPendingPaid(null);
    setOpen(true);
  };

  useEffect(() => {
    if (!open) return;
    searchRef.current?.focus();
  }, [open]);

  useEffect(() => {
    setLimit(SECTION_LIMIT);
    setActiveIndex(0);
  }, [query, tier, providerId]);

  // Outside click closes; Escape is handled on the popup itself.
  useEffect(() => {
    if (!open) return;
    const onDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    optionRefs.current[activeIndex]?.scrollIntoView({ block: "nearest" });
  }, [activeIndex, open]);

  const choose = useCallback(
    (option: Option) => {
      if (option.kind === "auto") {
        onSelectSmartAuto();
        close();
        return;
      }
      const entry = option.entry;
      // Paid models require an explicit, price-naming confirmation.
      if (entry.tier === "paid") {
        setPendingPaid(entry);
        return;
      }
      onSelectModel(entry);
      close();
    },
    [close, onSelectModel, onSelectSmartAuto],
  );

  const onKeyDown = (event: React.KeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault();
      if (pendingPaid) {
        setPendingPaid(null);
        return;
      }
      close();
      return;
    }
    if (pendingPaid) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (options.length === 0) return;
      const delta = event.key === "ArrowDown" ? 1 : -1;
      setActiveIndex((current) => (current + delta + options.length) % options.length);
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      const option = options[activeIndex];
      if (option) choose(option);
    }
  };

  const tierChip =
    selection.tier === "auto"
      ? "AUTO"
      : selection.tier === "free"
        ? "FREE"
        : selection.tier === "paid"
          ? "PAID"
          : "NOT IN CATALOG";
  const freeStart = view.auto ? 1 : 0;
  const paidStart = freeStart + view.free.entries.length;

  return (
    <div className="model-picker" ref={rootRef}>
      <button
        ref={triggerRef}
        type="button"
        className={`model-picker__trigger model-picker__trigger--${selection.tier}`}
        aria-label="Active AI model"
        aria-haspopup="listbox"
        aria-expanded={open}
        disabled={disabled}
        title={
          smartAuto
            ? "Smart Auto — NEXORA Smart Brain picks the model for every turn"
            : `${selection.label} — click to choose another model`
        }
        onClick={() => (open ? close() : openPicker())}
      >
        <span className="model-picker__trigger-icon" aria-hidden>
          {selection.tier === "auto" ? "✦" : selection.entry?.providerIcon ?? "🤖"}
        </span>
        <span className="model-picker__trigger-text">
          <span className="model-picker__trigger-label">{selection.label}</span>
          <span className={`model-picker__chip model-picker__chip--${selection.tier}`}>{tierChip}</span>
        </span>
        <span className="model-picker__caret" aria-hidden>
          ▾
        </span>
      </button>

      {open && (
        <div className="model-picker__popup" role="dialog" aria-label="Choose AI model">
          <div className="model-picker__head">
            <input
              ref={searchRef}
              className="model-picker__search"
              type="search"
              value={query}
              placeholder="Search all models across providers…"
              aria-label="Search models"
              onChange={(event) => setQuery(event.target.value)}
              onKeyDown={onKeyDown}
            />
            <div className="model-picker__filters" role="group" aria-label="Filter models">
              {(["all", "free", "paid"] as const).map((value) => (
                <button
                  key={value}
                  type="button"
                  className={`model-picker__filter ${tier === value ? "is-active" : ""}`}
                  aria-pressed={tier === value}
                  onClick={() => setTier(value)}
                >
                  {value === "all" ? "All" : value === "free" ? "Free" : "Paid"}
                </button>
              ))}
              <select
                className="model-picker__provider-filter"
                aria-label="Filter by provider"
                value={providerId}
                onChange={(event) => setProviderId(event.target.value)}
              >
                <option value="all">All providers</option>
                {providers.map(([id, name]) => (
                  <option key={id} value={id}>
                    {name}
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="model-picker__list" role="listbox" aria-label="Models" onKeyDown={onKeyDown}>
            {view.auto && (
              <button
                type="button"
                role="option"
                aria-selected={smartAuto}
                className={`model-picker__option model-picker__option--auto ${
                  activeIndex === 0 ? "is-active" : ""
                }`}
                ref={(node) => {
                  optionRefs.current[0] = node;
                }}
                onClick={() => choose({ kind: "auto" })}
                onMouseEnter={() => setActiveIndex(0)}
              >
                <span className="model-picker__option-main">
                  <span className="model-picker__option-name">✦ Smart Auto</span>
                  <span className="model-picker__option-hint">
                    NEXORA Smart Brain picks the best free, healthy model for each turn
                  </span>
                </span>
                <span className="model-picker__option-tags">
                  {smartAuto && <span className="model-picker__badge model-picker__badge--current">current</span>}
                </span>
              </button>
            )}

            <SectionHeader
              section={view.free}
              note={`${view.free.total} · all connected providers`}
            />
            {view.free.entries.length === 0 ? (
              <div className="model-picker__empty">
                No free model matches this search. Free models from every connected provider appear here.
              </div>
            ) : (
              view.free.entries.map((entry, index) => (
                <ModelOption
                  key={entry.id}
                  entry={entry}
                  optionIndex={freeStart + index}
                  activeIndex={activeIndex}
                  selected={!smartAuto && entry.id === activeModelId}
                  onHover={setActiveIndex}
                  onChoose={choose}
                  setRef={(node, at) => {
                    optionRefs.current[at] = node;
                  }}
                />
              ))
            )}
            {view.free.hidden > 0 && (
              <button type="button" className="model-picker__more" onClick={() => setLimit((n) => n + SECTION_LIMIT)}>
                Show {Math.min(SECTION_LIMIT, view.free.hidden)} more free models ({view.free.hidden} hidden) — or refine
                the search
              </button>
            )}

            <SectionHeader
              section={view.paid}
              note={`${view.paid.total} · billed per token by the provider`}
              paid
            />
            {view.paid.entries.length === 0 ? (
              <div className="model-picker__empty">No paid model matches this search.</div>
            ) : (
              view.paid.entries.map((entry, index) => (
                <ModelOption
                  key={entry.id}
                  entry={entry}
                  optionIndex={paidStart + index}
                  activeIndex={activeIndex}
                  selected={!smartAuto && entry.id === activeModelId}
                  onHover={setActiveIndex}
                  onChoose={choose}
                  setRef={(node, at) => {
                    optionRefs.current[at] = node;
                  }}
                />
              ))
            )}
            {view.paid.hidden > 0 && (
              <button type="button" className="model-picker__more" onClick={() => setLimit((n) => n + SECTION_LIMIT)}>
                Show {Math.min(SECTION_LIMIT, view.paid.hidden)} more paid models ({view.paid.hidden} hidden)
              </button>
            )}
          </div>

          {pendingPaid && (
            <div className="model-picker__confirm" role="alertdialog" aria-label="Confirm paid model">
              <div className="model-picker__confirm-title">
                Paid model — {pendingPaid.providerName} · {pendingPaid.model}
              </div>
              <div className="model-picker__confirm-body">
                {formatPrice(pendingPaid)} on your {pendingPaid.providerName} account. NEXORA never calls a paid
                model without this confirmation.
                {pendingPaid.availability !== "ready" && " It also needs that provider enabled in AI Settings."}
              </div>
              <div className="model-picker__confirm-actions">
                <button
                  type="button"
                  className="btn btn--sm"
                  onClick={() => {
                    setPendingPaid(null);
                    close();
                    onOpenSettings();
                  }}
                >
                  AI Settings
                </button>
                <button type="button" className="btn btn--sm" onClick={() => setPendingPaid(null)}>
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn btn--sm btn--primary"
                  onClick={() => {
                    const entry = pendingPaid;
                    setPendingPaid(null);
                    onSelectModel(entry);
                    close();
                  }}
                >
                  Use paid model
                </button>
              </div>
            </div>
          )}

          <div className="model-picker__foot">
            <span className="model-picker__foot-note">
              Same live catalog as AI Settings · free models always listed first
            </span>
            <button type="button" className="btn btn--sm" onClick={onRefresh} disabled={refreshing}>
              {refreshing ? "Refreshing…" : "🔄 Refresh catalog"}
            </button>
            <button type="button" className="btn btn--sm" onClick={onOpenSettings}>
              ⚙️ AI Settings
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

function SectionHeader({ section, note, paid = false }: { section: PickerSection; note: string; paid?: boolean }) {
  return (
    <div
      className={`model-picker__section ${paid ? "model-picker__section--paid" : ""}`}
      role="presentation"
      data-section={section.kind}
    >
      <span className="model-picker__section-title">{section.title}</span>
      <span className="model-picker__section-count">{note}</span>
    </div>
  );
}

function ModelOption({
  entry,
  optionIndex,
  activeIndex,
  selected,
  onHover,
  onChoose,
  setRef,
}: {
  entry: CatalogEntry;
  optionIndex: number;
  activeIndex: number;
  selected: boolean;
  onHover: (index: number) => void;
  onChoose: (option: Option) => void;
  setRef: (node: HTMLButtonElement | null, at: number) => void;
}) {
  const unavailable = entry.availability !== "ready";
  const badge =
    entry.tier === "free"
      ? entry.freeKind === "permanent"
        ? "FREE · always"
        : "FREE · free tier"
      : formatPrice(entry);
  const hint = [
    entry.freeEvidence,
    entry.freeKind === "free-tier" ? "rate-limited free tier" : null,
    entry.tier === "paid" ? "per-token billing" : null,
    unavailable ? entry.statusNote : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <button
      type="button"
      role="option"
      aria-selected={selected}
      aria-label={`${entry.providerName} ${entry.model}`}
      ref={(node) => setRef(node, optionIndex)}
      className={`model-picker__option ${activeIndex === optionIndex ? "is-active" : ""} ${
        unavailable ? "is-unavailable" : ""
      }`}
      onMouseEnter={() => onHover(optionIndex)}
      onClick={() => onChoose({ kind: "model", entry })}
      title={hint || undefined}
    >
      {/* One line per model: a 125-model catalog needs rows, not cards. */}
      <span className="model-picker__option-main">
        <span className="model-picker__option-provider">
          <span aria-hidden>{entry.providerIcon}</span> {entry.providerName}
        </span>
        <span className="model-picker__option-name">{entry.model}</span>
      </span>
      <span className="model-picker__option-tags">
        {selected && <span className="model-picker__badge model-picker__badge--current">current</span>}
        {unavailable && <span className="model-picker__badge model-picker__badge--warn">🔒</span>}
        <span className={`model-picker__badge model-picker__badge--${entry.tier}`}>{badge}</span>
      </span>
    </button>
  );
}
