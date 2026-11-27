import { useEffect, useState } from "react";
import {
  ApiError,
  api,
  getSession,
  getToken,
  loginUrl,
  logout,
  setToken,
} from "./api";
import type {
  ConsumerDetail,
  ConsumerSummary,
  CreatedKey,
  CreatedOAuthClient,
  Identity,
} from "./types";

type Notice = { kind: "idle" | "ok" | "error"; text: string };

export default function ConsumerApp() {
  const [authState, setAuthState] = useState<"loading" | "bff" | "token">(
    "loading",
  );
  const [identity, setIdentity] = useState<Identity | null>(null);
  const [tokenValue, setTokenValue] = useState(getToken());
  const [consumers, setConsumers] = useState<ConsumerSummary[]>([]);
  const [selected, setSelected] = useState("");
  const [detail, setDetail] = useState<ConsumerDetail | null>(null);
  const [createdKey, setCreatedKey] = useState<CreatedKey | null>(null);
  const [createdOAuth, setCreatedOAuth] =
    useState<CreatedOAuthClient | null>(null);
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const [loginError] = useState(() => {
    const params = new URLSearchParams(window.location.search);
    return params.get("login_error") ?? "";
  });

  async function loadIdentity() {
    try {
      setIdentity(await api.whoami());
    } catch (err) {
      setIdentity(null);
      if (!(err instanceof ApiError && err.status === 401)) {
        setNotice({ kind: "error", text: describeError(err) });
      }
    }
  }

  async function refresh() {
    try {
      const { items } = await api.meConsumers();
      setConsumers(items);
      setSelected((current) => current || items[0]?.name || "");
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setIdentity(null);
      } else {
        setNotice({ kind: "error", text: describeError(err) });
      }
    }
  }

  async function loadDetail(name: string) {
    if (!name) {
      setDetail(null);
      return;
    }
    try {
      setDetail(await api.meConsumer(name));
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  useEffect(() => {
    (async () => {
      try {
        const result = await getSession("consumer");
        if (result.state === "session") {
          setIdentity({
            name: result.session.name,
            subject: result.session.subject,
            roles: result.session.roles,
            mode: "session",
          });
          setAuthState("bff");
          setToken("");
          setTokenValue("");
          await refresh();
        } else if (result.state === "anonymous") {
          setAuthState("bff");
        } else {
          setAuthState("token");
        }
      } catch (err) {
        setNotice({ kind: "error", text: describeError(err) });
        setAuthState("token");
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (authState !== "token") return;
    const timer = setTimeout(() => {
      void loadIdentity();
      void refresh();
    }, 300);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [authState, tokenValue]);

  useEffect(() => {
    void loadDetail(selected);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected]);

  async function createKey() {
    if (!selected) return;
    setBusy(true);
    try {
      const key = await api.createMyConsumerKey(selected);
      setCreatedKey(key);
      setNotice({ kind: "ok", text: "API key created." });
      await loadDetail(selected);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function revokeKey(id: string) {
    if (!selected) return;
    if (!window.confirm(`Revoke key ${id}?`)) return;
    setBusy(true);
    try {
      await api.revokeMyConsumerKey(selected, id);
      setCreatedKey(null);
      setNotice({ kind: "ok", text: `Key ${id} revoked.` });
      await loadDetail(selected);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function createOAuth() {
    if (!selected) return;
    setBusy(true);
    try {
      const client = await api.createMyOAuthClient(selected);
      setCreatedOAuth(client);
      setNotice({ kind: "ok", text: "OAuth2 client created." });
      await loadDetail(selected);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function deleteOAuth() {
    if (!selected) return;
    if (!window.confirm("Delete the OAuth2 client? Its tokens stop working.")) {
      return;
    }
    setBusy(true);
    try {
      await api.deleteMyOAuthClient(selected);
      setCreatedOAuth(null);
      setNotice({ kind: "ok", text: "OAuth2 client deleted." });
      await loadDetail(selected);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function signOut() {
    try {
      const { logoutUrl } = await logout("consumer");
      if (logoutUrl) {
        window.location.assign(logoutUrl);
        return;
      }
    } catch {
      // Local fallback below.
    }
    setToken("");
    window.location.reload();
  }

  if (authState === "loading") {
    return <div className="login-screen muted">Loading…</div>;
  }

  if (!identity) {
    return (
      <div className="login-screen">
        <div className="login-card">
          <div className="brand">
            Pingoway <span>developer</span>
          </div>
          <p className="muted">
            Sign in to manage your consumer credentials and API access.
          </p>
          {loginError && <div className="notice error">{loginError}</div>}
          {authState === "bff" ? (
            <>
              <a className="button primary" href={loginUrl("consumer")}>
                Sign in with Keycloak
              </a>
              <button className="link" onClick={() => setAuthState("token")}>
                Use a token instead
              </button>
            </>
          ) : (
            <div className="stack">
              <input
                type="password"
                value={tokenValue}
                placeholder="consumer access token"
                onChange={(event) => {
                  setTokenValue(event.target.value);
                  setToken(event.target.value);
                }}
              />
              <div className="actions">
                <button
                  onClick={() => {
                    setToken(tokenValue.trim());
                    void loadIdentity();
                    void refresh();
                  }}
                >
                  Use token
                </button>
                <button className="link" onClick={() => setAuthState("bff")}>
                  Sign in instead
                </button>
              </div>
            </div>
          )}
          {notice.text && (
            <div className={`notice ${notice.kind}`}>{notice.text}</div>
          )}
          <a className="link" href="/">
            Publisher console
          </a>
        </div>
      </div>
    );
  }

  return (
    <div className="app">
      <header className="topbar">
        <div className="brand">
          Pingoway <span>developer</span>
        </div>
        <div className="meta">
          <span className="pill">
            {identity.name} · {identity.roles.join(", ") || "no roles"}
          </span>
          {identity.roles.includes("publisher") && (
            <a className="link" href="/">
              Publisher console
            </a>
          )}
          <button className="link" onClick={signOut}>
            Sign out
          </button>
        </div>
      </header>

      <main className="developer-layout">
        <aside className="sidebar">
          <h2>My consumers</h2>
          <ul className="gateway-list">
            {consumers.map((consumer) => (
              <li
                key={consumer.name}
                className={consumer.name === selected ? "active" : ""}
                onClick={() => setSelected(consumer.name)}
              >
                <span className="name">
                  {consumer.displayName || consumer.name}
                </span>
                <span className="hash">{consumer.name}</span>
              </li>
            ))}
          </ul>
          {consumers.length === 0 && (
            <p className="muted small">
              No consumer is assigned to this identity.
              {identity.subject && (
                <>
                  {" "}
                  Ask a publisher to set your owner subject to{" "}
                  <code>{identity.subject}</code>.
                </>
              )}
            </p>
          )}
        </aside>

        <section className="developer-detail">
          <div className="developer-content">
          {!detail ? (
            <p className="muted">Select a consumer.</p>
          ) : (
            <>
              <h3>{detail.consumer.displayName}</h3>
              <p className="muted small">
                {detail.consumer.description || "No description"} · owner:{" "}
                {detail.consumer.ownerEmail ||
                  detail.consumer.ownerSub ||
                  "—"}
              </p>

              <h3>Route access</h3>
              {(detail.access ?? []).length === 0 ? (
                <div className="notice error">
                  This consumer is not allowed on any route yet. A publisher
                  must add it to a <code>consumer_auth</code> policy and
                  publish.
                </div>
              ) : (
                <ul className="access-list">
                  {detail.access.map((access) => (
                    <li
                      key={`${access.gateway}-${access.policyId}-${access.routeId}`}
                    >
                      <code>{access.gateway}</code> · {access.host ?? "*"}
                      {access.pathPrefix}{" "}
                      <span className="muted">({access.routeId})</span>
                    </li>
                  ))}
                </ul>
              )}

              <h3>OAuth2 client</h3>
              {!detail.oauth ? (
                <p className="muted small">
                  OAuth2 is not configured on this control plane.
                </p>
              ) : detail.oauth.clientId ? (
                <>
                  <ul className="access-list">
                    <li>
                      client id: <code>{detail.oauth.clientId}</code>
                    </li>
                    <li>
                      audience: <code>{detail.oauth.audience}</code>
                    </li>
                    <li>
                      token endpoint:{" "}
                      <code>{detail.oauth.tokenEndpoint}</code>
                    </li>
                  </ul>
                  <div className="actions">
                    <button
                      className="danger"
                      onClick={deleteOAuth}
                      disabled={busy}
                    >
                      Delete OAuth2 client
                    </button>
                  </div>
                </>
              ) : (
                <div className="actions">
                  <button
                    onClick={createOAuth}
                    disabled={busy || !detail.oauth.provisioning}
                  >
                    Create OAuth2 client
                  </button>
                </div>
              )}

              {createdOAuth && (
                <div className="notice ok">
                  <strong>Copy the client secret now — it is shown once.</strong>
                  <code className="key-value">
                    {`client_id=${createdOAuth.clientId}\nclient_secret=${createdOAuth.clientSecret}`}
                  </code>
                  <div className="actions">
                    <button
                      onClick={() =>
                        void navigator.clipboard.writeText(
                          `client_id=${createdOAuth.clientId}\nclient_secret=${createdOAuth.clientSecret}`,
                        )
                      }
                    >
                      Copy
                    </button>
                    <button
                      className="link"
                      onClick={() => setCreatedOAuth(null)}
                    >
                      Dismiss
                    </button>
                  </div>
                </div>
              )}

              <h3>API keys</h3>
              <div className="actions">
                <button onClick={createKey} disabled={busy}>
                  Create API key
                </button>
              </div>
              {createdKey && (
                <div className="notice ok">
                  <strong>Copy this key now — it is shown once.</strong>
                  <code className="key-value">{createdKey.key}</code>
                  <div className="actions">
                    <button
                      onClick={() =>
                        void navigator.clipboard.writeText(createdKey.key)
                      }
                    >
                      Copy
                    </button>
                    <button className="link" onClick={() => setCreatedKey(null)}>
                      Dismiss
                    </button>
                  </div>
                </div>
              )}
              {detail.credentials.length === 0 ? (
                <p className="muted small">No keys yet.</p>
              ) : (
                <table className="cred-table">
                  <thead>
                    <tr>
                      <th>ID</th>
                      <th>Prefix</th>
                      <th>Created</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {detail.credentials.map((credential) => (
                      <tr key={credential.id}>
                        <td className="mono">{credential.id}</td>
                        <td className="mono">{credential.prefix}</td>
                        <td className="muted small">
                          {credential.createdAt
                            ? new Date(credential.createdAt).toLocaleString()
                            : "—"}
                        </td>
                        <td>
                          <button
                            className="danger small"
                            disabled={busy}
                            onClick={() => revokeKey(credential.id)}
                          >
                            Revoke
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}

              {notice.text && (
                <div className={`notice ${notice.kind}`}>{notice.text}</div>
              )}
            </>
          )}
          </div>
        </section>
      </main>
    </div>
  );
}

function describeError(err: unknown): string {
  if (err instanceof ApiError) {
    const details = err.details as
      | { errors?: Array<{ path: string; message: string }> }
      | undefined;
    if (details?.errors?.length) {
      return details.errors
        .map((issue) => `${issue.path}: ${issue.message}`)
        .join("\n");
    }
    return `${err.status} ${err.code ?? ""}: ${err.message}`.trim();
  }
  return err instanceof Error ? err.message : String(err);
}
