import { lazy, Suspense, useEffect, useState } from "react";
import { Brand, ThemeToggle } from "./branding";
import { useConfirm } from "./ConfirmDialog";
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
  ApiProductSummary,
  ConsumerDetail,
  ConsumerQuota,
  ConsumerSummary,
  CreatedKey,
  CreatedOAuthClient,
  Identity,
  SubscriptionSummary,
} from "./types";
import { formatRoles } from "./types";
import SpecViewer from "./SpecViewer";

type Notice = { kind: "idle" | "ok" | "error"; text: string };
type DeveloperView = "credentials" | "catalog" | "subscriptions";

function stabilityRank(stability?: string | null): number {
  switch (stability) {
    case "stable":
      return 3;
    case "rc":
      return 2;
    case "beta":
      return 1;
    case "alpha":
      return 0;
    default:
      return 3;
  }
}

function sortedCatalog(
  products: ApiProductSummary[],
  includePrerelease: boolean,
): ApiProductSummary[] {
  return [...products]
    .filter((product) => includePrerelease || !product.prerelease)
    .sort((a, b) => {
      const familyA = a.family ?? a.name;
      const familyB = b.family ?? b.name;
      if (familyA !== familyB) return familyA.localeCompare(familyB);
      const rank = stabilityRank(b.stability) - stabilityRank(a.stability);
      if (rank !== 0) return rank;
      return (b.major ?? 0) - (a.major ?? 0);
    });
}

const ApiDocs = lazy(() => import("./ApiDocs"));

function directProductPath(): { name: string; docs: boolean } | null {
  const match = window.location.pathname.match(
    /^\/developer\/catalog\/([^/]+)(\/docs)?\/?$/,
  );
  return match
    ? { name: decodeURIComponent(match[1]), docs: Boolean(match[2]) }
    : null;
}

const DEVELOPER_VIEWS: DeveloperView[] = [
  "credentials",
  "catalog",
  "subscriptions",
];

function readDeveloperQuery(): {
  view?: DeveloperView;
  consumer?: string;
} {
  const params = new URLSearchParams(window.location.search);
  const raw = params.get("view");
  const path = window.location.pathname.replace(/\/+$/, "");
  const pathView: DeveloperView | undefined =
    path === "/developer/catalog"
      ? "catalog"
      : path === "/developer/subscriptions"
        ? "subscriptions"
        : path === "/developer/credentials"
          ? "credentials"
          : undefined;
  const view = DEVELOPER_VIEWS.includes(raw as DeveloperView)
    ? (raw as DeveloperView)
    : pathView;
  const consumer = params.get("consumer")?.trim() || undefined;
  return { view, consumer };
}

export default function ConsumerApp() {
  const [authState, setAuthState] = useState<"loading" | "bff" | "token">(
    "loading",
  );
  const [identity, setIdentity] = useState<Identity | null>(null);
  const [tokenValue, setTokenValue] = useState(getToken());
  // Applied on blur/submit so identity refreshes never run with a half-typed
  // token.
  const [appliedToken, setAppliedToken] = useState(getToken());

  function applyToken(value: string) {
    const next = value.trim();
    setTokenValue(next);
    setAppliedToken(next);
    setToken(next);
  }

  function clearToken() {
    setToken("");
    setTokenValue("");
    setAppliedToken("");
  }
  const [consumers, setConsumers] = useState<ConsumerSummary[]>([]);
  const [consumersLoaded, setConsumersLoaded] = useState(false);
  const [selected, setSelected] = useState(
    () => readDeveloperQuery().consumer ?? "",
  );
  const [detail, setDetail] = useState<ConsumerDetail | null>(null);
  const [createdKey, setCreatedKey] = useState<CreatedKey | null>(null);
  const [createdOAuth, setCreatedOAuth] =
    useState<CreatedOAuthClient | null>(null);
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const { confirm, ask } = useConfirm();
  const [quota, setQuota] = useState<ConsumerQuota | null>(null);
  const [newName, setNewName] = useState("");
  const [newDisplay, setNewDisplay] = useState("");
  const [newDescription, setNewDescription] = useState("");
  const [displayDraft, setDisplayDraft] = useState("");
  const [descriptionDraft, setDescriptionDraft] = useState("");
  const [view, setView] = useState<DeveloperView>(() =>
    directProductPath()
      ? "catalog"
      : (readDeveloperQuery().view ?? "credentials"),
  );
  const [products, setProducts] = useState<ApiProductSummary[]>([]);
  const [productDetail, setProductDetail] =
    useState<ApiProductSummary | null>(null);
  const [productDocs, setProductDocs] = useState(false);
  const [specOpen, setSpecOpen] = useState(false);
  const [showPrerelease, setShowPrerelease] = useState(false);
  const [subscriptions, setSubscriptions] = useState<SubscriptionSummary[]>(
    [],
  );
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
      const result = await api.meConsumers();
      setConsumers(result.items);
      setQuota(result.quota ?? null);
      setSelected((current) =>
        result.items.some((consumer) => consumer.name === current)
          ? current
          : (result.items[0]?.name ?? ""),
      );
      setConsumersLoaded(true);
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
    setDisplayDraft(detail?.consumer.displayName ?? "");
    setDescriptionDraft(detail?.consumer.description ?? "");
  }, [detail]);

  async function saveConsumerDetails() {
    if (!selected || !detail) return;
    if (!displayDraft.trim()) {
      setNotice({ kind: "error", text: "Display name cannot be empty." });
      return;
    }
    setBusy(true);
    try {
      await api.updateMyConsumer(selected, {
        displayName: displayDraft.trim(),
        description: descriptionDraft.trim(),
      });
      setNotice({ kind: "ok", text: "Consumer details saved." });
      await loadDetail(selected);
      await refresh();
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function createConsumer() {
    if (!newName.trim()) return;
    setBusy(true);
    try {
      const consumer = await api.createMyConsumer({
        name: newName.trim(),
        displayName: newDisplay.trim() || undefined,
        description: newDescription.trim() || undefined,
      });
      setNewName("");
      setNewDisplay("");
      setNewDescription("");
      setNotice({
        kind: "ok",
        text: `Consumer ${consumer.name} created. You can issue credentials now.`,
      });
      await refresh();
      setSelected(consumer.name);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function deleteConsumer() {
    if (!selected) return;
    const ok = await confirm({
      title: "Delete consumer?",
      description: `${selected} and its API keys, OAuth2 client, and subscriptions will be removed.`,
      confirmLabel: "Delete consumer",
      tone: "danger",
    });
    if (!ok) return;
    setBusy(true);
    try {
      await api.deleteMyConsumer(selected);
      setNotice({ kind: "ok", text: `Consumer ${selected} deleted.` });
      setDetail(null);
      setSelected("");
      setConsumers((current) => current.filter((item) => item.name !== selected));
      await refresh();
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function loadCatalog() {
    try {
      const { items } = await api.meCatalog(selected || undefined);
      setProducts(items);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  async function loadSubscriptions() {
    try {
      const { items } = await api.meSubscriptions(selected || undefined);
      setSubscriptions(items);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  async function loadProduct(name: string, docs = false) {
    try {
      const product = await api.meCatalogProduct(name, selected || undefined);
      setProductDetail(product);
      setProductDocs(docs && Boolean(product.openapi));
      setSpecOpen(false);
      setView("catalog");
    } catch (err) {
      setProductDetail(null);
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  function withConsumer(path: string): string {
    const params = new URLSearchParams();
    if (selected) params.set("consumer", selected);
    const query = params.toString();
    return `${path}${query ? `?${query}` : ""}`;
  }

  function viewPath(next: DeveloperView): string {
    const params = new URLSearchParams();
    if (next !== "credentials") params.set("view", next);
    if (selected) params.set("consumer", selected);
    const query = params.toString();
    return `/developer${query ? `?${query}` : ""}`;
  }

  function productPath(name: string, docs = false) {
    return withConsumer(
      `/developer/catalog/${encodeURIComponent(name)}${docs ? "/docs" : ""}`,
    );
  }

  function navigateView(next: DeveloperView) {
    if (next === view && !productDetail) return;
    setView(next);
    setProductDetail(null);
    setProductDocs(false);
    setSpecOpen(false);
    window.history.pushState({}, "", viewPath(next));
  }

  function openProduct(product: ApiProductSummary) {
    window.history.pushState({}, "", productPath(product.name));
    setProductDetail(product);
    setProductDocs(false);
    setView("catalog");
    void loadProduct(product.name);
  }

  function showProductDocs(product: ApiProductSummary, docs: boolean) {
    window.history.pushState({}, "", productPath(product.name, docs));
    setProductDocs(docs);
  }

  function closeProduct() {
    window.history.pushState({}, "", viewPath("catalog"));
    setProductDetail(null);
    setProductDocs(false);
    setSpecOpen(false);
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
          clearToken();
          if (result.session.roles.length > 0) {
            await refresh();
          }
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
  }, [authState, appliedToken]);

  useEffect(() => {
    if (!consumersLoaded) return;
    void loadDetail(selected);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected, consumersLoaded]);

  useEffect(() => {
    if (!identity || identity.roles.length === 0 || !consumersLoaded) return;
    void loadCatalog();
    void loadSubscriptions();
    const target = directProductPath();
    if (target) void loadProduct(target.name, target.docs);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [identity, selected, consumersLoaded]);

  useEffect(() => {
    if (!consumersLoaded) return;
    const params = new URLSearchParams(window.location.search);
    const current = params.get("consumer") ?? "";
    if (current === selected) return;
    if (selected) params.set("consumer", selected);
    else params.delete("consumer");
    const query = params.toString();
    window.history.replaceState(
      {},
      "",
      `${window.location.pathname}${query ? `?${query}` : ""}`,
    );
  }, [selected, consumersLoaded]);

  useEffect(() => {
    const path = window.location.pathname.replace(/\/+$/, "");
    const knownPath =
      path === "/developer" ||
      path === "/developer/credentials" ||
      path === "/developer/catalog" ||
      path === "/developer/subscriptions" ||
      /^\/developer\/catalog\/[^/]+(\/docs)?$/.test(path);

    const params = new URLSearchParams(window.location.search);
    const aliasView: DeveloperView | undefined =
      path === "/developer/catalog"
        ? "catalog"
        : path === "/developer/subscriptions"
          ? "subscriptions"
          : path === "/developer/credentials"
            ? "credentials"
            : undefined;
    if (aliasView) {
      params.delete("view");
      if (aliasView !== "credentials") params.set("view", aliasView);
      const query = params.toString();
      window.history.replaceState(
        {},
        "",
        `/developer${query ? `?${query}` : ""}`,
      );
      return;
    }

    if (!knownPath) {
      params.delete("view");
      const query = params.toString();
      window.history.replaceState(
        {},
        "",
        `/developer${query ? `?${query}` : ""}`,
      );
      return;
    }

    const raw = params.get("view");
    if (raw === null) return;
    const valid = DEVELOPER_VIEWS.includes(raw as DeveloperView);
    if (valid && !directProductPath()) return;
    params.delete("view");
    const query = params.toString();
    window.history.replaceState(
      {},
      "",
      `${window.location.pathname}${query ? `?${query}` : ""}`,
    );
  }, []);

  useEffect(() => {
    const onPopState = () => {
      if (!identity || identity.roles.length === 0) return;
      const target = directProductPath();
      if (target) {
        void loadProduct(target.name, target.docs);
        return;
      }
      const query = readDeveloperQuery();
      setView(query.view ?? "credentials");
      setProductDetail(null);
      setProductDocs(false);
      setSpecOpen(false);
      if (
        query.consumer &&
        consumers.some((consumer) => consumer.name === query.consumer)
      ) {
        setSelected(query.consumer);
      }
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [identity, consumers]);

  async function subscribe(product: ApiProductSummary) {
    if (!selected) {
      setNotice({
        kind: "error",
        text: "Select a consumer before requesting access.",
      });
      return;
    }
    const message = await ask({
      title: "Request API access",
      description: `Request ${product.title} for ${selected}. A publisher will review it.`,
      inputLabel: "Message for the publisher (optional)",
      multiline: true,
      inputRequired: false,
      confirmLabel: "Request access",
    });
    if (message === null) return;

    setBusy(true);
    try {
      await api.createSubscription({
        product: product.name,
        consumer: selected,
        message,
      });
      setNotice({
        kind: "ok",
        text: `Requested access to ${product.title}. A publisher will review it.`,
      });
      await loadCatalog();
      await loadSubscriptions();
      if (productDetail) await loadProduct(productDetail.name);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function cancelSubscription(subscription: SubscriptionSummary) {
    const ok = await confirm({
      title: "Cancel subscription?",
      description: `Access to ${subscription.product} will be cancelled.`,
      confirmLabel: "Cancel subscription",
      tone: "danger",
    });
    if (!ok) return;
    setBusy(true);
    try {
      await api.cancelSubscription(subscription.name);
      setNotice({ kind: "ok", text: `Cancelled ${subscription.name}.` });
      await loadCatalog();
      await loadSubscriptions();
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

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
    const ok = await confirm({
      title: "Revoke API key?",
      description: `${id} will stop working after the next snapshot.`,
      confirmLabel: "Revoke key",
      tone: "danger",
    });
    if (!ok) return;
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
    const ok = await confirm({
      title: "Delete OAuth2 client?",
      description: "Its issued tokens will stop working after the next snapshot.",
      confirmLabel: "Delete OAuth2 client",
      tone: "danger",
    });
    if (!ok) return;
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
    clearToken();
    window.location.reload();
  }

  function refreshPermissions() {
    window.location.assign(
      loginUrl(
        "consumer",
        `${window.location.pathname}${window.location.search}`,
      ),
    );
  }

  const awaitingApproval = identity !== null && identity.roles.length === 0;

  const oauthTokenEndpoint =
    createdOAuth?.tokenEndpoint ?? detail?.oauth?.tokenEndpoint ?? "";
  const oauthClientId =
    createdOAuth?.clientId ?? detail?.oauth?.clientId ?? "";
  const oauthClientSecret = createdOAuth?.clientSecret ?? "<client-secret>";
  const oauthSample =
    oauthClientId && oauthTokenEndpoint
      ? oauthCurlSample({
          tokenEndpoint: oauthTokenEndpoint,
          clientId: oauthClientId,
          clientSecret: oauthClientSecret,
        })
      : "";

  if (authState === "loading") {
    return <div className="login-screen muted">Loading…</div>;
  }

  if (!identity) {
    return (
      <div className="login-screen">
        <div className="login-card">
          <Brand section="developer" />
          <ThemeToggle />
          <p className="muted">
            Sign in to manage your consumer credentials and API access.
          </p>
          {loginError && <div className="notice error">{loginError}</div>}
          {authState === "bff" ? (
            <>
              <a
                className="button primary"
                href={loginUrl(
                  "consumer",
                  `${window.location.pathname}${window.location.search}`,
                )}
              >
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
                onChange={(event) => setTokenValue(event.target.value)}
                onBlur={(event) => applyToken(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") applyToken(tokenValue);
                }}
              />
              <div className="actions">
                <button
                  onClick={() => {
                    applyToken(tokenValue);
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

  if (awaitingApproval) {
    return (
      <div className="login-screen">
        <div className="login-card">
          <Brand section="developer" />
          <ThemeToggle />
          <p className="muted">
            Your account is signed in but has not been approved yet. Ask an
            administrator to add you to the developers group.
          </p>
          <button className="button primary" onClick={refreshPermissions}>
            Refresh permissions
          </button>
          <button className="link" onClick={signOut}>
            Sign out
          </button>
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
        <div className="brand-group">
          <Brand section="developer" />
          <a className="link" href="/">
            Publisher console
          </a>
          {identity.roles.includes("admin") && (
            <a className="link" href="/admin">
              Admin
            </a>
          )}
        </div>
        <div className="meta">
          <span className="pill">
            {identity.name} · {formatRoles(identity.roles) || "no roles"}
          </span>
          <ThemeToggle />
          <button className="link" onClick={refreshPermissions}>
            Refresh permissions
          </button>
          <button className="link" onClick={signOut}>
            Sign out
          </button>
        </div>
      </header>

      <main className="developer-layout">
        <aside className="sidebar">
          <h2>
            My consumers
            {quota && (
              <span className="quota-pill">
                {quota.enabled ? `${quota.used} / ${quota.limit}` : "disabled"}
                {quota.enabled && quota.source === "user" ? " custom" : ""}
              </span>
            )}
          </h2>

          {quota && quota.enabled && quota.used < quota.limit && (
            <div className="stack create-consumer">
              <input
                value={newName}
                placeholder="consumer-name (dns label)"
                onChange={(event) => setNewName(event.target.value)}
              />
              <input
                value={newDisplay}
                placeholder="display name (optional)"
                onChange={(event) => setNewDisplay(event.target.value)}
              />
              <input
                value={newDescription}
                placeholder="description (optional)"
                onChange={(event) => setNewDescription(event.target.value)}
              />
              <button
                onClick={createConsumer}
                disabled={busy || !newName.trim()}
              >
                Create consumer
              </button>
            </div>
          )}

          {quota && !quota.enabled && (
            <p className="muted small">
              Self-service consumer creation is disabled for your account. Ask
              an administrator if you need access.
            </p>
          )}

          {quota && quota.enabled && quota.used > quota.limit && (
            <p className="error-text small">
              You are over your current limit ({quota.used} owned, {quota.limit}{" "}
              allowed). Delete a consumer or ask an administrator to raise the
              limit.
            </p>
          )}

          {quota && quota.enabled && quota.used === quota.limit && (
            <p className="muted small">
              You have reached your limit of {quota.limit} consumers. Delete one
              below or ask an administrator to raise your limit.
            </p>
          )}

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
              No consumers yet.
              {quota?.enabled
                ? " Create one above."
                : " Ask a publisher to assign one to your identity."}
            </p>
          )}
        </aside>

        <section className="developer-detail">
          <nav className="tabs developer-tabs">
            {(
              [
                ["credentials", "Credentials"],
                ["catalog", "API catalog"],
                ["subscriptions", "My subscriptions"],
              ] as Array<[DeveloperView, string]>
            ).map(([value, label]) => (
              <button
                key={value}
                className={view === value ? "active" : ""}
                onClick={() => navigateView(value)}
              >
                {label}
              </button>
            ))}
          </nav>

          {view === "credentials" && (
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

              <div className="card">
                <h3>Consumer details</h3>
                <div className="card-grid">
                  <label className="field">
                    <span>Display name</span>
                    <input
                      value={displayDraft}
                      onChange={(event) => setDisplayDraft(event.target.value)}
                    />
                  </label>
                  <label className="field">
                    <span>Description</span>
                    <input
                      value={descriptionDraft}
                      placeholder="optional"
                      onChange={(event) =>
                        setDescriptionDraft(event.target.value)
                      }
                    />
                  </label>
                </div>
                <button onClick={saveConsumerDetails} disabled={busy}>
                  Save details
                </button>
              </div>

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
                  {oauthSample && (
                    <details className="oauth-sample" open={!!createdOAuth}>
                      <summary>Generate a token</summary>
                      <p className="muted small">
                        Client-credentials token for machine-to-machine access.
                        The response is JSON containing{" "}
                        <code>access_token</code>.{" "}
                        {createdOAuth
                          ? "Copy the client secret now; it is shown only once."
                          : "The client secret is not retrievable after creation; delete and recreate the client if you lost it."}
                      </p>
                      <pre className="key-value curl-sample">
                        {oauthSample}
                      </pre>
                      <div className="actions">
                        <button
                          className="link"
                          onClick={() => {
                            void navigator.clipboard
                              .writeText(oauthSample)
                              .then(
                                () =>
                                  setNotice({
                                    kind: "ok",
                                    text: "curl copied.",
                                  }),
                                () =>
                                  setNotice({
                                    kind: "error",
                                    text: "Could not copy to clipboard.",
                                  }),
                              );
                          }}
                        >
                          Copy curl
                        </button>
                      </div>
                    </details>
                  )}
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
                <button className="danger" onClick={deleteConsumer} disabled={busy}>
                  Delete consumer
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
                      <th className="actions-heading">Actions</th>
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
                            className="link danger"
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
          )}

          {view === "catalog" && (
            <div className="developer-content">
              {productDetail ? (
                <>
                  <button className="link" onClick={closeProduct}>
                    ← Back to catalog
                  </button>
                  <h3>
                    {productDetail.title}{" "}
                    <span className="muted small">{productDetail.version}</span>{" "}
                    {productDetail.stability && (
                      <span
                        className={`stability stability-${productDetail.stability}`}
                      >
                        {productDetail.stability}
                      </span>
                    )}{" "}
                    {productDetail.deprecated && (
                      <span className="stability stability-deprecated">
                        deprecated
                      </span>
                    )}
                  </h3>
                  {productDetail.prerelease && (
                    <div className="notice">
                      This is a pre-release version. It may change without a
                      compatibility guarantee.
                    </div>
                  )}
                  {productDetail.deprecated && (
                    <div className="notice error">
                      This version is deprecated
                      {productDetail.sunsetAt
                        ? ` and retires on ${productDetail.sunsetAt}`
                        : ""}
                      .
                      {productDetail.replacement
                        ? ` Migrate to ${productDetail.replacement}.`
                        : " New subscriptions are closed."}
                    </div>
                  )}
                  {productDetail.openapi && (
                    <div className="docs-tabs">
                      <button
                        className={productDocs ? "" : "active"}
                        onClick={() => showProductDocs(productDetail, false)}
                      >
                        Overview
                      </button>
                      <button
                        className={productDocs ? "active" : ""}
                        onClick={() => showProductDocs(productDetail, true)}
                      >
                        API reference
                      </button>
                    </div>
                  )}
                  {productDocs && productDetail.openapi ? (
                    <Suspense
                      fallback={
                        <p className="muted small">Loading API reference…</p>
                      }
                    >
                      <ApiDocs product={productDetail.name} developer />
                    </Suspense>
                  ) : (
                    <>
                  <p className="muted small">
                    {productDetail.description || "No description"}
                  </p>
                  <ul className="access-list">
                    <li>
                      gateway: <code>{productDetail.gateway}</code>
                    </li>
                    <li>
                      routes: <code>{productDetail.routes.join(", ")}</code>
                    </li>
                    {productDetail.docsUrl && (
                      <li>
                        docs:{" "}
                        <a
                          className="link"
                          href={productDetail.docsUrl}
                          target="_blank"
                          rel="noreferrer"
                        >
                          {productDetail.docsUrl}
                        </a>
                      </li>
                    )}
                    {productDetail.subscription && (
                      <li>
                        subscription:{" "}
                        <span
                          className={`phase phase-${subscriptionPhaseClass(productDetail.subscription.phase)}`}
                        >
                          {productDetail.subscription.phase}
                        </span>
                        {productDetail.subscription.reason && (
                          <span className="muted small">
                            {" "}
                            — {productDetail.subscription.reason}
                          </span>
                        )}
                      </li>
                    )}
                    {productDetail.openapi && (
                      <li>
                        OpenAPI:{" "}
                        <button
                          className="link"
                          type="button"
                          onClick={() => setSpecOpen(true)}
                        >
                          raw spec
                        </button>{" "}
                        · {productDetail.operationCount ?? 0} operations
                      </li>
                    )}
                  </ul>
                  {productDetail.operations &&
                    productDetail.operations.length > 0 && (
                      <>
                        <h3>Operations</h3>
                        <table className="cred-table">
                          <thead>
                            <tr>
                              <th>Method</th>
                              <th>Path</th>
                              <th>Summary</th>
                            </tr>
                          </thead>
                          <tbody>
                            {productDetail.operations.map((operation) => (
                              <tr
                                key={`${operation.method}-${operation.path}`}
                              >
                                <td className="mono">{operation.method}</td>
                                <td className="mono">{operation.path}</td>
                                <td className="small">
                                  {operation.summary || "—"}
                                </td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </>
                    )}
                  {productDetail.deprecated ? (
                    <div className="actions">
                      <button disabled>Deprecated</button>
                      {productDetail.replacement && (
                        <button
                          className="primary"
                          onClick={() => {
                            const name = productDetail.replacement;
                            if (!name) return;
                            setView("catalog");
                            window.history.pushState({}, "", productPath(name));
                            void loadProduct(name);
                          }}
                        >
                          Open {productDetail.replacement}
                        </button>
                      )}
                    </div>
                  ) : !productDetail.subscription ||
                    productDetail.subscription.phase === "rejected" ||
                    productDetail.subscription.phase === "revoked" ||
                    productDetail.subscription.phase === "cancelled" ? (
                    <div className="actions">
                      <button
                        className="primary"
                        disabled={busy || !selected}
                        onClick={() => subscribe(productDetail)}
                      >
                        {productDetail.subscription
                          ? "Request again"
                          : "Subscribe"}
                      </button>
                    </div>
                  ) : null}
                    </>
                  )}
                  {specOpen && (
                    <SpecViewer
                      product={productDetail.name}
                      developer
                      title={productDetail.title}
                      onClose={() => setSpecOpen(false)}
                    />
                  )}
                </>
              ) : (
                <>
                  <p className="muted small">
                    Products published by API owners. Subscribe with the
                    selected consumer; a publisher approves each request.
                  </p>
                  {!selected && (
                    <div className="notice">
                      Select one of your consumers first to subscribe.
                    </div>
                  )}
                  {products.some((product) => product.prerelease) && (
                    <label className="check">
                      <input
                        type="checkbox"
                        checked={showPrerelease}
                        onChange={(event) =>
                          setShowPrerelease(event.target.checked)
                        }
                      />
                      show pre-release versions
                    </label>
                  )}
                  <div className="product-grid">
                    {sortedCatalog(products, showPrerelease).map((product) => (
                      <div className="card product-card" key={product.name}>
                        <div className="product-head">
                          <strong>{product.title}</strong>
                          <span className="muted small">{product.version}</span>
                          {product.stability && (
                            <span
                              className={`stability stability-${product.stability}`}
                            >
                              {product.stability}
                            </span>
                          )}
                          {product.deprecated && (
                            <span className="stability stability-deprecated">
                              deprecated
                            </span>
                          )}
                          {product.subscription && (
                            <span
                              className={`phase phase-${subscriptionPhaseClass(product.subscription.phase)}`}
                            >
                              {product.subscription.phase}
                            </span>
                          )}
                        </div>
                        <p className="muted small">
                          {product.description || "No description"}
                        </p>
                        <p className="small mono">
                          {product.routes.join(", ")}
                        </p>
                        {product.openapi && (
                          <p className="muted small">
                            {product.operationCount ?? 0} operations · OpenAPI
                          </p>
                        )}
                        {product.docsUrl && (
                          <a
                            className="link small"
                            href={product.docsUrl}
                            target="_blank"
                            rel="noreferrer"
                          >
                            Documentation
                          </a>
                        )}
                        <div className="actions">
                          <a
                            className="button"
                            href={`/developer/catalog/${encodeURIComponent(product.name)}`}
                            onClick={(event) => {
                              event.preventDefault();
                              openProduct(product);
                            }}
                          >
                            Details
                          </a>
                          {product.deprecated ? (
                            <button disabled>Deprecated</button>
                          ) : !product.subscription ||
                            product.subscription.phase === "rejected" ||
                            product.subscription.phase === "revoked" ||
                            product.subscription.phase === "cancelled" ? (
                            <button
                              className="primary"
                              disabled={busy || !selected}
                              onClick={() => subscribe(product)}
                            >
                              {product.subscription
                                ? "Request again"
                                : "Subscribe"}
                            </button>
                          ) : null}
                        </div>
                        {product.subscription?.reason &&
                          product.subscription.phase === "rejected" && (
                            <div className="error-text small">
                              {product.subscription.reason}
                            </div>
                          )}
                      </div>
                    ))}
                  </div>
                  {products.length === 0 && (
                    <p className="muted">
                      No API products are listed yet. Ask a publisher for a
                      direct link if you were given one.
                    </p>
                  )}
                </>
              )}
              {notice.text && (
                <div className={`notice ${notice.kind}`}>{notice.text}</div>
              )}
            </div>
          )}

          {view === "subscriptions" && (
            <div className="developer-content">
              <p className="muted small">
                Approved subscriptions add access to the product's routes.
                Revocation and cancellation take effect on the next snapshot.
              </p>
              {subscriptions.length === 0 ? (
                <p className="muted">No subscriptions yet.</p>
              ) : (
                <table className="cred-table">
                  <thead>
                    <tr>
                      <th>Product</th>
                      <th>Consumer</th>
                      <th>Phase</th>
                      <th>Updated</th>
                      <th className="actions-heading">Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {subscriptions.map((subscription) => (
                      <tr key={subscription.name}>
                        <td>
                          <div>
                            {subscription.productTitle ?? subscription.product}
                          </div>
                          <button
                            className="link small"
                            onClick={() => {
                              const name = subscription.product;
                              setView("catalog");
                              void loadProduct(name);
                              window.history.pushState({}, "", productPath(name));
                            }}
                          >
                            details
                          </button>
                        </td>
                        <td className="mono">{subscription.consumer}</td>
                        <td>
                          <span
                            className={`phase phase-${subscriptionPhaseClass(subscription.phase)}`}
                          >
                            {subscription.phase}
                          </span>
                          {subscription.reason && (
                            <div className="muted small">
                              {subscription.reason}
                            </div>
                          )}
                        </td>
                        <td className="muted small">
                          {subscription.decidedAt
                            ? new Date(
                                subscription.decidedAt,
                              ).toLocaleString()
                            : subscription.createdAt
                              ? new Date(
                                  subscription.createdAt,
                                ).toLocaleString()
                              : "—"}
                        </td>
                        <td>
                          {(subscription.phase === "pending" ||
                            subscription.phase === "approved") && (
                            <button
                              className="link danger"
                              disabled={busy}
                              onClick={() => cancelSubscription(subscription)}
                            >
                              Cancel
                            </button>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
              {notice.text && (
                <div className={`notice ${notice.kind}`}>{notice.text}</div>
              )}
            </div>
          )}
        </section>
      </main>
    </div>
  );
}

function oauthCurlSample({
  tokenEndpoint,
  clientId,
  clientSecret,
}: {
  tokenEndpoint: string;
  clientId: string;
  clientSecret: string;
}): string {
  return [
    `curl -sS -X POST '${tokenEndpoint}' \\`,
    `  -H 'content-type: application/x-www-form-urlencoded' \\`,
    `  -d grant_type=client_credentials \\`,
    `  -d 'client_id=${clientId}' \\`,
    `  -d 'client_secret=${clientSecret}'`,
  ].join("\n");
}

function subscriptionPhaseClass(phase: string): string {
  switch (phase) {
    case "approved":
      return "ready";
    case "pending":
      return "pending";
    default:
      return "invalid";
  }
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
