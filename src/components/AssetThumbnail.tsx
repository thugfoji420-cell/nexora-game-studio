import { useEffect, useRef, useState } from "react";
import { loadAssetThumbnail, presentThumbnailError } from "../services/assetThumbnails";

type AssetThumbnailProps = {
  assetId: string;
  mediaKind: string;
  alt: string;
  /** Known-missing master: show the missing state without a backend round trip. */
  missing?: boolean;
  /** Short fallback text for kinds without a generated thumbnail (3D, video). */
  glyph?: string;
  className?: string;
};

type ThumbnailState =
  | { status: "idle" | "loading" }
  | { status: "ready"; source: string }
  | { status: "error"; message: string };

/**
 * One bounded image preview for a library row or card.
 *
 * The request only happens once the element is near the viewport, so opening a
 * large library does not decode every master, and the backend serves a cached
 * small PNG rather than the full-resolution file.
 */
export function AssetThumbnail({
  assetId,
  mediaKind,
  alt,
  missing = false,
  glyph,
  className,
}: AssetThumbnailProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  const [state, setState] = useState<ThumbnailState>({ status: "idle" });

  const supported = mediaKind === "image" && !missing;

  useEffect(() => {
    if (!supported) return;
    const host = hostRef.current;
    if (!host || typeof IntersectionObserver === "undefined") {
      setVisible(true);
      return;
    }
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setVisible(true);
          observer.disconnect();
        }
      },
      { rootMargin: "240px" },
    );
    observer.observe(host);
    return () => observer.disconnect();
  }, [supported, assetId]);

  useEffect(() => {
    if (!visible || !supported) return;
    let cancelled = false;
    setState({ status: "loading" });
    loadAssetThumbnail(assetId)
      .then((source) => {
        if (!cancelled) setState({ status: "ready", source });
      })
      .catch((error: unknown) => {
        if (!cancelled) setState({ status: "error", message: presentThumbnailError(error) });
      });
    return () => {
      cancelled = true;
    };
  }, [visible, supported, assetId]);

  const fallback = missing ? "MISSING" : glyph ?? mediaKind.toUpperCase();

  return (
    <div
      ref={hostRef}
      className={`asset-thumb${missing ? " asset-thumb--missing" : ""}${className ? ` ${className}` : ""}`}
      title={state.status === "error" ? state.message : alt}
    >
      {state.status === "ready" ? (
        <img className="asset-thumb__image" src={state.source} alt={alt} loading="lazy" decoding="async" />
      ) : (
        <span className="asset-thumb__glyph">{state.status === "error" ? state.message : fallback}</span>
      )}
    </div>
  );
}
