import { useEffect, useRef, useState } from "react";

import { api, ApiError } from "./api";

type Props = {
  product: string;
  /** Required for the publisher view; ignored for the developer view. */
  namespace?: string;
  developer?: boolean;
  title?: string;
  onClose: () => void;
};

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

export default function SpecViewer({
  product,
  namespace,
  developer,
  title,
  onClose,
}: Props) {
  const [spec, setSpec] = useState("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [copied, setCopied] = useState(false);
  const closeRef = useRef<HTMLButtonElement>(null);
  const onCloseRef = useRef(onClose);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError("");
    setSpec("");

    const load =
      developer || !namespace
        ? api.meProductOpenApi(product)
        : api.productOpenApi(namespace, product);

    load
      .then((raw) => {
        if (cancelled) return;
        setSpec(raw);
        setLoading(false);
      })
      .catch((err) => {
        if (cancelled) return;
        setLoading(false);
        if (err instanceof ApiError && err.status === 401) {
          setError("Your session expired. Sign in again to view the spec.");
        } else {
          setError(err instanceof Error ? err.message : "could not load the spec");
        }
      });

    return () => {
      cancelled = true;
    };
  }, [product, namespace, developer]);

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    closeRef.current?.focus();
    const previous = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onCloseRef.current();
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      document.body.style.overflow = previous;
    };
  }, []);

  const isJson = spec.trimStart().startsWith("{");
  const extension = isJson ? "json" : "yaml";
  const contentType = isJson ? "application/json" : "application/yaml";
  const bytes = new TextEncoder().encode(spec).length;
  const filename = `${product}.openapi.${extension}`;

  function download() {
    const url = URL.createObjectURL(new Blob([spec], { type: contentType }));
    const link = document.createElement("a");
    link.href = url;
    link.download = filename;
    document.body.appendChild(link);
    link.click();
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function openInTab() {
    const url = URL.createObjectURL(new Blob([spec], { type: contentType }));
    const opened = window.open(url, "_blank", "noopener,noreferrer");
    if (!opened) {
      setNotice("The browser blocked the new tab. Use Download instead.");
      URL.revokeObjectURL(url);
      return;
    }
    window.setTimeout(() => URL.revokeObjectURL(url), 60_000);
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(spec);
    } catch {
      // Clipboard API needs a secure context and permission; fall back to the
      // legacy selection path before giving up.
      const area = document.createElement("textarea");
      area.value = spec;
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.appendChild(area);
      area.select();
      const copied = document.execCommand("copy");
      area.remove();
      if (!copied) {
        setNotice("Could not copy to the clipboard. Select the text manually.");
        return;
      }
    }
    setCopied(true);
    setNotice("");
    window.setTimeout(() => setCopied(false), 1500);
  }

  return (
    <div
      className="spec-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        className="spec-panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="spec-title"
      >
        <div className="spec-head">
          <div>
            <strong id="spec-title">{title ?? product} · raw OpenAPI</strong>
            <div className="spec-meta">
              {!loading && !error && (
                <>
                  <span className={`spec-format ${isJson ? "json" : "yaml"}`}>
                    {isJson ? "JSON" : "YAML"}
                  </span>
                  <span>{formatBytes(bytes)}</span>
                  <span className="mono">{product}</span>
                </>
              )}
            </div>
          </div>
          <button ref={closeRef} className="link" type="button" onClick={onClose}>
            Close
          </button>
        </div>

        <div className="spec-actions">
          <button type="button" onClick={copy} disabled={!spec}>
            {copied ? "Copied" : "Copy"}
          </button>
          <button type="button" onClick={download} disabled={!spec}>
            Download
          </button>
          <button type="button" onClick={openInTab} disabled={!spec}>
            Open in new tab
          </button>
        </div>

        {notice && <div className="notice error">{notice}</div>}

        {loading ? (
          <p className="muted">Loading spec…</p>
        ) : error ? (
          <div className="notice error">{error}</div>
        ) : (
          <pre className="spec-raw">{spec}</pre>
        )}
      </div>
    </div>
  );
}
