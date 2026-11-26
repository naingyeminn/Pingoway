import { useEffect, useState, type ReactNode } from "react";
import { ApiError, api, getToken, setToken } from "./api";
import {
  emptyBundle,
  newPolicy,
  newRoute,
  newUpstream,
  type GatewayDetail,
  type GatewaySummary,
  type Identity,
  type PolicySpec,
  type RouteSpec,
  type SpecBundle,
  type UpstreamSpec,
} from "./types";

const NAMESPACE = import.meta.env.VITE_NAMESPACE ?? "default";

type Tab = "routes" | "upstreams" | "policies";
type Notice = { kind: "idle" | "ok" | "error"; text: string };

export default function App() {
  const [gateways, setGateways] = useState<GatewaySummary[]>([]);
  const [selected, setSelected] = useState("");
  const [detail, setDetail] = useState<GatewayDetail | null>(null);
  const [bundle, setBundle] = useState<SpecBundle>(emptyBundle());
  const [tab, setTab] = useState<Tab>("routes");
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const [tokenValue, setTokenValue] = useState(getToken());
  const [unauthorized, setUnauthorized] = useState(false);
  const [identity, setIdentity] = useState<Identity | null>(null);
  const [message, setMessage] = useState("");
  const [newName, setNewName] = useState("edge");
  const [dirty, setDirty] = useState(false);

  const canEdit = identity?.roles.some(
    (role) => role === "editor" || role === "publisher",
  ) ?? false;
  const canPublish = identity?.roles.includes("publisher") ?? false;

  function report(err: unknown) {
    setUnauthorized(err instanceof ApiError && err.status === 401);
    setNotice({ kind: "error", text: describeError(err) });
  }

  function edit(next: SpecBundle) {
    setBundle(next);
    setDirty(true);
    setNotice({ kind: "idle", text: "" });
  }

  async function refresh() {
    try {
      const { items } = await api.listGateways(NAMESPACE);
      setUnauthorized(false);
      setGateways(items);
      setSelected((current) => current || items[0]?.name || "");
    } catch (err) {
      report(err);
    }
  }

  async function load(name: string) {
    if (!name) {
      setDetail(null);
      setBundle(emptyBundle());
      return;
    }
    try {
      const next = await api.getGateway(NAMESPACE, name);
      setUnauthorized(false);
      setDetail(next);
      setBundle(next.bundle ?? emptyBundle());
      setDirty(false);
    } catch (err) {
      report(err);
    }
  }

  async function loadIdentity() {
    try {
      setIdentity(await api.whoami());
    } catch (err) {
      setIdentity(null);
      report(err);
    }
  }

  useEffect(() => {
    // Re-authenticate (and reload the list) shortly after the token changes.
    const timer = setTimeout(() => {
      void loadIdentity();
      void refresh();
    }, 400);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tokenValue]);

  useEffect(() => {
    void load(selected);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected]);

  async function save() {
    if (!selected) return;
    setBusy(true);
    try {
      await api.saveDraft(NAMESPACE, selected, bundle);
      setDirty(false);
      setNotice({
        kind: "ok",
        text: "Draft saved. It is not serving traffic until you publish it.",
      });
      await refresh();
      await load(selected);
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  async function validate() {
    if (!selected) return;
    setBusy(true);
    try {
      const result = await api.validate(NAMESPACE, selected, bundle);
      setNotice({
        kind: "ok",
        text: `Valid: ${result.summary.routes} routes, ${result.summary.upstreams} upstreams, ${result.summary.policies} policies.`,
      });
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  async function publish() {
    if (!selected) return;
    if (!message.trim()) {
      setNotice({
        kind: "error",
        text: "Add a publish message so the revision explains itself later.",
      });
      return;
    }

    setBusy(true);
    try {
      await api.saveDraft(NAMESPACE, selected, bundle);
      const result = await api.publish(NAMESPACE, selected, message);
      setMessage("");
      setDirty(false);
      setNotice({
        kind: "ok",
        text: `Published ${result.revision} (${result.hash.slice(0, 12)}…). Data planes pick it up within seconds.`,
      });
      await refresh();
      await load(selected);
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  async function rollback(revision: string) {
    if (!selected) return;
    if (!window.confirm(`Serve ${revision} again?`)) return;

    setBusy(true);
    try {
      await api.rollback(NAMESPACE, selected, revision);
      setNotice({ kind: "ok", text: `Rolled back to ${revision}.` });
      await refresh();
      await load(selected);
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  async function create() {
    if (!newName.trim()) return;
    setBusy(true);
    try {
      await api.createGateway(NAMESPACE, newName.trim(), emptyBundle());
      setSelected(newName.trim());
      setNotice({ kind: "ok", text: `Gateway ${newName} created.` });
      await refresh();
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="app">
      <header className="topbar">
        <div className="brand">
          Pingoway <span>publisher</span>
        </div>
        <div className="meta">
          <span className="pill">namespace: {NAMESPACE}</span>
          <label className="inline">
            token
            <input
              type="password"
              value={tokenValue}
              placeholder="portal bearer token"
              onChange={(event) => {
                setTokenValue(event.target.value);
                setToken(event.target.value);
              }}
            />
          </label>
          <span className="pill">
            {identity
              ? `${identity.name} · ${identity.roles.join(", ") || "no roles"}`
              : "not authenticated"}
          </span>
        </div>
      </header>

      {unauthorized && (
        <div className="auth-banner">
          <strong>Not authorized.</strong> Paste the control-plane portal token into
          the <em>token</em> field (top right). In the kind deployment:
          <code>
            {"kubectl -n pingoway get secret control-plane -o jsonpath='{.data.portal-token}' | base64 -d"}
          </code>
        </div>
      )}

      <main className="layout">
        <aside className="sidebar">
          <h2>Gateways</h2>
          <ul className="gateway-list">
            {gateways.map((gateway) => (
              <li
                key={gateway.name}
                className={gateway.name === selected ? "active" : ""}
                onClick={() => setSelected(gateway.name)}
              >
                <span className="name">{gateway.name}</span>
                <span className={`phase phase-${(gateway.status.phase ?? "unknown").toLowerCase()}`}>
                  {gateway.status.phase ?? "Unknown"}
                </span>
                <span className="hash">
                  {gateway.status.snapshotHash?.slice(0, 10) ?? "—"}
                </span>
              </li>
            ))}
          </ul>

          <div className="create">
            <input
              value={newName}
              onChange={(event) => setNewName(event.target.value)}
              placeholder="new gateway name"
            />
            <button onClick={create} disabled={busy || !canPublish}>
              Add
            </button>
          </div>
        </aside>

        <section className="editor">
          {!detail ? (
            <div className="blank">
              Select a gateway, or create one, to start authoring routes.
            </div>
          ) : (
            <>
              <div className="statusbar">
                <div>
                  <span className={`phase phase-${(detail.gateway.status.phase ?? "unknown").toLowerCase()}`}>
                    {detail.gateway.status.phase ?? "Unknown"}
                  </span>
                  <span className="muted">
                    {detail.gateway.activeRevision ?? "no active revision"}
                  </span>
                  {dirty && <span className="dirty">unsaved draft</span>}
                </div>
                <div className="hash muted">
                  {detail.gateway.status.snapshotHash
                    ? `serving ${detail.gateway.status.snapshotHash.slice(0, 16)}…`
                    : "nothing served yet"}
                </div>
              </div>

              {detail.gateway.status.message && (
                <div className="notice error">{detail.gateway.status.message}</div>
              )}

              <nav className="tabs">
                {(["routes", "upstreams", "policies"] as Tab[]).map((name) => (
                  <button
                    key={name}
                    className={tab === name ? "active" : ""}
                    onClick={() => setTab(name)}
                  >
                    {name}
                    <span className="count">
                      {name === "routes"
                        ? bundle.routes.length
                        : name === "upstreams"
                          ? bundle.upstreams.length
                          : bundle.policies.length}
                    </span>
                  </button>
                ))}
              </nav>

              {tab === "routes" && <RoutesEditor bundle={bundle} onChange={edit} />}
              {tab === "upstreams" && <UpstreamsEditor bundle={bundle} onChange={edit} />}
              {tab === "policies" && <PoliciesEditor bundle={bundle} onChange={edit} />}

              <div className="actions">
                <button onClick={validate} disabled={busy || !canEdit}>
                  Validate
                </button>
                <button onClick={save} disabled={busy || !canEdit}>
                  Save draft
                </button>
              </div>

              {notice.text && <div className={`notice ${notice.kind}`}>{notice.text}</div>}
            </>
          )}
        </section>

        <aside className="publish-panel">
          <h2>Publish</h2>
          <p className="muted small">
            Publishing freezes the draft into an immutable revision and points the data
            plane fleet at it.
          </p>

          <label className="field">
            <span>Message</span>
            <input
              value={message}
              onChange={(event) => setMessage(event.target.value)}
              placeholder="e.g. add /v2/orders route"
            />
          </label>

          <button
            className="primary"
            onClick={publish}
            disabled={busy || !selected || !canPublish}
          >
            {busy ? "Working…" : "Publish revision"}
          </button>
          {!canPublish && (
            <p className="muted small">
              Publishing needs a token with the <code>publisher</code> role.
            </p>
          )}

          <h3>History</h3>
          <ol className="revisions">
            {(detail?.revisions ?? []).map((revision) => {
              const active = revision.name === detail?.gateway.activeRevision;
              return (
                <li key={revision.name} className={active ? "active" : ""}>
                  <div className="revision-head">
                    <code>{revision.name}</code>
                    {active && <span className="badge">serving</span>}
                  </div>
                  <div className="muted small">
                    {revision.author || "unknown"} · {formatTime(revision.createdAt)}
                  </div>
                  {revision.message && <div className="small">{revision.message}</div>}
                  <div className="muted small mono">{revision.hash.slice(0, 16)}…</div>
                  {!active && (
                    <button
                      className="link"
                      onClick={() => rollback(revision.name)}
                      disabled={busy || !canPublish}
                    >
                      roll back to this
                    </button>
                  )}
                </li>
              );
            })}
          </ol>
        </aside>
      </main>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Editors
// ---------------------------------------------------------------------------

function RoutesEditor({
  bundle,
  onChange,
}: {
  bundle: SpecBundle;
  onChange: (bundle: SpecBundle) => void;
}) {
  const update = (index: number, patch: Partial<RouteSpec>) => {
    onChange({
      ...bundle,
      routes: bundle.routes.map((route, i) => (i === index ? { ...route, ...patch } : route)),
    });
  };

  return (
    <div className="stack">
      {bundle.routes.map((route, index) => (
        <div className="card" key={`${route.id}-${index}`}>
          <div className="card-grid">
            <Field label="ID">
              <input
                value={route.id}
                onChange={(event) => update(index, { id: event.target.value })}
              />
            </Field>
            <Field label="Host">
              <input
                value={route.host ?? ""}
                placeholder="any host"
                onChange={(event) =>
                  update(index, { host: event.target.value || undefined })
                }
              />
            </Field>
            <Field label="Path prefix">
              <input
                value={route.pathPrefix}
                onChange={(event) => update(index, { pathPrefix: event.target.value })}
              />
            </Field>
            <Field label="Methods">
              <input
                value={route.methods.join(", ")}
                placeholder="any method"
                onChange={(event) =>
                  update(index, {
                    methods: splitList(event.target.value).map((m) => m.toUpperCase()),
                  })
                }
              />
            </Field>
            <Field label="Upstream">
              <select
                value={route.upstream}
                onChange={(event) => update(index, { upstream: event.target.value })}
              >
                {bundle.upstreams.map((upstream) => (
                  <option key={upstream.id} value={upstream.id}>
                    {upstream.id}
                  </option>
                ))}
                {bundle.upstreams.length === 0 && <option value="">define an upstream first</option>}
              </select>
            </Field>
            <Field label="Policies">
              <input
                value={route.policies.join(", ")}
                placeholder="policy ids"
                onChange={(event) =>
                  update(index, { policies: splitList(event.target.value) })
                }
              />
            </Field>
            <Field label="Priority">
              <input
                type="number"
                value={route.priority}
                onChange={(event) =>
                  update(index, { priority: Number(event.target.value) || 0 })
                }
              />
            </Field>
            <label className="check">
              <input
                type="checkbox"
                checked={route.stripPrefix}
                onChange={(event) => update(index, { stripPrefix: event.target.checked })}
              />
              strip prefix upstream
            </label>
          </div>
          <button
            className="danger"
            onClick={() =>
              onChange({ ...bundle, routes: bundle.routes.filter((_, i) => i !== index) })
            }
          >
            Remove route
          </button>
        </div>
      ))}

      <button
        className="add"
        onClick={() =>
          onChange({
            ...bundle,
            routes: [...bundle.routes, newRoute(bundle.upstreams[0]?.id ?? "")],
          })
        }
      >
        + Add route
      </button>
    </div>
  );
}

function UpstreamsEditor({
  bundle,
  onChange,
}: {
  bundle: SpecBundle;
  onChange: (bundle: SpecBundle) => void;
}) {
  const update = (index: number, patch: Partial<UpstreamSpec>) => {
    onChange({
      ...bundle,
      upstreams: bundle.upstreams.map((upstream, i) =>
        i === index ? { ...upstream, ...patch } : upstream,
      ),
    });
  };

  return (
    <div className="stack">
      {bundle.upstreams.map((upstream, index) => (
        <div className="card" key={`${upstream.id}-${index}`}>
          <div className="card-grid">
            <Field label="ID">
              <input
                value={upstream.id}
                onChange={(event) => update(index, { id: event.target.value })}
              />
            </Field>
            <Field label="Balancing">
              <select
                value={upstream.lb}
                onChange={(event) =>
                  update(index, { lb: event.target.value as UpstreamSpec["lb"] })
                }
              >
                <option value="round_robin">round robin</option>
                <option value="least_conn">least connections</option>
              </select>
            </Field>
            <label className="check">
              <input
                type="checkbox"
                checked={upstream.tls}
                onChange={(event) => update(index, { tls: event.target.checked })}
              />
              TLS to endpoints
            </label>
          </div>

          <div className="endpoints">
            {upstream.endpoints.map((endpoint, endpointIndex) => (
              <div className="endpoint-row" key={endpointIndex}>
                <input
                  value={endpoint.host}
                  placeholder="host"
                  onChange={(event) =>
                    update(index, {
                      endpoints: upstream.endpoints.map((item, i) =>
                        i === endpointIndex ? { ...item, host: event.target.value } : item,
                      ),
                    })
                  }
                />
                <input
                  type="number"
                  value={endpoint.port}
                  placeholder="port"
                  onChange={(event) =>
                    update(index, {
                      endpoints: upstream.endpoints.map((item, i) =>
                        i === endpointIndex
                          ? { ...item, port: Number(event.target.value) || 0 }
                          : item,
                      ),
                    })
                  }
                />
                <input
                  type="number"
                  value={endpoint.weight}
                  placeholder="weight"
                  onChange={(event) =>
                    update(index, {
                      endpoints: upstream.endpoints.map((item, i) =>
                        i === endpointIndex
                          ? { ...item, weight: Number(event.target.value) || 1 }
                          : item,
                      ),
                    })
                  }
                />
                <button
                  className="danger small"
                  onClick={() =>
                    update(index, {
                      endpoints: upstream.endpoints.filter((_, i) => i !== endpointIndex),
                    })
                  }
                >
                  ×
                </button>
              </div>
            ))}
            <button
              className="link"
              onClick={() =>
                update(index, {
                  endpoints: [
                    ...upstream.endpoints,
                    { host: "127.0.0.1", port: 9000, weight: 1 },
                  ],
                })
              }
            >
              + endpoint
            </button>
          </div>

          <button
            className="danger"
            onClick={() =>
              onChange({
                ...bundle,
                upstreams: bundle.upstreams.filter((_, i) => i !== index),
              })
            }
          >
            Remove upstream
          </button>
        </div>
      ))}

      <button
        className="add"
        onClick={() => onChange({ ...bundle, upstreams: [...bundle.upstreams, newUpstream()] })}
      >
        + Add upstream
      </button>
    </div>
  );
}

function PoliciesEditor({
  bundle,
  onChange,
}: {
  bundle: SpecBundle;
  onChange: (bundle: SpecBundle) => void;
}) {
  const serialized = JSON.stringify(bundle.policies, null, 2);
  const [raw, setRaw] = useState(serialized);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setRaw(serialized);
    setError(null);
  }, [serialized]);

  const apply = () => {
    try {
      const parsed = JSON.parse(raw) as PolicySpec[];
      if (!Array.isArray(parsed)) throw new Error("policies must be a JSON array");
      onChange({ ...bundle, policies: parsed });
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <div className="stack">
      <p className="muted small">
        Policies are referenced by id from routes. Config is free-form JSON validated by
        the compiler; the examples below show the accepted shapes.
      </p>

      <details className="examples">
        <summary>Policy examples</summary>
        <pre>{`[
  { "id": "partner-keys", "kind": "api_key",
    "config": { "header": "x-api-key", "keys": ["k_live_abc"] } },
  { "id": "burst", "kind": "rate_limit",
    "config": { "rps": 50 } },
  { "id": "cors", "kind": "cors",
    "config": { "allowOrigin": "https://app.example.com" } },
  { "id": "branding", "kind": "header_transform",
    "config": { "responseSet": { "x-served-by": "pingoway" } } }
]`}</pre>
      </details>

      <textarea
        className="policy-editor"
        spellCheck={false}
        value={raw}
        onChange={(event) => setRaw(event.target.value)}
      />

      {error && <div className="notice error">{error}</div>}

      <div className="actions">
        <button onClick={apply}>Apply JSON</button>
        <button
          className="add"
          onClick={() => onChange({ ...bundle, policies: [...bundle.policies, newPolicy()] })}
        >
          + Add starter policy
        </button>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Bits
// ---------------------------------------------------------------------------

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="field">
      <span>{label}</span>
      {children}
    </label>
  );
}

function splitList(value: string): string[] {
  return value
    .split(",")
    .map((item) => item.trim())
    .filter(Boolean);
}

function formatTime(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

function describeError(err: unknown): string {
  if (err instanceof ApiError) {
    if (err.status === 401) {
      return "Unauthorized. Enter the portal token in the top-right field (the kind deploy uses `dev-token`).";
    }
    const details = err.details as
      | { errors?: Array<{ path: string; message: string }> }
      | undefined;
    if (details?.errors?.length) {
      return details.errors.map((issue) => `${issue.path}: ${issue.message}`).join("\n");
    }
    return `${err.status} ${err.code ?? ""}: ${err.message}`.trim();
  }
  return err instanceof Error ? err.message : String(err);
}
