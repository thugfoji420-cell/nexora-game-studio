import { useEffect, useState, useCallback, useRef } from "react";
import { ASSET_TABS, assetTabCounts, assetsForTab, type AssetTab } from "../services/assets";
import { importAsset, listAssets, searchAssets, deleteAsset, deleteAssets, pickAssetFile, isDuplicateError, formatFileSize, formatTimestamp, listAssetDeliveries } from "../services/assets";
import type { AssetDeliveryInfo } from "../services/assets";
import { AssetThumbnail } from "../components/AssetThumbnail";
import { clearAssetThumbnailCache } from "../services/assetThumbnails";
import { deliveryBadgeClass, describeDeliveryDestination, presentDeliveryStatus, summarizeLatestDelivery } from "../services/assetDelivery";
import { classifyAssetPreview, getImagePreviewSource } from "../services/assetPreview";
import { formatModel3dAssetFormat, formatModel3dBounds, formatModel3dCount, getSupportedModel3dMetadata } from "../services/assetModel3d";
import { AssetVideoPreview } from "../components/AssetVideoPreview";
import { Model3dViewer } from "../components/Model3dViewer";
import type { AssetInfo } from "../types/core";
import { AssetReviewBadge } from "../components/AssetReviewBadge";
import { describeAssetOrigin, describeAssetReview } from "../services/assetReview";

const ASSET_VIEW_STORAGE_KEY = "nexora.assets.view";

export function AssetsPage() {
  const [assets, setAssets] = useState<AssetInfo[]>([]);
  const [filteredAssets, setFilteredAssets] = useState<AssetInfo[]>([]);
  const [searchQuery, setSearchQuery] = useState("");
  /** Library tab: images, videos and 3D assets are shown separately. */
  const [activeTab, setActiveTab] = useState<AssetTab>("all");
  /** Visual browsing: a thumbnail grid (default) or the compact row list. */
  const [viewMode, setViewMode] = useState<"grid" | "list">(() =>
    window.localStorage.getItem(ASSET_VIEW_STORAGE_KEY) === "list" ? "list" : "grid",
  );
  const visibleAssets = assetsForTab(filteredAssets, activeTab);
  const tabCounts = assetTabCounts(filteredAssets);
  const activeTabLabel = ASSET_TABS.find((tab) => tab.id === activeTab)?.label ?? "assets";
  const emptyStateText = searchQuery
    ? "No assets match your search."
    : activeTab === "all"
      ? "No assets imported yet."
      : `No ${activeTabLabel} in the library yet.`;
  const [selectedAssetId, setSelectedAssetId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [importing, setImporting] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [checkedIds, setCheckedIds] = useState<Set<string>>(new Set());
  const [bulkDeleting, setBulkDeleting] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [previewData, setPreviewData] = useState<string | null>(null);
  const [deliveries, setDeliveries] = useState<AssetDeliveryInfo[] | null>(null);
  const [deliveriesError, setDeliveriesError] = useState<string | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const projectOpen = useRef(true);
  const previewRequestVersion = useRef(0);
  const searchRequestVersion = useRef(0);

  const loadAssets = useCallback(async () => {
    try {
      setLoading(true);
      const data = await listAssets();
      setAssets(data);
      setFilteredAssets(data);
      setError(null);
      projectOpen.current = true;
    } catch (err) {
      // Tauri command rejections arrive as plain strings, not Error objects.
      const message = err instanceof Error ? err.message : String(err);
      if (message.includes("no project open")) {
        projectOpen.current = false;
        setError("No project open. Please create or open a project first.");
        setAssets([]);
        setFilteredAssets([]);
      } else {
        setError(message || "Failed to load assets");
      }
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadAssets();
  }, [loadAssets]);

  useEffect(() => {
    window.localStorage.setItem(ASSET_VIEW_STORAGE_KEY, viewMode);
  }, [viewMode]);

  useEffect(() => {
    const requestVersion = ++searchRequestVersion.current;
    const query = searchQuery.trim();
    let active = true;
    if (!query) {
      setFilteredAssets(assets);
      return () => { active = false; };
    }
    searchAssets(query).then((results) => {
      if (active && searchRequestVersion.current === requestVersion) setFilteredAssets(results);
    }).catch(() => {
      const filtered = assets.filter((a) =>
        a.originalFilename.toLowerCase().includes(query.toLowerCase())
      );
      if (active && searchRequestVersion.current === requestVersion) setFilteredAssets(filtered);
    });
    return () => { active = false; };
  }, [searchQuery, assets]);

  const handleImport = async () => {
    setError(null);
    try {
      const path = await pickAssetFile();
      if (!path) return;
      
      setImporting(true);
      const asset = await importAsset(path);
      const nextAssets = [asset, ...assets.filter((item) => item.assetId !== asset.assetId)];
      const query = searchQuery.trim();
      ++searchRequestVersion.current;
      setAssets(nextAssets);
      if (!query) {
        setFilteredAssets(nextAssets);
      } else {
        setFilteredAssets(nextAssets.filter((item) => item.originalFilename.toLowerCase().includes(query.toLowerCase())));
      }
    } catch (err) {
      if (isDuplicateError(err)) {
        setError("Duplicate asset detected. This content has already been imported.");
      } else {
        setError(err instanceof Error ? err.message : "Import failed");
      }
    } finally {
      setImporting(false);
    }
  };

  const handleAssetSelect = (asset: AssetInfo) => {
    setSelectedAssetId(asset.assetId);
  };

  const handleDelete = async (asset: AssetInfo) => {
    if (deleting) return;
    const confirmed = window.confirm(
      `Delete "${asset.originalFilename}" permanently?\n\n` +
      `Its database record, master file, preview and generation job files are removed from this project. This cannot be undone.`
    );
    if (!confirmed) return;
    setError(null);
    setDeleting(true);
    try {
      await deleteAsset(asset.assetId);
      clearAssetThumbnailCache();
      setCheckedIds((current) => {
        const next = new Set(current);
        next.delete(asset.assetId);
        return next;
      });
      if (selectedAssetId === asset.assetId) setSelectedAssetId(null);
      await loadAssets();
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message || "Delete failed");
    } finally {
      setDeleting(false);
    }
  };

  const toggleChecked = (assetId: string) => {
    setCheckedIds((current) => {
      const next = new Set(current);
      if (next.has(assetId)) next.delete(assetId);
      else next.add(assetId);
      return next;
    });
  };

  const handleBulkDelete = async () => {
    if (checkedIds.size === 0 || bulkDeleting) return;
    const confirmed = window.confirm(
      `Delete ${checkedIds.size} selected asset(s) permanently?\n\n` +
      `Their database records, master files, previews and generation job files are removed from this project.\n` +
      `Assets already delivered to Unity are skipped automatically. This cannot be undone.`
    );
    if (!confirmed) return;
    setError(null);
    setNotice(null);
    setBulkDeleting(true);
    try {
      const result = await deleteAssets([...checkedIds]);
      clearAssetThumbnailCache();
      const failedNote = result.failed.length
        ? ` Skipped ${result.failed.length}: ${result.failed
            .map((f) => `${f.assetId.slice(0, 8)} — ${f.error}`)
            .join("; ")}`
        : "";
      setNotice(`Deleted ${result.deleted.length} asset(s).${failedNote}`);
      const deletedIds = new Set(result.deleted.map((d) => d.assetId));
      setCheckedIds(new Set());
      if (selectedAssetId && deletedIds.has(selectedAssetId)) setSelectedAssetId(null);
      await loadAssets();
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message || "Bulk delete failed");
    } finally {
      setBulkDeleting(false);
    }
  };

  const selectedAsset = assets.find((a) => a.assetId === selectedAssetId);
  const selectedPreviewKind = selectedAsset ? classifyAssetPreview(selectedAsset) : "unsupported";
  const selectedModelMetadata = selectedAsset?.mediaKind === "model3d" ? getSupportedModel3dMetadata(selectedAsset) : null;
  const selectedReview = selectedAsset
    ? describeAssetReview(selectedAsset)
    : { tone: "none" as const, label: "" };
  const selectedDelivery = selectedAsset ? summarizeLatestDelivery(selectedAsset) : null;

  useEffect(() => {
    const requestVersion = ++previewRequestVersion.current;
    if (!selectedAsset || selectedPreviewKind !== "image") {
      setPreviewData(null);
      setPreviewLoading(false);
      return;
    }

    setPreviewLoading(true);
    setPreviewData(null);
    getImagePreviewSource(selectedAsset)
      .then((data) => {
        if (previewRequestVersion.current !== requestVersion) return;
        setPreviewData(data);
        setPreviewLoading(false);
      })
      .catch(() => {
        if (previewRequestVersion.current !== requestVersion) return;
        setPreviewData(null);
        setPreviewLoading(false);
      });

    return () => {
      if (previewRequestVersion.current === requestVersion) previewRequestVersion.current++;
    };
  }, [selectedAsset, selectedPreviewKind]);

  // Delivery history is read per selected asset: it is the engine-facing half of
  // an asset's story and only matters for the one being inspected.
  useEffect(() => {
    if (!selectedAssetId) {
      setDeliveries(null);
      setDeliveriesError(null);
      return;
    }
    let cancelled = false;
    setDeliveries(null);
    setDeliveriesError(null);
    listAssetDeliveries(selectedAssetId)
      .then((rows) => {
        if (!cancelled) setDeliveries(rows);
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        setDeliveries([]);
        setDeliveriesError(`Delivery history could not be read: ${String(error)}`);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedAssetId]);

  if (!projectOpen.current) {
    return (
      <section className="assets-page">
        <header className="assets-header">
          <h2>Asset Library</h2>
          <button className="btn btn--primary" onClick={handleImport} disabled={importing || !projectOpen.current}>
            {importing ? "Importing..." : "Import Asset"}
          </button>
        </header>
        <div className="empty-state">
          <div className="empty-state__glyph">NX</div>
          <h2>No Project Open</h2>
          <p>Create or open a Nexora project to access the Asset Library.</p>
        </div>
      </section>
    );
  }

  return (
    <section className="assets-page">
      <header className="assets-header">
        <h2>Asset Library</h2>
        <div className="assets-header__actions">
          <input
            type="text"
            className="search-input"
            placeholder="Search assets..."
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            aria-label="Search assets"
          />
          <div className="asset-view-toggle" role="group" aria-label="Library layout">
            <button
              type="button"
              className={`asset-view-toggle__btn${viewMode === "grid" ? " asset-view-toggle__btn--active" : ""}`}
              aria-pressed={viewMode === "grid"}
              onClick={() => setViewMode("grid")}
            >
              Grid
            </button>
            <button
              type="button"
              className={`asset-view-toggle__btn${viewMode === "list" ? " asset-view-toggle__btn--active" : ""}`}
              aria-pressed={viewMode === "list"}
              onClick={() => setViewMode("list")}
            >
              List
            </button>
          </div>
          <button className="btn btn--primary" onClick={handleImport} disabled={importing}>
            {importing ? "Importing..." : "Import Asset"}
          </button>
        </div>
      </header>

      <div className="tabs assets-tabs" role="tablist" aria-label="Asset types">
        {ASSET_TABS.map((tab) => (
          <button
            key={tab.id}
            type="button"
            role="tab"
            aria-selected={activeTab === tab.id}
            className={`tab assets-tab${activeTab === tab.id ? " tab--active" : ""}`}
            onClick={() => setActiveTab(tab.id)}
          >
            {tab.label}
            <span className="assets-tab__count">{tabCounts[tab.id]}</span>
          </button>
        ))}
      </div>

      {error && <div className="error-banner" role="alert">{error}</div>}
      {notice && <div className="notice-banner" role="status">{notice}</div>}

      {checkedIds.size > 0 && (
        <div className="bulk-delete-bar" role="toolbar" aria-label="Bulk actions">
          <strong>{checkedIds.size} selected</strong>
          <button className="btn btn--danger" type="button" disabled={bulkDeleting} onClick={() => void handleBulkDelete()}>
            {bulkDeleting ? "Deleting..." : `Delete ${checkedIds.size} selected`}
          </button>
          <button className="btn btn--secondary" type="button" disabled={bulkDeleting} onClick={() => setCheckedIds(new Set(visibleAssets.map((a) => a.assetId)))}>
            Select all shown
          </button>
          <button className="btn btn--secondary" type="button" disabled={bulkDeleting} onClick={() => setCheckedIds(new Set())}>
            Clear selection
          </button>
        </div>
      )}

      <div className={`assets-layout${viewMode === "grid" ? " assets-layout--grid" : ""}`}>
        {viewMode === "grid" ? (
          <div className="asset-grid-wrap" aria-label="Asset grid">
            {loading ? (
              <div className="loading-placeholder">Loading assets...</div>
            ) : visibleAssets.length === 0 ? (
              <div className="empty-state empty-state--inline">
                <div className="empty-state__glyph">IMG</div>
                <p>{emptyStateText}</p>
                {searchQuery && (
                  <button className="btn btn--secondary" onClick={() => setSearchQuery("")}>
                    Clear search
                  </button>
                )}
              </div>
            ) : (
              <ul className="asset-grid" aria-label="Assets">
                {visibleAssets.map((asset) => (
                  <li
                    key={asset.assetId}
                    className={`asset-grid-card${selectedAssetId === asset.assetId ? " asset-grid-card--selected" : ""}${asset.managedMasterExists === false ? " asset-grid-card--missing" : ""}`}
                  >
                    <button
                      type="button"
                      className="asset-grid-card__select"
                      onClick={() => handleAssetSelect(asset)}
                      aria-pressed={selectedAssetId === asset.assetId}
                      title={asset.originalFilename}
                    >
                      <AssetThumbnail
                        assetId={asset.assetId}
                        mediaKind={asset.mediaKind}
                        alt={asset.originalFilename}
                        missing={asset.managedMasterExists === false}
                        glyph={
                          asset.mediaKind === "model3d"
                            ? "3D"
                            : asset.mediaKind === "video"
                              ? "VIDEO"
                              : asset.imageFormat ?? "IMG"
                        }
                        className="asset-grid-card__thumb"
                      />
                      <span className="asset-grid-card__name">{asset.originalFilename}</span>
                    </button>
                    <div className="asset-grid-card__footer">
                      <AssetReviewBadge asset={asset} />
                      <span className="asset-grid-card__meta">
                        {(asset.mediaWidth ?? asset.imageWidth) &&
                        (asset.mediaHeight ?? asset.imageHeight) &&
                          `${asset.mediaWidth ?? asset.imageWidth}×${asset.mediaHeight ?? asset.imageHeight} · `}
                        {formatFileSize(asset.fileSize)}
                      </span>
                      <input
                        type="checkbox"
                        className="asset-grid-card__check"
                        checked={checkedIds.has(asset.assetId)}
                        onChange={() => toggleChecked(asset.assetId)}
                        aria-label={`Select ${asset.originalFilename} for deletion`}
                      />
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </div>
        ) : (
          <aside className="assets-list" aria-label="Asset list">
            {loading ? (
              <div className="loading-placeholder">Loading assets...</div>
            ) : visibleAssets.length === 0 ? (
              <div className="empty-state empty-state--inline">
                <div className="empty-state__glyph">IMG</div>
                <p>{emptyStateText}</p>
                {searchQuery && (
                  <button className="btn btn--secondary" onClick={() => setSearchQuery("")}>
                    Clear search
                  </button>
                )}
              </div>
            ) : (
              <ul className="asset-list" role="listbox">
                {visibleAssets.map((asset) => (
                  <li
                    key={asset.assetId}
                    className={`asset-list-item ${selectedAssetId === asset.assetId ? "asset-list-item--selected" : ""}`}
                    onClick={() => handleAssetSelect(asset)}
                    role="option"
                    aria-selected={selectedAssetId === asset.assetId}
                  >
                    <input
                      type="checkbox"
                      className="asset-list-item__check"
                      checked={checkedIds.has(asset.assetId)}
                      onChange={() => toggleChecked(asset.assetId)}
                      onClick={(event) => event.stopPropagation()}
                      aria-label={`Select ${asset.originalFilename} for deletion`}
                    />
                    <div className="asset-list-item__preview">
                      <AssetThumbnail
                        assetId={asset.assetId}
                        mediaKind={asset.mediaKind}
                        alt={asset.originalFilename}
                        missing={asset.managedMasterExists === false}
                        glyph={
                          asset.mediaKind === "model3d"
                            ? "3D"
                            : asset.mediaKind === "video"
                              ? "VIDEO"
                              : asset.imageFormat ?? "IMG"
                        }
                        className="asset-list-item__thumb"
                      />
                    </div>
                    <div className="asset-list-item__info">
                      <span className="asset-list-item__name" title={asset.originalFilename}>
                        {asset.originalFilename}
                      </span>
                      <span className="asset-list-item__meta">
                        {asset.mediaKind === "video" && "VIDEO • "}
                        {asset.mediaKind === "model3d" && "MODEL 3D • "}
                        {(asset.mediaWidth ?? asset.imageWidth) &&
                          (asset.mediaHeight ?? asset.imageHeight) &&
                          `${asset.mediaWidth ?? asset.imageWidth}×${asset.mediaHeight ?? asset.imageHeight} • `}
                        {formatFileSize(asset.fileSize)}
                        {asset.hasAlpha && " • α"}
                      </span>
                    </div>
                    <div className="asset-list-item__badges">
                      {asset.managedMasterExists === false && (
                        <span
                          className="status-badge status-badge--missing"
                          title="The managed master file is missing from disk"
                        >
                          MISSING FILE
                        </span>
                      )}
                      <AssetReviewBadge asset={asset} />
                      <span className={`status-badge status-badge--${asset.status}`}>
                        {asset.status.toUpperCase()}
                      </span>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </aside>
        )}

        <div className="assets-detail">
          {selectedAsset ? (
            <article className="asset-detail">
              <header className="asset-detail__header">
                <h3>{selectedAsset.originalFilename}</h3>
                <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
                  <span className={`status-badge status-badge--${selectedAsset.status}`}>{selectedAsset.status.toUpperCase()}</span>
                  <AssetReviewBadge asset={selectedAsset} />
                  <button
                    className="btn btn--danger asset-detail__delete"
                    type="button"
                    disabled={deleting}
                    title={selectedAsset.approvalStatus === "approved" ? "Approved asset — deleting also removes its approval" : "Permanently delete this asset and its files"}
                    onClick={() => void handleDelete(selectedAsset)}
                  >
                    {deleting ? "Deleting..." : "Delete"}
                  </button>
                </div>
              </header>

              <div className="asset-detail__preview">
                {selectedPreviewKind === "model3d" && selectedAsset ? (
                  <div className="asset-preview asset-preview--model3d">
                    <Model3dViewer assetId={selectedAsset.assetId} presetView="perspective" />
                  </div>
                ) : selectedPreviewKind === "video" ? (
                  <AssetVideoPreview key={selectedAsset.assetId} assetId={selectedAsset.assetId} />
                ) : previewLoading ? (
                  <div className="asset-preview asset-preview--loading">
                    <span>Loading preview...</span>
                  </div>
                ) : previewData ? (
                  <img
                    src={previewData}
                    alt={selectedAsset.originalFilename}
                    className="asset-preview-image"
                    style={selectedAsset.imageWidth && selectedAsset.imageHeight ? { aspectRatio: `${selectedAsset.imageWidth} / ${selectedAsset.imageHeight}` } : undefined}
                  />
                ) : (
                  <div className="asset-preview asset-preview--missing">
                    <span>
                      {selectedAsset.managedMasterExists === false
                        ? "Master file is missing from disk — the preview cannot be shown."
                        : selectedAsset.mediaKind === "video"
                          ? "Video preview unavailable"
                          : "Preview unavailable"}
                    </span>
                  </div>
                )}
              </div>

              <dl className="asset-metadata">
                <div className="metadata-row">
                  <dt>Asset ID</dt>
                  <dd className="metadata-value--mono">{selectedAsset.assetId}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Original Filename</dt>
                  <dd>{selectedAsset.originalFilename}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Media Kind</dt>
                  <dd>{selectedAsset.mediaKind === "video" ? "Video" : selectedAsset.mediaKind === "image" ? "Image" : selectedAsset.mediaKind === "model3d" ? "Model 3D" : "Unknown"}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Format</dt>
                  <dd>{selectedAsset.mediaKind === "model3d" ? formatModel3dAssetFormat(selectedAsset) : selectedAsset.mediaKind === "video" ? selectedAsset.mediaContainer || selectedAsset.mediaFormat || "Unknown" : selectedAsset.imageFormat || "Unknown"}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Dimensions</dt>
                  <dd>{(selectedAsset.mediaWidth ?? selectedAsset.imageWidth) && (selectedAsset.mediaHeight ?? selectedAsset.imageHeight) ? `${selectedAsset.mediaWidth ?? selectedAsset.imageWidth} × ${selectedAsset.mediaHeight ?? selectedAsset.imageHeight}` : "Unknown"}</dd>
                </div>
                {selectedAsset.mediaKind === "image" && <div className="metadata-row"><dt>Alpha Channel</dt><dd>{selectedAsset.hasAlpha ? "Yes" : "No"}</dd></div>}
                {selectedAsset.mediaKind === "video" && <>
                  <div className="metadata-row"><dt>Duration</dt><dd>{selectedAsset.durationMs != null ? `${(selectedAsset.durationMs / 1000).toFixed(2)} seconds` : "Unknown"}</dd></div>
                  <div className="metadata-row"><dt>FPS</dt><dd>{selectedAsset.fpsNumerator != null && selectedAsset.fpsDenominator ? (selectedAsset.fpsNumerator / selectedAsset.fpsDenominator).toFixed(2) : "Unknown"}</dd></div>
                  <div className="metadata-row"><dt>Codec</dt><dd>{selectedAsset.codec || "Unknown"}</dd></div>
                  <div className="metadata-row"><dt>Validation</dt><dd>{selectedAsset.validationLevel || "Unknown"}</dd></div>
                </>}
                {selectedAsset.mediaKind === "model3d" && <>
                  <div className="metadata-row"><dt>Metadata Schema</dt><dd>{selectedAsset.modelMetadataSchemaVersion === 1 ? "1" : selectedAsset.modelMetadataSchemaVersion == null ? "Unknown" : `Unsupported (${selectedAsset.modelMetadataSchemaVersion})`}</dd></div>
                  <div className="metadata-row"><dt>glTF Version</dt><dd>{selectedModelMetadata?.gltfVersion || "Unknown"}</dd></div>
                  <div className="metadata-row"><dt>Vertices</dt><dd>{formatModel3dCount(selectedModelMetadata?.vertexCount)}</dd></div>
                  <div className="metadata-row"><dt>Triangles</dt><dd>{formatModel3dCount(selectedModelMetadata?.triangleCount)}</dd></div>
                  <div className="metadata-row"><dt>Meshes</dt><dd>{formatModel3dCount(selectedModelMetadata?.meshCount)}</dd></div>
                  <div className="metadata-row"><dt>Primitives</dt><dd>{formatModel3dCount(selectedModelMetadata?.primitiveCount)}</dd></div>
                  <div className="metadata-row"><dt>Materials</dt><dd>{formatModel3dCount(selectedModelMetadata?.materialCount)}</dd></div>
                  <div className="metadata-row"><dt>Textures</dt><dd>{formatModel3dCount(selectedModelMetadata?.textureCount)}</dd></div>
                  <div className="metadata-row"><dt>Animations</dt><dd>{formatModel3dCount(selectedModelMetadata?.animationCount)}</dd></div>
                  <div className="metadata-row"><dt>Skin</dt><dd>{selectedModelMetadata ? selectedModelMetadata.hasSkin ? "Yes" : "No" : "Unknown"}</dd></div>
                  <div className="metadata-row"><dt>Bounds Min</dt><dd>{formatModel3dBounds(selectedModelMetadata?.boundsMin)}</dd></div>
                  <div className="metadata-row"><dt>Bounds Max</dt><dd>{formatModel3dBounds(selectedModelMetadata?.boundsMax)}</dd></div>
                  <div className="metadata-row"><dt>Validation</dt><dd>{selectedAsset.validationLevel || "Unknown"}</dd></div>
                </>}
                <div className="metadata-row">
                  <dt>File Size</dt>
                  <dd>{formatFileSize(selectedAsset.fileSize)}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Checksum (SHA-256)</dt>
                  <dd className="metadata-value--mono">{selectedAsset.checksum}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Imported</dt>
                  <dd>{formatTimestamp(selectedAsset.importedAtMs)}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Master Path</dt>
                  <dd className="metadata-value--mono metadata-value--path">{selectedAsset.managedMasterPath}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Master File</dt>
                  <dd className={selectedAsset.managedMasterExists === false ? "metadata-value--missing" : undefined}>
                    {selectedAsset.managedMasterExists === false
                      ? "Missing — the file was moved or deleted outside Nexora. The record is kept so its history stays readable."
                      : "Present on disk"}
                  </dd>
                </div>
                <div className="metadata-row">
                  <dt>Review</dt>
                  <dd>{selectedReview.label || "Not reviewed yet"}</dd>
                </div>
                <div className="metadata-row">
                  <dt>Source</dt>
                  <dd>{describeAssetOrigin(selectedAsset)}</dd>
                </div>
                {selectedAsset.provenancePrompt && (
                  <div className="metadata-row">
                    <dt>Prompt</dt>
                    <dd>{selectedAsset.provenancePrompt}</dd>
                  </div>
                )}
                {selectedDelivery && (
                  <div className="metadata-row">
                    <dt>Delivery</dt>
                    <dd>{selectedDelivery}</dd>
                  </div>
                )}
              </dl>

              <section className="asset-deliveries" aria-label="Engine delivery history">
                <h4>Engine delivery</h4>
                {deliveriesError ? (
                  <p className="asset-deliveries__note">{deliveriesError}</p>
                ) : deliveries === null ? (
                  <p className="asset-deliveries__note">Reading delivery history…</p>
                ) : deliveries.length === 0 ? (
                  <p className="asset-deliveries__note">
                    This asset has not been exported to a game engine. Approved 3D assets are
                    delivered from the 3D review stage.
                  </p>
                ) : (
                  <ul className="asset-deliveries__list">
                    {deliveries.map((delivery) => {
                      const presentation = presentDeliveryStatus(delivery.status);
                      return (
                        <li
                          key={delivery.deliveryId}
                          className={`asset-delivery asset-delivery--${presentation.tone}`}
                        >
                          <div className="asset-delivery__head">
                            <span className="asset-delivery__target">{delivery.target}</span>
                            <span
                              className={`status-badge status-badge--${deliveryBadgeClass(presentation.tone)}`}
                            >
                              {presentation.label.toUpperCase()}
                            </span>
                            <span className="asset-delivery__revision">
                              Revision {delivery.revision}
                            </span>
                          </div>
                          <p className="asset-delivery__path" title={describeDeliveryDestination(delivery)}>
                            {describeDeliveryDestination(delivery)}
                          </p>
                          <p className="asset-delivery__note">{presentation.detail}</p>
                          {delivery.prefabPath && (
                            <p className="asset-delivery__file">Prefab: {delivery.prefabPath}</p>
                          )}
                          {delivery.importedAssetPath && (
                            <p className="asset-delivery__file">
                              Imported file: {delivery.importedAssetPath}
                            </p>
                          )}
                          {delivery.errorMessage && (
                            <p className="asset-delivery__error">{delivery.errorMessage}</p>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                )}
              </section>
            </article>
          ) : (
            <div className="empty-state empty-state--detail">
              <div className="empty-state__glyph">IMG</div>
              <h3>Select an asset</h3>
              <p>Choose an asset from the list to view its details and preview.</p>
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
