import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";
import { ApiError, api } from "./api";
import { useConfirm } from "./ConfirmDialog";
import type { ApiProductSummary, RouteSpec } from "./types";

export type ProductCreateMode = "manual" | "openapi";

type ProductCreateDialogProps = {
  namespace: string;
  gateway: string;
  initialMode: ProductCreateMode;
  savedRoutes: RouteSpec[];
  savedUpstreams: string[];
  products: ApiProductSummary[];
  canPublish: boolean;
  dirtyDraft: boolean;
  onClose: () => void;
  onCreated: (
    product: ApiProductSummary,
    message: string,
    options: { imported: boolean },
  ) => void | Promise<void>;
  onSaveDraft: () => Promise<boolean>;
  onGoToRoutes: () => void;
};

type FieldErrors = Record<string, string>;

const MAX_SPEC_BYTES = 512 * 1024;

function isDnsLabel(value: string): boolean {
  return (
    value.length > 0 &&
    value.length <= 63 &&
    !value.startsWith("-") &&
    !value.endsWith("-") &&
    /^[a-z0-9-]+$/.test(value)
  );
}

function slugify(value: string): string {
  return value
    .toLowerCase()
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 63)
    .replace(/-+$/g, "");
}

function normalizeApiVersion(raw: string): string | null {
  const value = raw.trim();
  if (!value) return null;

  const kube = /^v(\d+)(?:(alpha|beta|rc)(\d+))?$/.exec(value);
  if (kube) {
    if (kube[1].length > 1 && kube[1].startsWith("0")) return null;
    if (!kube[2]) return `v${Number(kube[1])}`;
    if (kube[3].length > 1 && kube[3].startsWith("0")) return null;
    const ordinal = Number(kube[3]);
    if (ordinal === 0) return null;
    return `v${Number(kube[1])}${kube[2]}${ordinal}`;
  }

  // Accept the same semver pre-release forms as the control plane:
  // 1, 1.2, 1.2.3, 2.0.0-beta.1, ...
  const dash = value.indexOf("-");
  const base = dash >= 0 ? value.slice(0, dash) : value;
  const pre = dash >= 0 ? value.slice(dash + 1) : null;
  const baseParts = base.split(".");
  if (!baseParts.length || !/^\d+$/.test(baseParts[0])) return null;
  if (baseParts.slice(1).some((part) => !/^\d+$/.test(part))) return null;

  const major = Number(baseParts[0]);
  if (!pre) return `v${major}`;

  const preParts = pre.split(".");
  if (
    preParts.length !== 2 ||
    !["alpha", "beta", "rc"].includes(preParts[0]) ||
    !/^\d+$/.test(preParts[1])
  ) {
    return null;
  }
  const ordinal = Number(preParts[1]);
  if (ordinal === 0) return null;
  return `v${major}${preParts[0]}${ordinal}`;
}

function routeMatchesVersion(pathPrefix: string, version: string): boolean {
  const path = pathPrefix.trim().replace(/\/+$/, "");
  const prefix = `/${version}`;
  return path === prefix || path.startsWith(`${prefix}/`);
}

function isHttpUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return url.protocol === "http:" || url.protocol === "https:";
  } catch {
    return false;
  }
}

function productFamily(product: ApiProductSummary): string {
  return product.family?.trim() || product.name;
}

function splitList(value: string): string[] {
  return value
    .split(",")
    .map((item) => item.trim())
    .filter(Boolean);
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

function mapApiError(err: unknown): { message: string; field?: string } {
  if (err instanceof ApiError) {
    const details = err.details as
      | { errors?: Array<{ path: string; message: string }> }
      | undefined;
    if (details?.errors?.length) {
      return {
        message: details.errors
          .map((issue) => `${issue.path}: ${issue.message}`)
          .join("\n"),
      };
    }
    const field =
      err.code === "product_exists"
        ? "name"
        : err.code === "version_exists"
          ? "version"
          : err.code === "route_exists"
            ? "routes"
            : undefined;
    return { message: err.message, field };
  }
  return { message: err instanceof Error ? err.message : String(err) };
}

function ProductField({
  label,
  help,
  error,
  children,
}: {
  label: string;
  help?: ReactNode;
  error?: string;
  children: ReactNode;
}) {
  return (
    <label className={`field product-create-field${error ? " invalid" : ""}`}>
      <span className="product-create-label">{label}</span>
      {children}
      {error ? (
        <span className="product-create-error">{error}</span>
      ) : (
        help && <span className="product-create-help">{help}</span>
      )}
    </label>
  );
}

function methodClass(method: string): string {
  return /^[A-Z]+$/.test(method)
    ? `method method-${method.toLowerCase()}`
    : "method method-other";
}

export default function ProductCreateDialog({
  namespace,
  gateway,
  initialMode,
  savedRoutes,
  savedUpstreams,
  products,
  canPublish,
  dirtyDraft,
  onClose,
  onCreated,
  onSaveDraft,
  onGoToRoutes,
}: ProductCreateDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleRef = useRef<HTMLInputElement>(null);
  const importNameRef = useRef<HTMLInputElement>(null);
  const errorRef = useRef<HTMLDivElement>(null);
  const { confirm } = useConfirm();

  const [mode, setMode] = useState<ProductCreateMode>(initialMode);
  const [title, setTitle] = useState("");
  const [name, setName] = useState("");
  const [nameTouched, setNameTouched] = useState(false);
  const [version, setVersion] = useState("v1");
  const [family, setFamily] = useState("");
  const [description, setDescription] = useState("");
  const [docsUrl, setDocsUrl] = useState("");
  const [selectedRoutes, setSelectedRoutes] = useState<string[]>([]);
  const [routeQuery, setRouteQuery] = useState("");
  const [listed, setListed] = useState(true);

  const [spec, setSpec] = useState("");
  const [specFileLabel, setSpecFileLabel] = useState("");
  const [importName, setImportName] = useState("");
  const [importFamily, setImportFamily] = useState("");
  const [importTitle, setImportTitle] = useState("");
  const [importHost, setImportHost] = useState("");
  const [importUpstream, setImportUpstream] = useState(
    savedUpstreams[0] ?? "",
  );
  const [importPolicies, setImportPolicies] = useState("");

  const [busy, setBusy] = useState(false);
  const [savingDraft, setSavingDraft] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [error, setError] = useState("");
  const [savedNotice, setSavedNotice] = useState("");
  const [fieldErrors, setFieldErrors] = useState<FieldErrors>({});
  const [showErrors, setShowErrors] = useState(false);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const timer = window.setTimeout(() => {
      (initialMode === "manual"
        ? titleRef.current
        : importNameRef.current
      )?.focus();
    }, 30);
    return () => {
      window.clearTimeout(timer);
      if (dialog.open) dialog.close();
      document.body.style.overflow = previousOverflow;
    };
  }, [initialMode]);

  useEffect(() => {
    (mode === "manual" ? titleRef.current : importNameRef.current)?.focus();
  }, [mode]);

  useEffect(() => {
    if (!savedUpstreams.includes(importUpstream)) {
      setImportUpstream(savedUpstreams[0] ?? "");
    }
  }, [savedUpstreams, importUpstream]);

  const trimmedName = name.trim();
  const trimmedVersion = version.trim();
  const normalizedVersion = normalizeApiVersion(trimmedVersion);
  const familyName = family.trim() || trimmedName;
  const versionConflict =
    Boolean(normalizedVersion && familyName) &&
    products.some(
      (product) =>
        productFamily(product) === familyName &&
        product.version === normalizedVersion,
    );

  const compatibleRouteIds = useMemo(() => {
    if (!normalizedVersion) return new Set(savedRoutes.map((route) => route.id));
    return new Set(
      savedRoutes
        .filter((route) => routeMatchesVersion(route.pathPrefix, normalizedVersion))
        .map((route) => route.id),
    );
  }, [savedRoutes, normalizedVersion]);

  useEffect(() => {
    if (!normalizedVersion) return;
    setSelectedRoutes((current) =>
      current.filter((id) => compatibleRouteIds.has(id)),
    );
  }, [normalizedVersion, compatibleRouteIds]);

  const selectedValidRoutes = selectedRoutes.filter((id) =>
    compatibleRouteIds.has(id),
  );

  const routeUsage = useMemo(() => {
    const usage = new Map<string, string>();
    for (const product of products) {
      for (const id of product.routes) {
        if (!usage.has(id)) usage.set(id, product.title || product.name);
      }
    }
    return usage;
  }, [products]);

  const familyOptions = useMemo(
    () =>
      [
        ...new Set(
          products.map((product) => product.family?.trim() || product.name),
        ),
      ].sort((left, right) => left.localeCompare(right)),
    [products],
  );

  const filteredGroups = useMemo(() => {
    const query = routeQuery.trim().toLowerCase();
    const groups = new Map<string, RouteSpec[]>();
    for (const route of savedRoutes) {
      const haystack = [
        route.id,
        route.host ?? "",
        route.pathPrefix,
        route.upstream,
        route.methods.join(" "),
      ]
        .join(" ")
        .toLowerCase();
      if (query && !haystack.includes(query)) continue;
      const host = route.host?.trim() || "Any host";
      const bucket = groups.get(host) ?? [];
      bucket.push(route);
      groups.set(host, bucket);
    }
    return [...groups.entries()].sort(([left], [right]) =>
      left.localeCompare(right),
    );
  }, [savedRoutes, routeQuery]);

  const visibleSelectableRouteIds = filteredGroups
    .flatMap(([, routes]) => routes)
    .map((route) => route.id)
    .filter((id) => compatibleRouteIds.has(id));

  const specBytes = useMemo(
    () => new TextEncoder().encode(spec).length,
    [spec],
  );

  const manualErrors: FieldErrors = {};
  if (!trimmedName) {
    manualErrors.name = "Choose a name for the product.";
  } else if (!isDnsLabel(trimmedName)) {
    manualErrors.name =
      "Use lowercase letters, digits, and hyphens; 1–63 characters, no leading or trailing hyphen.";
  } else if (products.some((product) => product.name === trimmedName)) {
    manualErrors.name = `A product named “${trimmedName}” already exists.`;
  }
  if (!trimmedVersion) {
    manualErrors.version = "Choose a version.";
  } else if (!normalizedVersion) {
    manualErrors.version =
      "Use v1, v1beta2, v2alpha1, or a semver pre-release such as 2.0.0-beta.1.";
  } else if (versionConflict) {
    manualErrors.version = `Family ${familyName} already has a ${normalizedVersion} product.`;
  }
  if (savedRoutes.length === 0) {
    manualErrors.routes = "This gateway has no saved routes yet.";
  } else if (selectedValidRoutes.length === 0) {
    manualErrors.routes = "Select at least one route for this product.";
  }
  if (docsUrl.trim() && !isHttpUrl(docsUrl.trim())) {
    manualErrors.docsUrl = "Use an http:// or https:// URL.";
  }

  const importErrors: FieldErrors = {};
  const importTrimmedName = importName.trim();
  if (!importTrimmedName) {
    importErrors.name = "Choose a name for the product.";
  } else if (!isDnsLabel(importTrimmedName)) {
    importErrors.name =
      "Use lowercase letters, digits, and hyphens; 1–63 characters, no leading or trailing hyphen.";
  } else if (products.some((product) => product.name === importTrimmedName)) {
    importErrors.name = `A product named “${importTrimmedName}” already exists.`;
  }
  if (savedUpstreams.length === 0) {
    importErrors.upstream = "This gateway has no saved upstreams yet.";
  } else if (!importUpstream) {
    importErrors.upstream = "Choose an upstream.";
  }
  if (!spec.trim()) {
    importErrors.spec = "Paste or choose an OpenAPI document.";
  } else if (specBytes > MAX_SPEC_BYTES) {
    importErrors.spec = `The spec is ${formatBytes(specBytes)}; the limit is ${formatBytes(MAX_SPEC_BYTES)}.`;
  }
  if (dirtyDraft) {
    importErrors.gateway =
      "Save the gateway draft before importing so your latest changes are not discarded.";
  }

  const errors = mode === "manual" ? manualErrors : importErrors;
  const manualValid = Object.keys(manualErrors).length === 0;
  const importValid =
    Object.keys(importErrors).length === 0 && !dirtyDraft;
  const canSubmit =
    canPublish && (mode === "manual" ? manualValid : importValid);
  const visibleErrors = showErrors ? errors : {};
  const fieldError = (field: string): string | undefined =>
    visibleErrors[field] ?? fieldErrors[field];

  const manualHasInput = Boolean(
    title.trim() ||
      name.trim() ||
      family.trim() ||
      description.trim() ||
      docsUrl.trim() ||
      version.trim() !== "v1" ||
      selectedRoutes.length > 0 ||
      !listed,
  );
  const importHasInput = Boolean(
    spec.trim() ||
      importName.trim() ||
      importFamily.trim() ||
      importTitle.trim() ||
      importHost.trim() ||
      importPolicies.trim() ||
      importUpstream !== (savedUpstreams[0] ?? "") ||
      !listed,
  );
  const hasInput = manualHasInput || importHasInput;

  useEffect(() => {
    setError("");
    setFieldErrors({});
  }, [
    mode,
    name,
    title,
    version,
    family,
    description,
    docsUrl,
    selectedRoutes,
    importName,
    importFamily,
    importTitle,
    importHost,
    importUpstream,
    importPolicies,
    spec,
  ]);

  async function confirmDiscard(): Promise<boolean> {
    if (!hasInput) return true;
    return confirm({
      title: "Discard this product?",
      description: "Your unsaved product details will be lost.",
      confirmLabel: "Discard",
      tone: "danger",
    });
  }

  async function requestClose() {
    if (busy || savingDraft) return;
    if (!(await confirmDiscard())) return;
    onClose();
  }

  async function goToRoutes() {
    if (busy || savingDraft) return;
    if (!(await confirmDiscard())) return;
    onGoToRoutes();
  }

  function changeTitle(value: string) {
    setTitle(value);
    if (!nameTouched) setName(slugify(value));
  }

  function toggleRoute(id: string) {
    if (!compatibleRouteIds.has(id)) return;
    setSelectedRoutes((current) =>
      current.includes(id)
        ? current.filter((route) => route !== id)
        : [...current, id].sort(),
    );
  }

  function selectAllVisible() {
    const allSelected =
      visibleSelectableRouteIds.length > 0 &&
      visibleSelectableRouteIds.every((id) => selectedRoutes.includes(id));
    setSelectedRoutes((current) =>
      allSelected
        ? current.filter((id) => !visibleSelectableRouteIds.includes(id))
        : [
            ...new Set([...current, ...visibleSelectableRouteIds]),
          ].sort(),
    );
  }

  async function readSpecFile(file: File | undefined) {
    if (!file) return;
    if (file.size > MAX_SPEC_BYTES) {
      setError(
        `That file is ${formatBytes(file.size)}; the limit is ${formatBytes(MAX_SPEC_BYTES)}.`,
      );
      return;
    }
    try {
      const text = await file.text();
      setSpec(text);
      setSpecFileLabel(`${file.name} · ${formatBytes(file.size)}`);
      setError("");
    } catch {
      setError("Could not read that file.");
    }
  }

  async function handleSaveDraft() {
    setSavingDraft(true);
    setError("");
    setSavedNotice("");
    try {
      const ok = await onSaveDraft();
      if (ok) {
        setSavedNotice("Draft saved. The latest routes and upstreams are now available.");
      } else {
        setError("Could not save the draft. Check the portal notice for details.");
      }
    } finally {
      setSavingDraft(false);
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || !canPublish) return;
    setShowErrors(true);
    setSavedNotice("");
    if (!canSubmit) {
      setError("");
      window.requestAnimationFrame(() => errorRef.current?.focus());
      return;
    }

    setBusy(true);
    setError("");
    setFieldErrors({});
    try {
      if (mode === "manual") {
        const product = await api.createProduct(namespace, {
          name: trimmedName,
          title: title.trim() || trimmedName,
          description: description.trim(),
          version: normalizedVersion ?? undefined,
          family: family.trim() || undefined,
          gateway,
          routes: selectedValidRoutes,
          docsUrl: docsUrl.trim(),
          state: "draft",
          listed,
        });
        await onCreated(
          product,
          `Product ${product.name} was created as a draft. Publish it when it is ready.`,
          { imported: false },
        );
      } else {
        const result = await api.importOpenApi(namespace, {
          gateway,
          upstream: importUpstream,
          name: importTrimmedName,
          family: importFamily.trim() || undefined,
          title: importTitle.trim() || undefined,
          host: importHost.trim() || undefined,
          policies: splitList(importPolicies),
          listed,
          spec,
        });
        const warningText = result.warnings.length
          ? ` Warnings: ${result.warnings.join(" ")}`
          : "";
        await onCreated(
          result.product,
          `Imported ${result.product.title}: ${result.operations} operation(s), ${result.routes.length} route(s). The product and gateway draft are not published yet.${warningText}`,
          { imported: true },
        );
      }
    } catch (err) {
      const mapped = mapApiError(err);
      setError(mapped.message);
      if (mapped.field) setFieldErrors({ [mapped.field]: mapped.message });
    } finally {
      setBusy(false);
    }
  }

  const summary =
    mode === "manual"
      ? `Draft · ${trimmedName || "unnamed"} · ${normalizedVersion ?? (trimmedVersion || "?")} · ${selectedValidRoutes.length} route${selectedValidRoutes.length === 1 ? "" : "s"}`
      : `Import · ${importTrimmedName || "unnamed"} · ${importUpstream || "no upstream"}`;

  return (
    <dialog
      ref={dialogRef}
      className="product-create-dialog"
      aria-labelledby="product-create-title"
      aria-describedby="product-create-subtitle"
      onCancel={(event) => {
        event.preventDefault();
        void requestClose();
      }}
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) void requestClose();
      }}
    >
      <form className="product-create-form" onSubmit={submit} noValidate>
        <div className="product-create-head">
          <div>
            <h2 id="product-create-title">New product</h2>
            <p id="product-create-subtitle" className="muted small">
              Create a draft API product. It is not visible to developers until
              you publish it.
            </p>
          </div>
          <button
            type="button"
            className="product-create-close"
            aria-label="Close"
            onClick={() => void requestClose()}
          >
            ×
          </button>
        </div>

        <div
          className="product-create-tabs"
          role="group"
          aria-label="Product creation mode"
        >
          <button
            type="button"
            aria-pressed={mode === "manual"}
            className={mode === "manual" ? "active" : ""}
            onClick={() => setMode("manual")}
          >
            From routes
          </button>
          <button
            type="button"
            aria-pressed={mode === "openapi"}
            className={mode === "openapi" ? "active" : ""}
            onClick={() => setMode("openapi")}
          >
            Import OpenAPI
          </button>
        </div>

        <div id="product-create-panel" className="product-create-body">
          {error && (
            <div
              ref={errorRef}
              className="notice error product-create-error-summary"
              role="alert"
              tabIndex={-1}
            >
              {error}
            </div>
          )}
          {!error && showErrors && Object.keys(visibleErrors).length > 0 && (
            <div
              ref={errorRef}
              className="notice error product-create-error-summary"
              role="alert"
              tabIndex={-1}
            >
              Review the highlighted fields before creating the product.
            </div>
          )}

          {savedNotice && (
            <div className="notice ok" role="status">
              {savedNotice}
            </div>
          )}

          {dirtyDraft && (
            <div className="product-create-hint">
              <div>
                <strong>Showing saved data.</strong>{" "}
                {mode === "openapi"
                  ? "Importing writes to the saved gateway bundle and reloads it. Save your draft first."
                  : "Recent route changes are not selectable until the draft is saved."}
              </div>
              <button
                type="button"
                className="link"
                onClick={() => void handleSaveDraft()}
                disabled={savingDraft}
              >
                {savingDraft ? "Saving…" : "Save draft"}
              </button>
            </div>
          )}

          {mode === "manual" ? (
            <>
              <section
                className="product-create-section"
                aria-labelledby="product-create-basics"
              >
                <h3 id="product-create-basics">Basics</h3>
                <div className="product-create-grid">
                  <ProductField
                    label="Title"
                    help="Shown to developers. Defaults to the name."
                  >
                    <input
                      ref={titleRef}
                      value={title}
                      placeholder="Weather API"
                      autoComplete="off"
                      onChange={(event) => changeTitle(event.target.value)}
                    />
                  </ProductField>

                  <ProductField
                    label="Name"
                    help="Used in URLs and links. Lowercase letters, digits, and hyphens."
                    error={fieldError("name")}
                  >
                    <input
                      value={name}
                      placeholder="weather-api"
                      autoComplete="off"
                      spellCheck={false}
                      aria-invalid={Boolean(fieldError("name"))}
                      onChange={(event) => {
                        setNameTouched(true);
                        setName(event.target.value);
                      }}
                      onBlur={() => {
                        const suggested = slugify(name);
                        if (suggested && suggested !== name) setName(suggested);
                      }}
                    />
                  </ProductField>

                  <ProductField
                    label="Version"
                    help={
                      normalizedVersion && normalizedVersion !== trimmedVersion
                        ? `Normalized to ${normalizedVersion}. Routes must start with /${normalizedVersion}.`
                        : `Routes must start with /${normalizedVersion ?? "v1"}.`
                    }
                    error={fieldError("version")}
                  >
                    <input
                      value={version}
                      placeholder="v1, v1beta2, v2alpha1"
                      autoComplete="off"
                      spellCheck={false}
                      aria-invalid={Boolean(fieldError("version"))}
                      onChange={(event) => setVersion(event.target.value)}
                    />
                  </ProductField>

                  <ProductField
                    label="Family"
                    help="Groups versions of the same API. Defaults to the name."
                  >
                    <input
                      list="product-create-families"
                      value={family}
                      placeholder="weather-api"
                      autoComplete="off"
                      onChange={(event) => setFamily(event.target.value)}
                    />
                    <datalist id="product-create-families">
                      {familyOptions.map((value) => (
                        <option key={value} value={value} />
                      ))}
                    </datalist>
                  </ProductField>

                  <ProductField
                    label="Docs URL"
                    help="Optional. Link to guides or reference docs."
                    error={fieldError("docsUrl")}
                  >
                    <input
                      value={docsUrl}
                      placeholder="https://docs.example.com/weather"
                      autoComplete="off"
                      spellCheck={false}
                      aria-invalid={Boolean(fieldError("docsUrl"))}
                      onChange={(event) => setDocsUrl(event.target.value)}
                    />
                  </ProductField>
                </div>

                <ProductField
                  label="Description"
                  help="What this API does and who it is for."
                >
                  <textarea
                    rows={3}
                    value={description}
                    placeholder="Current conditions, forecasts, and alerts."
                    onChange={(event) => setDescription(event.target.value)}
                  />
                </ProductField>
              </section>

              <section
                className="product-create-section"
                aria-labelledby="product-create-routes"
              >
                <div className="product-create-section-head">
                  <div>
                    <h3 id="product-create-routes">Routes</h3>
                    <p className="muted small">
                      Select the saved routes that belong to this product.
                      {normalizedVersion
                        ? ` Only routes under /${normalizedVersion} can be used.`
                        : ""}
                    </p>
                  </div>
                  <span className="product-create-count">
                    {selectedValidRoutes.length} selected
                  </span>
                </div>

                {savedRoutes.length === 0 ? (
                  <div className="product-create-empty">
                    <p>
                      This gateway has no saved routes yet. Add routes and save
                      the draft first.
                    </p>
                    <button
                      type="button"
                      className="link"
                      onClick={() => void goToRoutes()}
                    >
                      Go to Routes
                    </button>
                  </div>
                ) : (
                  <>
                    <div className="product-create-route-tools">
                      <input
                        type="search"
                        value={routeQuery}
                        placeholder="Filter by path, host, method, or ID"
                        aria-label="Filter routes"
                        onChange={(event) => setRouteQuery(event.target.value)}
                      />
                      <button
                        type="button"
                        className="link"
                        onClick={selectAllVisible}
                        disabled={visibleSelectableRouteIds.length === 0}
                      >
                        Select all visible
                      </button>
                      <button
                        type="button"
                        className="link"
                        onClick={() => setSelectedRoutes([])}
                        disabled={selectedRoutes.length === 0}
                      >
                        Clear
                      </button>
                    </div>

                    {fieldError("routes") && (
                      <div className="product-create-error" role="alert">
                        {fieldError("routes")}
                      </div>
                    )}

                    {filteredGroups.length === 0 ? (
                      <p className="muted small">No routes match this filter.</p>
                    ) : (
                      <div className="product-create-route-groups">
                        {filteredGroups.map(([host, routes]) => (
                          <div
                            key={host}
                            className="product-create-route-group"
                          >
                            <div className="product-create-route-group-head">
                              <span>{host}</span>
                              <span className="muted small">
                                {routes.length} route
                                {routes.length === 1 ? "" : "s"}
                              </span>
                            </div>
                            {routes.map((route) => {
                              const compatible = compatibleRouteIds.has(
                                route.id,
                              );
                              const selected = selectedRoutes.includes(
                                route.id,
                              );
                              const usedBy = routeUsage.get(route.id);
                              return (
                                <label
                                  key={route.id}
                                  className={`product-create-route${selected ? " selected" : ""}${compatible ? "" : " disabled"}`}
                                >
                                  <input
                                    type="checkbox"
                                    checked={selected}
                                    disabled={!compatible}
                                    onChange={() => toggleRoute(route.id)}
                                  />
                                  <span className="product-create-route-main">
                                    <span className="product-create-route-top">
                                      <span className="methods">
                                        {route.methods.length === 0 ? (
                                          <span className="method method-any">
                                            ANY
                                          </span>
                                        ) : (
                                          route.methods.map((method) => (
                                            <span
                                              key={method}
                                              className={methodClass(method)}
                                            >
                                              {method}
                                            </span>
                                          ))
                                        )}
                                      </span>
                                      <code className="product-create-route-path">
                                        {route.pathPrefix || "/"}
                                      </code>
                                      {route.exact && (
                                        <span className="record-badge">
                                          exact
                                        </span>
                                      )}
                                    </span>
                                    <span className="product-create-route-meta">
                                      {route.host
                                        ? `host ${route.host}`
                                        : "any host"}{" "}
                                      · upstream {route.upstream} · {route.id}
                                    </span>
                                    {usedBy && (
                                      <span className="product-create-route-used">
                                        Also in {usedBy}
                                      </span>
                                    )}
                                    {!compatible && (
                                      <span className="product-create-route-used">
                                        Outside /{normalizedVersion}
                                      </span>
                                    )}
                                  </span>
                                </label>
                              );
                            })}
                          </div>
                        ))}
                      </div>
                    )}
                  </>
                )}

                <label className="check product-create-listed">
                  <input
                    type="checkbox"
                    checked={listed}
                    onChange={(event) => setListed(event.target.checked)}
                  />
                  List in the developer portal when published
                </label>
              </section>
            </>
          ) : (
            <>
              <section
                className="product-create-section"
                aria-labelledby="product-create-spec"
              >
                <div className="product-create-section-head">
                  <div>
                    <h3 id="product-create-spec">OpenAPI document</h3>
                    <p className="muted small">
                      Paste a spec or choose a file. The importer creates draft
                      routes and a draft product.
                    </p>
                  </div>
                  <span className="product-create-count">
                    {spec ? formatBytes(specBytes) : "No file"}
                  </span>
                </div>

                <div
                  className={`product-create-drop${dragging ? " dragging" : ""}`}
                  onDragOver={(event) => {
                    event.preventDefault();
                    setDragging(true);
                  }}
                  onDragLeave={() => setDragging(false)}
                  onDrop={(event) => {
                    event.preventDefault();
                    setDragging(false);
                    void readSpecFile(event.dataTransfer.files?.[0]);
                  }}
                >
                  <div>
                    <strong>{specFileLabel || "Drop an OpenAPI file here"}</strong>
                    <span className="muted small">
                      YAML or JSON, up to {formatBytes(MAX_SPEC_BYTES)}
                    </span>
                  </div>
                  <input
                    type="file"
                    accept=".yaml,.yml,.json,application/json,application/yaml,text/yaml"
                    onChange={(event) => {
                      void readSpecFile(event.target.files?.[0]);
                      event.target.value = "";
                    }}
                  />
                </div>

                <ProductField
                  label="Spec"
                  help="Paste OpenAPI 3.x JSON or YAML."
                  error={fieldError("spec")}
                >
                  <textarea
                    className="policy-editor"
                    spellCheck={false}
                    value={spec}
                    placeholder="Paste OpenAPI 3.x JSON or YAML here"
                    aria-invalid={Boolean(fieldError("spec"))}
                    onChange={(event) => {
                      setSpec(event.target.value);
                      setSpecFileLabel("");
                    }}
                  />
                </ProductField>
              </section>

              <section
                className="product-create-section"
                aria-labelledby="product-create-import-details"
              >
                <h3 id="product-create-import-details">Product details</h3>
                <div className="product-create-grid">
                  <ProductField
                    label="Name"
                    help="Used in URLs and links. Lowercase letters, digits, and hyphens."
                    error={fieldError("name")}
                  >
                    <input
                      ref={importNameRef}
                      value={importName}
                      placeholder="weather-api"
                      autoComplete="off"
                      spellCheck={false}
                      aria-invalid={Boolean(fieldError("name"))}
                      onChange={(event) => setImportName(event.target.value)}
                    />
                  </ProductField>

                  <ProductField
                    label="Family"
                    help="Defaults to the product name."
                  >
                    <input
                      list="product-create-import-families"
                      value={importFamily}
                      placeholder="weather-api"
                      autoComplete="off"
                      onChange={(event) => setImportFamily(event.target.value)}
                    />
                    <datalist id="product-create-import-families">
                      {familyOptions.map((value) => (
                        <option key={value} value={value} />
                      ))}
                    </datalist>
                  </ProductField>

                  <ProductField
                    label="Title override"
                    help="Optional. Defaults to the spec title."
                  >
                    <input
                      value={importTitle}
                      placeholder="from the spec"
                      autoComplete="off"
                      onChange={(event) => setImportTitle(event.target.value)}
                    />
                  </ProductField>

                  <ProductField
                    label="Host override"
                    help="Optional. Defaults to servers[0] in the spec."
                  >
                    <input
                      value={importHost}
                      placeholder="api.example.com"
                      autoComplete="off"
                      spellCheck={false}
                      onChange={(event) => setImportHost(event.target.value)}
                    />
                  </ProductField>

                  <ProductField
                    label="Upstream"
                    help="Saved upstreams from this gateway."
                    error={fieldError("upstream")}
                  >
                    <select
                      value={importUpstream}
                      aria-invalid={Boolean(fieldError("upstream"))}
                      onChange={(event) =>
                        setImportUpstream(event.target.value)
                      }
                      disabled={savedUpstreams.length === 0}
                    >
                      {savedUpstreams.length === 0 ? (
                        <option value="">No saved upstreams</option>
                      ) : (
                        savedUpstreams.map((id) => (
                          <option key={id} value={id}>
                            {id}
                          </option>
                        ))
                      )}
                    </select>
                  </ProductField>

                  <ProductField
                    label="Policies"
                    help="Comma-separated policy IDs to attach to imported routes."
                  >
                    <input
                      value={importPolicies}
                      placeholder="catalog-auth, burst"
                      autoComplete="off"
                      onChange={(event) =>
                        setImportPolicies(event.target.value)
                      }
                    />
                  </ProductField>
                </div>

                <label className="check product-create-listed">
                  <input
                    type="checkbox"
                    checked={listed}
                    onChange={(event) => setListed(event.target.checked)}
                  />
                  List in the developer portal when published
                </label>
              </section>
            </>
          )}
        </div>

        <div className="product-create-foot">
          <span className="product-create-summary">{summary}</span>
          <div className="product-create-actions">
            <button
              type="button"
              onClick={() => void requestClose()}
              disabled={busy || savingDraft}
            >
              Cancel
            </button>
            <button
              type="submit"
              className="primary"
              disabled={
                busy ||
                savingDraft ||
                !canPublish ||
                (mode === "openapi" && dirtyDraft)
              }
            >
              {busy
                ? mode === "manual"
                  ? "Creating…"
                  : "Importing…"
                : mode === "manual"
                  ? "Create draft"
                  : "Import as draft"}
            </button>
          </div>
        </div>
      </form>
    </dialog>
  );
}
