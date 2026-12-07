import { lazy, Suspense, useEffect, useRef, useState, type ReactNode } from "react";
import AdminApp from "./AdminApp";
import { Brand, ThemeToggle } from "./branding";
import ConsumerApp from "./ConsumerApp";
import { useConfirm } from "./ConfirmDialog";
import ProductCreateDialog, {
  type ProductCreateMode,
} from "./ProductCreateDialog";
import SpecViewer from "./SpecViewer";
import {
  ApiError,
  api,
  getSession,
  getToken,
  loginUrl,
  logout,
  setToken,
} from "./api";
import {
  defaultPolicyConfig,
  emptyBundle,
  formatRoles,
  HTTP_METHODS,
  newPolicy,
  newRoute,
  newUpstream,
  POLICY_KINDS,
  policyKindInfo,
  type ApiProductSummary,
  type ConsumerDetail,
  type ConsumerSummary,
  type CreatedKey,
  type CreatedOAuthClient,
  type GatewayDetail,
  type GatewaySummary,
  type Identity,
  type PolicyChanges,
  type PolicyKind,
  type PolicySpec,
  type Readiness,
  type RevisionDetail,
  type RouteSpec,
  type SessionInfo,
  type SpecBundle,
  type SpecDiff,
  type SubscriptionCounts,
  type SubscriptionSummary,
  type UpstreamSpec,
  type UpstreamTest,
} from "./types";

const NAMESPACE =
  window.__PINGOWAY_CONFIG__?.namespace ??
  import.meta.env.VITE_NAMESPACE ??
  "default";

const ApiDocs = lazy(() => import("./ApiDocs"));

type Tab =
  | "routes"
  | "upstreams"
  | "policies"
  | "consumers"
  | "catalog"
  | "subscriptions";
type Notice = { kind: "idle" | "ok" | "error"; text: string };

const PUBLISHER_TABS: Tab[] = [
  "routes",
  "upstreams",
  "policies",
  "consumers",
  "catalog",
  "subscriptions",
];

function readPublisherLocation(): { gateway?: string; tab?: Tab } {
  const params = new URLSearchParams(window.location.search);
  const raw = params.get("tab");
  const tab = PUBLISHER_TABS.includes(raw as Tab) ? (raw as Tab) : undefined;
  const gateway = params.get("gateway")?.trim() || undefined;
  return { gateway, tab };
}

function publisherUrl(gateway: string, tab: Tab): string {
  const params = new URLSearchParams(window.location.search);
  params.delete("login_error");
  if (gateway) params.set("gateway", gateway);
  else params.delete("gateway");
  if (tab === "routes") params.delete("tab");
  else params.set("tab", tab);
  const query = params.toString();
  return `${window.location.pathname}${query ? `?${query}` : ""}`;
}

function PublisherApp() {
  const [gateways, setGateways] = useState<GatewaySummary[]>([]);
  const [selected, setSelected] = useState(
    () => readPublisherLocation().gateway ?? "",
  );
  const [detail, setDetail] = useState<GatewayDetail | null>(null);
  const [bundle, setBundle] = useState<SpecBundle>(emptyBundle());
  const [tab, setTab] = useState<Tab>(
    () => readPublisherLocation().tab ?? "routes",
  );
  const [gatewaysLoaded, setGatewaysLoaded] = useState(false);
  const [gatewaysError, setGatewaysError] = useState("");
  const [gatewayQuery, setGatewayQuery] = useState("");
  const [creatingGateway, setCreatingGateway] = useState(false);
  const [createError, setCreateError] = useState("");
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const [tokenValue, setTokenValue] = useState(getToken());
  // The token that was actually applied (on blur/submit), not the half-typed
  // value in the input. Identity refreshes key off this.
  const [appliedToken, setAppliedToken] = useState(getToken());
  const loadRequest = useRef(0);
  const [unauthorized, setUnauthorized] = useState(false);
  const [identity, setIdentity] = useState<Identity | null>(null);
  const [authState, setAuthState] = useState<"loading" | "bff" | "token">("loading");
  const [session, setSession] = useState<SessionInfo | null>(null);
  const [readiness, setReadiness] = useState<Readiness | null>(null);
  const [forceToken, setForceToken] = useState(getToken().length > 0);
  const [loginError] = useState(() => {
    const params = new URLSearchParams(window.location.search);
    return params.get("login_error") ?? "";
  });
  const [message, setMessage] = useState("");
  const [newName, setNewName] = useState("");
  const [dirty, setDirty] = useState(false);
  const [routeErrors, setRouteErrors] = useState<Record<number, string[]>>({});
  const [policyErrors, setPolicyErrors] = useState<Record<number, string[]>>({});
  const [limitDraft, setLimitDraft] = useState("5");
  const [subscriptionCounts, setSubscriptionCounts] =
    useState<SubscriptionCounts>({
      pending: 0,
      approved: 0,
      rejected: 0,
      revoked: 0,
      cancelled: 0,
    });

  const { confirm } = useConfirm();

  const canEdit = identity?.roles.some(
    (role) => role === "editor" || role === "publisher" || role === "admin",
  ) ?? false;
  const canPublish = identity?.roles.some(
    (role) => role === "publisher" || role === "admin",
  ) ?? false;
  const canUsePublisherConsole =
    identity?.roles.some(
      (role) =>
        role === "viewer" ||
        role === "editor" ||
        role === "publisher" ||
        role === "admin",
    ) ?? false;
  const awaitingApproval = (identity?.roles.length ?? 0) === 0;
  const historyLimit = detail?.gateway.revisionLimitEffective ?? 0;
  const revisionCount = detail?.revisions.length ?? 0;
  const atHistoryLimit = historyLimit > 0 && revisionCount >= historyLimit;

  function report(err: unknown) {
    const unauthorized = err instanceof ApiError && err.status === 401;
    if (unauthorized && authState === "bff" && forceToken) {
      // A saved token can outlive a Keycloak session. Do not let it hide the
      // login screen: clear it and fall back to SSO.
      clearToken();
      setForceToken(false);
      setUnauthorized(false);
      setSession(null);
      setNotice({
        kind: "error",
        text: "Your saved token was rejected. Sign in with Keycloak, or use a token instead.",
      });
      return;
    }
    setUnauthorized(unauthorized);
    if (unauthorized && session) {
      setSession(null);
    }
    if (err instanceof ApiError) {
      const details = err.details as
        | { errors?: Array<{ path: string; message: string }> }
        | undefined;
      if (details?.errors?.length) {
        const routes: Record<number, string[]> = {};
        const policies: Record<number, string[]> = {};
        for (const issue of details.errors) {
          const routeMatch = issue.path.match(/^routes\[(\d+)\]/);
          if (routeMatch) {
            const index = Number(routeMatch[1]);
            (routes[index] ??= []).push(issue.message);
            continue;
          }
          const policyMatch = issue.path.match(/^policies\[(\d+)\]/);
          if (policyMatch) {
            const index = Number(policyMatch[1]);
            (policies[index] ??= []).push(issue.message);
          }
        }
        setRouteErrors(routes);
        setPolicyErrors(policies);
      }
    }
    setNotice({ kind: "error", text: describeError(err) });
  }

  function edit(next: SpecBundle) {
    setBundle(next);
    setDirty(true);
    setRouteErrors({});
    setPolicyErrors({});
    setNotice({ kind: "idle", text: "" });
  }

  async function refresh() {
    try {
      const { items } = await api.listGateways(NAMESPACE);
      setUnauthorized(false);
      setGatewaysError("");
      setGateways(items);
      setSelected((current) =>
        items.some((item) => item.name === current)
          ? current
          : (items[0]?.name ?? ""),
      );
      setGatewaysLoaded(true);
    } catch (err) {
      setGatewaysError(describeError(err));
      report(err);
    }
  }

  function navigate(gateway: string, nextTab: Tab) {
    if (gateway === selected && nextTab === tab) return;
    setSelected(gateway);
    setTab(nextTab);
    window.history.pushState({}, "", publisherUrl(gateway, nextTab));
  }

  async function selectGateway(gateway: string) {
    if (gateway === selected) return;
    if (dirty && selected) {
      const ok = await confirm({
        title: "Discard unsaved changes?",
        description: `Switching to ${gateway} will discard the current draft for ${selected}.`,
        confirmLabel: "Discard and switch",
        tone: "danger",
      });
      if (!ok) return;
    }
    navigate(gateway, tab);
  }

  async function load(name: string) {
    const request = ++loadRequest.current;
    if (!name) {
      setDetail(null);
      setBundle(emptyBundle());
      return;
    }
    // Hide another gateway's draft while this one loads, so edits cannot land
    // in a bundle that is about to be replaced.
    if (detail && detail.gateway.name !== name) {
      setDetail(null);
      setBundle(emptyBundle());
      setDirty(false);
    }
    try {
      const next = await api.getGateway(NAMESPACE, name);
      // Ignore a response that lost the race to a newer selection.
      if (request !== loadRequest.current) return;
      setUnauthorized(false);
      setDetail(next);
      setBundle(next.bundle ?? emptyBundle());
      setDirty(false);
      setLimitDraft(String(next.gateway.revisionLimitEffective ?? 5));
    } catch (err) {
      if (request !== loadRequest.current) return;
      report(err);
    }
  }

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

  async function loadIdentity() {
    try {
      setIdentity(await api.whoami());
    } catch (err) {
      setIdentity(null);
      report(err);
    }
  }

  useEffect(() => {
    // Prefer a BFF session; fall back to pasted tokens when login is disabled.
    (async () => {
      try {
        const result = await getSession();
        if (result.state === "session") {
          setSession(result.session);
          setIdentity({
            name: result.session.name,
            roles: result.session.roles,
            mode: "session",
          });
          setAuthState("bff");
          setForceToken(false);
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
        report(err);
        setAuthState("token");
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (!window.location.search.includes("login_error")) return;
    const params = new URLSearchParams(window.location.search);
    params.delete("login_error");
    const query = params.toString();
    window.history.replaceState(
      {},
      "",
      `${window.location.pathname}${query ? `?${query}` : ""}`,
    );
  }, []);

  useEffect(() => {
    const onPopState = () => {
      const location = readPublisherLocation();
      const nextTab = location.tab ?? "routes";
      const nextGateway =
        location.gateway &&
        gateways.some((item) => item.name === location.gateway)
          ? location.gateway
          : selected;

      if (dirty && (nextGateway !== selected || nextTab !== tab)) {
        // The URL already moved. Put it back and confirm before applying the
        // navigation so Back cannot discard an unsaved draft.
        window.history.pushState({}, "", publisherUrl(selected, tab));
        void (async () => {
          const ok = await confirm({
            title: "Discard unsaved changes?",
            description: `Leaving ${selected || "this gateway"} will discard the current draft.`,
            confirmLabel: "Discard and leave",
            tone: "danger",
          });
          if (!ok) return;
          setSelected(nextGateway);
          setTab(nextTab);
          window.history.pushState({}, "", publisherUrl(nextGateway, nextTab));
        })();
        return;
      }

      setTab(nextTab);
      setSelected(nextGateway);
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, [gateways, selected, tab, dirty, confirm]);

  useEffect(() => {
    if (!selected) return;
    const current = readPublisherLocation();
    const currentTab = current.tab ?? "routes";
    if (current.gateway !== selected || currentTab !== tab) {
      window.history.replaceState({}, "", publisherUrl(selected, tab));
    }
  }, [selected, tab]);

  useEffect(() => {
    let active = true;

    async function checkReadiness() {
      try {
        const next = await api.readyz();
        if (active) setReadiness(next);
      } catch {
        if (active) setReadiness(null);
      }
    }

    void checkReadiness();
    const timer = window.setInterval(checkReadiness, 30_000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, []);

  useEffect(() => {
    // Token mode (and the explicit "use a token instead" fallback).
    if (authState === "loading") return;
    if (authState === "bff" && !forceToken) return;

    const timer = setTimeout(() => {
      void loadIdentity();
      void refresh();
    }, 400);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [appliedToken, forceToken, authState]);

  useEffect(() => {
    if (!gatewaysLoaded) return;
    void load(selected);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected, gatewaysLoaded]);

  async function refreshSubscriptionCounts() {
    if (!selected) return;
    try {
      setSubscriptionCounts(
        await api.subscriptionSummary(NAMESPACE, selected),
      );
    } catch {
      // Counts are advisory; the Subscriptions tab reports real errors.
    }
  }

  useEffect(() => {
    void refreshSubscriptionCounts();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected]);

  async function save(): Promise<boolean> {
    if (!selected) return false;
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
      return true;
    } catch (err) {
      report(err);
      return false;
    } finally {
      setBusy(false);
    }
  }

  async function validate() {
    if (!selected) return;
    setBusy(true);
    try {
      const result = await api.validate(NAMESPACE, selected, bundle);
      setRouteErrors({});
      setPolicyErrors({});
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

  async function confirmRevisionPrune(
    err: unknown,
    action: "Publishing" | "Rolling back",
  ): Promise<boolean | null> {
    if (!(err instanceof ApiError) || err.code !== "revision_limit_reached") {
      return null;
    }
    const details = err.details as
      | {
          limit?: number;
          pruneCount?: number;
          oldest?: { name: string; message?: string };
        }
      | undefined;
    const count = details?.pruneCount ?? 1;
    const oldest = details?.oldest;
    const target = oldest
      ? `, starting with ${oldest.name}${
          oldest.message ? ` (${oldest.message})` : ""
        }`
      : "";
    return confirm({
      title: "Revision limit reached",
      description: `${action} will delete ${count} old revision${
        count === 1 ? "" : "s"
      }${target}.`,
      confirmLabel:
        action === "Publishing" ? "Delete and publish" : "Delete and roll back",
      tone: "danger",
    });
  }

  async function publish(
    overrideMessage?: string,
    confirmDraftChanges = false,
  ): Promise<boolean> {
    if (!selected) return false;
    const publishMessage = (overrideMessage ?? message).trim();
    if (!publishMessage) {
      setNotice({
        kind: "error",
        text: "Add a publish message so the revision explains itself later.",
      });
      return false;
    }

    if (confirmDraftChanges && detail) {
      const routesChanged =
        JSON.stringify(bundle.routes) !== JSON.stringify(detail.bundle.routes);
      const upstreamsChanged =
        JSON.stringify(bundle.upstreams) !==
        JSON.stringify(detail.bundle.upstreams);
      if (routesChanged || upstreamsChanged) {
        const ok = await confirm({
          title: "Publish the whole draft?",
          description:
            "Publishing policies also publishes your unsaved route and upstream changes.",
          confirmLabel: "Publish draft",
        });
        if (!ok) return false;
      }
    }

    setBusy(true);
    try {
      await api.saveDraft(NAMESPACE, selected, bundle);
      let result: {
        revision: string;
        sequence: number;
        hash: string;
        pruned?: string[];
        warnings?: string[];
      };
      try {
        result = await api.publish(NAMESPACE, selected, publishMessage, false);
      } catch (err) {
        const prune = await confirmRevisionPrune(err, "Publishing");
        if (prune === null) throw err;
        if (!prune) {
          setNotice({
            kind: "error",
            text: "Publish cancelled. Delete a revision from History first, or publish again and confirm pruning.",
          });
          return false;
        }
        result = await api.publish(NAMESPACE, selected, publishMessage, true);
      }

      setMessage("");
      setDirty(false);
      const pruned = result.pruned?.length
        ? ` Pruned ${result.pruned.length} old revision(s).`
        : "";
      const warnings = result.warnings?.length
        ? ` Warnings: ${result.warnings.join("; ")}`
        : "";
      setNotice({
        kind: "ok",
        text: `Published ${result.revision} (${result.hash.slice(0, 12)}…). Data planes pick it up within seconds.${pruned}${warnings}`,
      });
      await refresh();
      await load(selected);
      return true;
    } catch (err) {
      report(err);
      return false;
    } finally {
      setBusy(false);
    }
  }

  async function publishPolicies() {
    if (!selected) return;
    const ids = bundle.policies.map((policy) => policy.id);
    const summary = ids.length
      ? `policies: ${ids.slice(0, 3).join(", ")}${
          ids.length > 3 ? ` +${ids.length - 3}` : ""
        }`
      : "policy update";
    await publish(message.trim() || summary, true);
  }

  async function rollback(revision: string) {
    if (!selected) return;

    setBusy(true);
    let preview: RevisionDetail;
    try {
      preview = await api.getRevision(NAMESPACE, selected, revision);
    } catch (err) {
      report(err);
      return;
    } finally {
      setBusy(false);
    }

    const ok = await confirm({
      title: `Review rollback to ${revision}`,
      description:
        "Rolling back publishes this bundle as a new revision and restores it " +
        "to the draft. Unsaved changes will be discarded.",
      details: <RevisionPreview revision={preview} draft={bundle} />,
      confirmLabel: "Roll back and publish",
      tone: "danger",
    });
    if (!ok) return;

    setBusy(true);
    try {
      let result: Awaited<ReturnType<typeof api.rollback>>;
      try {
        result = await api.rollback(NAMESPACE, selected, revision);
      } catch (err) {
        const prune = await confirmRevisionPrune(err, "Rolling back");
        if (prune === null) throw err;
        if (!prune) {
          setNotice({
            kind: "error",
            text: "Rollback cancelled. Delete a revision from History first, or roll back again and confirm pruning.",
          });
          return;
        }
        result = await api.rollback(NAMESPACE, selected, revision, {
          pruneOldest: true,
        });
      }

      setDirty(false);
      const pruned = result.pruned?.length
        ? ` Pruned ${result.pruned.length} old revision(s).`
        : "";
      setNotice({
        kind: "ok",
        text: `Rolled back ${result.rolledBackTo} as ${result.revision}. Data planes pick it up within seconds.${pruned}`,
      });
      await refresh();
      await load(selected);
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  async function removeGateway(force = false) {
    if (!selected) return;

    if (!force) {
      const ok = await confirm({
        title: `Delete gateway ${selected}?`,
        description:
          `This deletes the gateway and its ${revisionCount} revision${
            revisionCount === 1 ? "" : "s"
          } and discards any unsaved draft. ` +
          "Data planes currently serving it keep their last snapshot until they are stopped or redeployed.",
        requireText: selected,
        requireTextLabel: `Type “${selected}” to confirm`,
        confirmLabel: "Delete gateway",
        tone: "danger",
      });
      if (!ok) return;
    }

    setBusy(true);
    try {
      await api.deleteGateway(NAMESPACE, selected, force);
      const name = selected;
      if (gateways.filter((gateway) => gateway.name !== name).length === 0) {
        window.history.replaceState({}, "", publisherUrl("", tab));
      }
      setDetail(null);
      setBundle(emptyBundle());
      setDirty(false);
      setNotice({
        kind: "ok",
        text: `Gateway ${name} deleted. Data planes that were serving it keep their last snapshot.`,
      });
      await refresh();
    } catch (err) {
      if (err instanceof ApiError && err.code === "gateway_in_use" && !force) {
        const details = err.details as
          | {
              products?: Array<{ name: string; subscriptions: number }>;
              productCount?: number;
              subscriptionCount?: number;
              revisionCount?: number;
            }
          | undefined;
        const products = details?.products ?? [];
        const ok = await confirm({
          title: `Delete gateway ${selected}?`,
          description:
            `The gateway still has ${details?.productCount ?? products.length} product${
              (details?.productCount ?? products.length) === 1 ? "" : "s"
            } and ${details?.subscriptionCount ?? 0} subscription${
              (details?.subscriptionCount ?? 0) === 1 ? "" : "s"
            }. Deleting it also removes those products and subscriptions. ` +
            "Data planes already serving it keep their last snapshot.",
          details:
            products.length > 0 ? (
              <ul>
                {products.map((product) => (
                  <li key={product.name}>
                    <code>{product.name}</code> · {product.subscriptions}{" "}
                    subscription
                    {product.subscriptions === 1 ? "" : "s"}
                  </li>
                ))}
              </ul>
            ) : undefined,
          confirmLabel: "Delete gateway and products",
          tone: "danger",
        });
        if (ok) {
          await removeGateway(true);
          return;
        }
        setNotice({ kind: "error", text: "Gateway not deleted." });
        return;
      }
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function deleteRevision(revision: string) {
    if (!selected) return;
    const ok = await confirm({
      title: "Delete revision?",
      description: `${revision} will be removed from history and cannot be restored.`,
      confirmLabel: "Delete revision",
      tone: "danger",
    });
    if (!ok) return;
    setBusy(true);
    try {
      await api.deleteRevision(NAMESPACE, selected, revision);
      setNotice({ kind: "ok", text: `Deleted ${revision}.` });
      await load(selected);
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  async function saveRevisionLimit(clear = false) {
    if (!selected) return;
    if (!clear && limitDraft.trim() === "") {
      setNotice({ kind: "error", text: "History limit cannot be empty." });
      return;
    }
    const value = Number(limitDraft);
    if (!clear && (!Number.isInteger(value) || value < 0)) {
      setNotice({
        kind: "error",
        text: "History limit must be a whole number, 0 or greater. 0 means unlimited.",
      });
      return;
    }
    setBusy(true);
    try {
      await api.updateGatewaySettings(
        NAMESPACE,
        selected,
        clear ? null : value,
      );
      setNotice({
        kind: "ok",
        text: clear
          ? "History limit reset to the control-plane default."
          : `History limit set to ${value === 0 ? "unlimited" : value}.`,
      });
      await refresh();
      await load(selected);
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  }

  async function create() {
    const name = newName.trim();
    if (!isDnsLabel(name)) {
      setCreateError(
        "Use lowercase letters, digits, and hyphens; 1–63 characters, no leading or trailing hyphen.",
      );
      return;
    }
    if (dirty && selected) {
      const ok = await confirm({
        title: "Discard unsaved changes?",
        description: `Creating ${name} will discard the current draft for ${selected}.`,
        confirmLabel: "Discard and create",
        tone: "danger",
      });
      if (!ok) return;
    }
    setBusy(true);
    setCreateError("");
    try {
      const created = await api.createGateway(NAMESPACE, name, emptyBundle());
      const phase =
        created.status.phase && created.status.phase !== "Unknown"
          ? created.status.phase
          : "Pending";
      setGateways((current) =>
        [
          ...current.filter((gateway) => gateway.name !== name),
          { ...created, status: { ...created.status, phase } },
        ].sort((a, b) => a.name.localeCompare(b.name)),
      );
      setGatewaysLoaded(true);
      setGatewaysError("");
      setCreatingGateway(false);
      setNewName("");
      navigate(name, tab);
      setNotice({ kind: "ok", text: `Gateway ${name} created.` });
      // Keep the optimistic Pending entry visible; refresh once the controller
      // has settled the initial status.
      window.setTimeout(() => {
        void refresh();
      }, 2500);
    } catch (err) {
      setCreateError(describeError(err));
      if (err instanceof ApiError && err.status === 401) report(err);
    } finally {
      setBusy(false);
    }
  }

  function refreshPermissions() {
    window.location.assign(
      loginUrl(
        "publisher",
        `${window.location.pathname}${window.location.search}`,
      ),
    );
  }

  async function signOut() {
    // Token mode has no server session; clear the local token either way.
    clearToken();
    try {
      const { logoutUrl } = await logout();
      if (logoutUrl) {
        window.location.assign(logoutUrl);
        return;
      }
    } catch {
      // Fall through to a local reload if logout cannot be reached.
    }
    window.location.reload();
  }

  if (authState === "loading") {
    return (
      <div className="login-screen">
        <p className="muted">Loading…</p>
      </div>
    );
  }

  if (authState === "bff" && !session && !forceToken) {
    return (
      <div className="login-screen">
        <div className="login-card">
          <Brand section="publisher" />
          <ThemeToggle />
          <p className="muted">
            Sign in with your identity provider to manage gateways and publish.
          </p>
          {loginError && <div className="notice error">{loginError}</div>}
          {notice.text && (
            <div className={`notice ${notice.kind}`}>{notice.text}</div>
          )}
          <a className="button primary" href={loginUrl()}>
            Sign in with Keycloak
          </a>
          <button className="link" onClick={() => setForceToken(true)}>
            Use a token instead
          </button>
          <a className="link" href="/developer">
            Developer console
          </a>
        </div>
      </div>
    );
  }

  if (authState === "bff" && session && !canUsePublisherConsole) {
    return (
      <div className="login-screen">
        <div className="login-card">
          <Brand section="publisher" />
          <ThemeToggle />
          <p className="muted">
            {awaitingApproval
              ? "Your account is signed in but has not been approved yet. Ask an administrator to add you to the developers, publishers, or admins group."
              : "This is the publisher console. Your account has developer access only."}
          </p>
          <a className="button primary" href="/developer">
            Open developer console
          </a>
          <button className="link" onClick={refreshPermissions}>
            Refresh permissions
          </button>
          <button className="link" onClick={signOut}>
            Sign out
          </button>
        </div>
      </div>
    );
  }

  const gatewayNeedle = gatewayQuery.trim().toLowerCase();
  const matchingGateways = gateways
    .filter((gateway) => gateway.name.toLowerCase().includes(gatewayNeedle))
    .sort((a, b) => a.name.localeCompare(b.name));
  const selectedGateway = gateways.find(
    (gateway) => gateway.name === selected,
  );
  const pinnedSelected =
    gatewayNeedle &&
    selectedGateway &&
    !matchingGateways.some((gateway) => gateway.name === selected)
      ? selectedGateway
      : null;
  const visibleGateways = pinnedSelected
    ? [pinnedSelected, ...matchingGateways]
    : matchingGateways;

  return (
    <div className="app">
      <header className="topbar">
        <div className="brand-group">
          <Brand section="publisher" />
          <a className="link" href="/developer">
            Developer console
          </a>
          {identity?.roles.includes("admin") && (
            <a className="link" href="/admin">
              Admin
            </a>
          )}
        </div>
        <div className="meta">
          <span className="pill">namespace: {NAMESPACE}</span>
          <ThemeToggle />
          {session ? (
            <>
              <span className="pill">
                {session.name} · {formatRoles(session.roles) || "no roles"}
              </span>
              <button className="link" onClick={refreshPermissions}>
                Refresh permissions
              </button>
              <button className="link" onClick={signOut}>
                Sign out
              </button>
            </>
          ) : (
            <>
              <label className="inline">
                token
                <input
                  type="password"
                  value={tokenValue}
                  placeholder="portal bearer token"
                  onChange={(event) => setTokenValue(event.target.value)}
                  onBlur={(event) => applyToken(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") applyToken(tokenValue);
                  }}
                />
              </label>
              {authState === "bff" && (
                <button
                  className="link"
                  onClick={() => {
                    setForceToken(false);
                    clearToken();
                  }}
                >
                  Sign in instead
                </button>
              )}
              <span className="pill">
                {identity
                  ? `${identity.name} · ${formatRoles(identity.roles) || "no roles"}`
                  : "not authenticated"}
              </span>
            </>
          )}
        </div>
      </header>

      {unauthorized && (
        <div className="auth-banner">
          <strong>Not authorized.</strong>
          {authState === "bff" ? (
            <>
              {" "}
              <a href={loginUrl()}>Sign in with Keycloak</a>, or paste a
              control-plane token into the <em>token</em> field (top right).
            </>
          ) : (
            <> Paste a valid control-plane token into the token field (top right).</>
          )}
        </div>
      )}

      {readiness?.status === "degraded" && (
        <div className="auth-banner">
          <strong>Identity provider degraded.</strong> Keycloak keys could not be
          refreshed. API keys, existing sessions, and the last published snapshot
          still work; new sign-ins may fail. Check the control-plane status API
          for the refresh error.
        </div>
      )}

      <main className="layout">
        <aside className="sidebar">
          <div className="sidebar-head">
            <h2>
              Gateways{" "}
              {gateways.length > 0 && (
                <span className="gateway-count">{gateways.length}</span>
              )}
            </h2>
            <button
              className="link"
              type="button"
              disabled={busy || !canPublish}
              onClick={() => {
                setCreatingGateway((current) => !current);
                setCreateError("");
              }}
            >
              {creatingGateway ? "Cancel" : "+ New"}
            </button>
          </div>

          {creatingGateway && (
            <form
              className="gateway-create"
              onSubmit={(event) => {
                event.preventDefault();
                void create();
              }}
            >
              <label className="field">
                <span>Name</span>
                <input
                  autoFocus
                  value={newName}
                  placeholder="new gateway name"
                  onChange={(event) => {
                    setNewName(event.target.value);
                    setCreateError("");
                  }}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      setCreatingGateway(false);
                      setNewName("");
                      setCreateError("");
                    }
                  }}
                />
              </label>
              <p className="muted small">
                Lowercase letters, digits, and hyphens; 1–63 characters.
              </p>
              {newName.trim().length > 0 && !isDnsLabel(newName.trim()) && (
                <p className="error-text small">
                  Lowercase letters, digits, and hyphens only; no leading or
                  trailing hyphen.
                </p>
              )}
              {createError && (
                <p className="error-text small">{createError}</p>
              )}
              <div className="actions">
                <button
                  className="primary"
                  type="submit"
                  disabled={busy || !isDnsLabel(newName.trim())}
                >
                  Create
                </button>
                <button
                  className="link"
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    setCreatingGateway(false);
                    setNewName("");
                    setCreateError("");
                  }}
                >
                  Cancel
                </button>
              </div>
            </form>
          )}

          {gatewaysError && (
            <div className="gateway-error">
              <span className="error-text small">{gatewaysError}</span>
              <button className="link" type="button" onClick={() => void refresh()}>
                Retry
              </button>
            </div>
          )}

          {!gatewaysLoaded && !gatewaysError && (
            <p className="muted small">Loading gateways…</p>
          )}

          {gatewaysLoaded &&
            !gatewaysError &&
            gateways.length === 0 &&
            !creatingGateway && (
            <div className="gateway-empty">
              <p className="muted small">No gateways yet.</p>
              <button
                className="primary"
                type="button"
                disabled={!canPublish}
                onClick={() => setCreatingGateway(true)}
              >
                Create the first gateway
              </button>
            </div>
          )}

          {gateways.length > 0 && (
            <input
              type="search"
              className="gateway-search"
              value={gatewayQuery}
              placeholder="Filter gateways…"
              aria-label="Filter gateways"
              onChange={(event) => setGatewayQuery(event.target.value)}
            />
          )}

          {gateways.length > 0 && (
            <ul className="gateway-list publisher-gateways">
              {visibleGateways.map((gateway) => {
                const phase = gateway.status.phase ?? "Unknown";
                const counts = gateway.counts;
                const active = gateway.name === selected;
                return (
                  <li key={gateway.name}>
                    <button
                      type="button"
                      className={`gateway-item ${active ? "active" : ""}`}
                      aria-current={active ? "true" : undefined}
                      title={[gateway.status.updatedAt, gateway.status.message]
                        .filter(Boolean)
                        .join(" · ")}
                      onClick={() => selectGateway(gateway.name)}
                    >
                      <span className="gateway-head">
                        <span className="gateway-name" title={gateway.name}>
                          {gateway.name}
                        </span>
                        <span
                          className={`phase phase-${phase.toLowerCase()}`}
                        >
                          {phase}
                        </span>
                      </span>
                      <span className="gateway-meta">
                        {gateway.activeRevision ?? "no active revision"}
                      </span>
                      <span className="gateway-counts">
                        {counts.routes} route{counts.routes === 1 ? "" : "s"} ·{" "}
                        {counts.upstreams} upstream
                        {counts.upstreams === 1 ? "" : "s"} · {counts.policies}{" "}
                        polic{counts.policies === 1 ? "y" : "ies"}
                      </span>
                      {active && dirty && (
                        <span className="dirty gateway-dirty">
                          unsaved draft
                        </span>
                      )}
                    </button>
                  </li>
                );
              })}
            </ul>
          )}

          {gateways.length > 0 &&
            gatewayNeedle &&
            matchingGateways.length === 0 && (
              <p className="muted small">
                {pinnedSelected
                  ? "No other gateways match."
                  : "No gateways match."}
              </p>
            )}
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
                {(
                  [
                    "routes",
                    "upstreams",
                    "policies",
                    "consumers",
                    "catalog",
                    "subscriptions",
                  ] as Tab[]
                ).map((name) => (
                  <button
                    key={name}
                    className={tab === name ? "active" : ""}
                    onClick={() => navigate(selected, name)}
                  >
                    {name}
                    {(name === "routes" ||
                      name === "upstreams" ||
                      name === "policies") && (
                      <span className="count">
                        {name === "routes"
                          ? bundle.routes.length
                          : name === "upstreams"
                            ? bundle.upstreams.length
                            : bundle.policies.length}
                      </span>
                    )}
                    {name === "subscriptions" &&
                      subscriptionCounts.pending > 0 && (
                        <span className="count pending-count">
                          {subscriptionCounts.pending}
                        </span>
                      )}
                  </button>
                ))}
              </nav>

              {tab === "routes" && (
                <RoutesEditor
                  key={selected}
                  bundle={bundle}
                  gateway={selected}
                  onChange={edit}
                  routeErrors={routeErrors}
                />
              )}
              {tab === "upstreams" && (
                <UpstreamsEditor bundle={bundle} onChange={edit} gateway={selected} />
              )}
              {tab === "policies" && (
                <PoliciesEditor
                  key={selected}
                  bundle={bundle}
                  onChange={edit}
                  policyErrors={policyErrors}
                />
              )}
              {tab === "consumers" && <ConsumersPanel canPublish={canPublish} />}
              {tab === "catalog" && (
                <CatalogPanel
                  gateway={selected}
                  savedRoutes={detail?.bundle.routes ?? []}
                  savedUpstreams={(detail?.bundle.upstreams ?? []).map(
                    (upstream) => upstream.id,
                  )}
                  dirtyDraft={dirty}
                  canPublish={canPublish}
                  onSaveDraft={save}
                  onGoToRoutes={() => navigate(selected, "routes")}
                  onImported={() => {
                    void load(selected);
                  }}
                />
              )}
              {tab === "subscriptions" && (
                <SubscriptionsPanel
                  gateway={selected}
                  canPublish={canPublish}
                  onChanged={() => void refreshSubscriptionCounts()}
                />
              )}

              <div className="actions">
                <button onClick={validate} disabled={busy || !canEdit}>
                  Validate
                </button>
                <button onClick={save} disabled={busy || !canEdit}>
                  Save draft
                </button>
                {tab === "policies" && canPublish && (
                  <button
                    className="primary"
                    onClick={() => void publishPolicies()}
                    disabled={busy}
                  >
                    Save & publish
                  </button>
                )}
              </div>

              {tab === "policies" && !canPublish && (
                <p className="muted small">
                  Publishing policy changes needs the publisher role. You can still
                  save the draft.
                </p>
              )}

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
            onClick={() => void publish()}
            disabled={busy || !selected || !canPublish}
          >
            {busy ? "Working…" : "Publish revision"}
          </button>
          {!canPublish && (
            <p className="muted small">
              Publishing needs a token with the <code>publisher</code> role.
            </p>
          )}

          <h3>
            History
            <span className="history-count">
              {revisionCount} / {historyLimit === 0 ? "unlimited" : historyLimit}
            </span>
          </h3>

          <div className="history-limit">
            <label className="inline">
              limit
              <input
                type="number"
                min={0}
                value={limitDraft}
                onChange={(event) => setLimitDraft(event.target.value)}
              />
            </label>
            <button
              className="link"
              onClick={() => saveRevisionLimit(false)}
              disabled={busy || !canPublish}
            >
              save
            </button>
            {detail?.gateway.revisionLimit != null && (
              <button
                className="link"
                onClick={() => saveRevisionLimit(true)}
                disabled={busy || !canPublish}
              >
                use default
              </button>
            )}
          </div>
          <p className="muted small">
            {historyLimit === 0
              ? "History is unlimited. 0 means keep every revision."
              : `Keep at most ${historyLimit} revisions. Publishing at the limit asks before deleting the oldest.`}
          </p>

          {atHistoryLimit && (
            <div className="notice">
              History limit reached. Publishing will ask to delete the oldest
              revision; you can also delete one below first.
            </div>
          )}

          <ol className="revisions">
            {(detail?.revisions ?? []).map((revision) => {
              const active = revision.name === detail?.gateway.activeRevision;
              const policyChanges = revision.policyChanges;
              const policySummary = policyChanges
                ? policyChangeSummary(policyChanges)
                : "";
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
                  {policyChanges && policySummary && (
                    <div
                      className="muted small"
                      title={policyChangeTitle(policyChanges)}
                    >
                      policies: {revision.policies ?? 0} ({policySummary})
                    </div>
                  )}
                  <div className="muted small mono">{revision.hash.slice(0, 16)}…</div>
                  {!active && (
                    <div className="revision-actions">
                      <button
                        className="link"
                        onClick={() => rollback(revision.name)}
                        disabled={busy || !canPublish}
                      >
                        roll back to this
                      </button>
                      <button
                        className="link danger"
                        onClick={() => deleteRevision(revision.name)}
                        disabled={busy || !canPublish}
                      >
                        delete
                      </button>
                    </div>
                  )}
                </li>
              );
            })}
          </ol>

          <div className="gateway-danger">
            <h3>Gateway</h3>
            <p className="muted small">
              Delete this gateway and its revision history. Data planes keep
              their last snapshot until they are stopped or redeployed.
            </p>
            <button
              className="danger"
              onClick={() => removeGateway()}
              disabled={busy || !selected || !canPublish}
            >
              Delete gateway
            </button>
          </div>
        </aside>
      </main>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Editors
// ---------------------------------------------------------------------------

function routeHost(route: RouteSpec): string {
  return route.host?.trim() ?? "";
}

function routeHostLabel(host: string): string {
  return host || "any host";
}

function routeMatches(route: RouteSpec, needle: string): boolean {
  if (!needle) return true;
  return [
    route.id,
    route.host ?? "",
    route.pathPrefix,
    route.upstream,
    route.methods.join(" "),
    route.policies.join(" "),
  ]
    .join(" ")
    .toLowerCase()
    .includes(needle);
}

type RouteGroupMode = "host" | "product" | "import" | "none";

type RouteImportInfo = {
  key: string;
  label: string;
  badge: string;
  meta?: string;
  state?: ApiProductSummary["state"];
  missing?: boolean;
  shared?: boolean;
};

type RouteGroupView = {
  key: string;
  label: string;
  meta?: string;
  state?: ApiProductSummary["state"];
  missing?: boolean;
  shared?: boolean;
  items: Array<{ route: RouteSpec; index: number }>;
};

function RoutesEditor({
  bundle,
  gateway,
  onChange,
  routeErrors,
}: {
  bundle: SpecBundle;
  gateway: string;
  onChange: (bundle: SpecBundle) => void;
  routeErrors: Record<number, string[]>;
}) {
  const [query, setQuery] = useState("");
  const [hostFilter, setHostFilter] = useState("all");
  const [groupBy, setGroupBy] = useState<RouteGroupMode>("host");
  const [products, setProducts] = useState<ApiProductSummary[]>([]);
  const [productsLoaded, setProductsLoaded] = useState(false);
  const [productsError, setProductsError] = useState("");
  const [expanded, setExpanded] = useState<number | null>(
    bundle.routes.length === 1 ? 0 : null,
  );
  const { confirm } = useConfirm();

  useEffect(() => {
    let active = true;
    setProductsLoaded(false);
    setProductsError("");
    if (!gateway) {
      setProducts([]);
      setProductsLoaded(true);
      return () => {
        active = false;
      };
    }
    api
      .listCatalog(NAMESPACE, gateway, 200)
      .then(({ items }) => {
        if (!active) return;
        setProducts(items);
        setProductsLoaded(true);
      })
      .catch((err) => {
        if (!active) return;
        setProducts([]);
        setProductsError(describeError(err));
        setProductsLoaded(true);
      });
    return () => {
      active = false;
    };
  }, [gateway]);

  const update = (index: number, patch: Partial<RouteSpec>) => {
    onChange({
      ...bundle,
      routes: bundle.routes.map((route, i) =>
        i === index ? { ...route, ...patch } : route,
      ),
    });
  };

  const remove = async (index: number) => {
    const route = bundle.routes[index];
    const ok = await confirm({
      title: "Remove route?",
      description: `${
        route.id || route.pathPrefix
      } will be removed from the draft. Save or publish to apply the change.`,
      confirmLabel: "Remove route",
      tone: "danger",
    });
    if (!ok) return;
    onChange({
      ...bundle,
      routes: bundle.routes.filter((_, i) => i !== index),
    });
    setExpanded(null);
  };

  const add = () => {
    const index = bundle.routes.length;
    onChange({
      ...bundle,
      routes: [...bundle.routes, newRoute(bundle.upstreams[0]?.id ?? "")],
    });
    setQuery("");
    setHostFilter("all");
    setExpanded(index);
    setTimeout(() => {
      document
        .getElementById(`route-card-${index}`)
        ?.scrollIntoView({ behavior: "smooth", block: "center" });
    }, 0);
  };

  const hosts = Array.from(new Set(bundle.routes.map(routeHost))).sort((a, b) => {
    if (a === b) return 0;
    if (!a) return 1;
    if (!b) return -1;
    return a.localeCompare(b);
  });

  const needle = query.trim().toLowerCase();
  const idCounts = new Map<string, number>();
  for (const route of bundle.routes) {
    const id = route.id.trim();
    if (id) idCounts.set(id, (idCounts.get(id) ?? 0) + 1);
  }

  const importProducts = products
    .filter((product) => product.openapi)
    .sort((a, b) =>
      (a.title.trim() || a.name).localeCompare(b.title.trim() || b.name),
    );
  const importsByRoute = new Map<string, RouteImportInfo>();
  for (const product of importProducts) {
    const managed = product.openapiRoutes?.length
      ? product.openapiRoutes
      : product.routes.filter((id) => id.startsWith(`import-${product.name}-`));
    const label = product.title.trim() || product.name;
    for (const id of managed) {
      const existing = importsByRoute.get(id);
      if (existing) {
        existing.shared = true;
        continue;
      }
      importsByRoute.set(id, {
        key: `import:${product.name}`,
        label,
        badge: product.name,
        meta:
          label === product.name
            ? product.version
            : `${product.name} · ${product.version}`,
        state: product.state,
        shared: false,
      });
    }
  }

  const allProducts = [...products].sort(
    (a, b) =>
      (a.title.trim() || a.name).localeCompare(b.title.trim() || b.name) ||
      a.name.localeCompare(b.name),
  );
  const productsByRoute = new Map<string, RouteImportInfo>();
  for (const product of allProducts) {
    const managed = product.openapi
      ? product.openapiRoutes?.length
        ? product.openapiRoutes
        : product.routes.filter((id) => id.startsWith(`import-${product.name}-`))
      : product.routes;
    const label = product.title.trim() || product.name;
    for (const id of managed) {
      const existing = productsByRoute.get(id);
      if (existing) {
        existing.shared = true;
        continue;
      }
      productsByRoute.set(id, {
        key: `product:${product.name}`,
        label,
        badge: product.name,
        meta:
          label === product.name
            ? product.version
            : `${product.name} · ${product.version}`,
        state: product.state,
        shared: false,
      });
    }
  }

  const importInfoFor = (route: RouteSpec): RouteImportInfo | null => {
    const known = importsByRoute.get(route.id);
    if (known) return known;
    if (!route.id.startsWith("import-")) return null;
    if (!productsLoaded) {
      return {
        key: "import:loading",
        label: "Imported",
        badge: "loading",
        meta: "loading imports…",
      };
    }
    if (productsError) {
      return {
        key: "import:unresolved",
        label: "Imported",
        badge: "unresolved",
        meta: "imports unavailable",
      };
    }
    return {
      key: "import:missing",
      label: "Imported",
      badge: "missing",
      meta: "product not found",
      missing: true,
    };
  };

  const productSourceFor = (route: RouteSpec): RouteImportInfo | null => {
    if (!productsLoaded) {
      return {
        key: "product:loading",
        label: "Products",
        badge: "loading",
        meta: "loading products…",
      };
    }
    if (productsError) {
      return {
        key: "product:unresolved",
        label: "Products",
        badge: "unresolved",
        meta: "products unavailable",
      };
    }
    const known = productsByRoute.get(route.id);
    if (known) return known;
    if (route.id.startsWith("import-")) {
      return {
        key: "product:orphan",
        label: "Orphaned import",
        badge: "missing",
        meta: "product not found",
        missing: true,
      };
    }
    return null;
  };

  const productMatches = (route: RouteSpec) => {
    if (!needle) return false;
    const info = productSourceFor(route);
    if (!info) return false;
    return `${info.label} ${info.meta ?? ""}`.toLowerCase().includes(needle);
  };

  const visible = bundle.routes
    .map((route, index) => ({ route, index }))
    .filter(({ route, index }) => {
      if (hostFilter !== "all" && routeHost(route) !== hostFilter) return false;
      // Keep the route being edited visible even if it stops matching.
      return (
        index === expanded ||
        routeMatches(route, needle) ||
        productMatches(route)
      );
    });

  const hostGroups: Array<RouteGroupView & { host: string }> = [];
  for (const item of visible) {
    const host = routeHost(item.route);
    const key = `host:${host || "any"}`;
    let group = hostGroups.find((candidate) => candidate.key === key);
    if (!group) {
      group = { key, label: routeHostLabel(host), host, items: [] };
      hostGroups.push(group);
    }
    group.items.push(item);
  }
  hostGroups.sort((a, b) => {
    if (!a.host) return 1;
    if (!b.host) return -1;
    return a.host.localeCompare(b.host);
  });

  const importGroups: RouteGroupView[] = [];
  const manualGroup: RouteGroupView = {
    key: "manual",
    label: "Manual / no OpenAPI import",
    items: [],
  };
  for (const item of visible) {
    const info = importInfoFor(item.route);
    if (!info) {
      manualGroup.items.push(item);
      continue;
    }
    let group = importGroups.find((candidate) => candidate.key === info.key);
    if (!group) {
      group = {
        key: info.key,
        label: info.label,
        meta: info.meta,
        state: info.state,
        missing: info.missing,
        shared: info.shared,
        items: [],
      };
      importGroups.push(group);
    }
    group.items.push(item);
    if (info.shared) group.shared = true;
    if (info.missing) group.missing = true;
  }
  importGroups.sort(
    (a, b) =>
      a.label.localeCompare(b.label) ||
      (a.meta ?? "").localeCompare(b.meta ?? ""),
  );
  if (manualGroup.items.length > 0) {
    importGroups.push(manualGroup);
  }

  const productGroups: RouteGroupView[] = [];
  const noProductGroup: RouteGroupView = {
    key: "product:none",
    label: "No product",
    items: [],
  };
  for (const item of visible) {
    const info = productSourceFor(item.route);
    if (!info) {
      noProductGroup.items.push(item);
      continue;
    }
    let group = productGroups.find((candidate) => candidate.key === info.key);
    if (!group) {
      group = {
        key: info.key,
        label: info.label,
        meta: info.meta,
        state: info.state,
        missing: info.missing,
        shared: info.shared,
        items: [],
      };
      productGroups.push(group);
    }
    group.items.push(item);
    if (info.shared) group.shared = true;
    if (info.missing) group.missing = true;
  }
  productGroups.sort(
    (a, b) =>
      a.label.localeCompare(b.label) ||
      (a.meta ?? "").localeCompare(b.meta ?? ""),
  );
  if (noProductGroup.items.length > 0) {
    productGroups.push(noProductGroup);
  }

  const grouped: RouteGroupView[] =
    groupBy === "host"
      ? hostGroups
      : groupBy === "product"
        ? productGroups
        : groupBy === "import"
          ? importGroups
          : [{ key: "all", label: "", items: visible }];

  const firstError = Object.keys(routeErrors)
    .map(Number)
    .filter((index) => Number.isInteger(index) && index >= 0)
    .sort((a, b) => a - b)[0];

  useEffect(() => {
    if (firstError === undefined) return;
    setExpanded(firstError);
    setQuery("");
    setHostFilter("all");
    setTimeout(() => {
      document
        .getElementById(`route-card-${firstError}`)
        ?.scrollIntoView({ behavior: "smooth", block: "center" });
    }, 0);
  }, [firstError, routeErrors]);

  return (
    <div className="stack routes-editor">
      <div className="record-toolbar">
        <input
          type="search"
          className="record-search"
          value={query}
          placeholder="Search id, path, host, method, upstream, import…"
          onChange={(event) => setQuery(event.target.value)}
        />
        <select
          value={hostFilter}
          onChange={(event) => setHostFilter(event.target.value)}
        >
          <option value="all">all hosts</option>
          {hosts.map((host) => (
            <option key={host || "any"} value={host}>
              {routeHostLabel(host)}
            </option>
          ))}
        </select>
        <label className="inline">
          group
          <select
            value={groupBy}
            onChange={(event) =>
              setGroupBy(event.target.value as RouteGroupMode)
            }
          >
            <option value="host">host</option>
            <option value="product">product</option>
            <option value="import">OpenAPI import</option>
            <option value="none">none</option>
          </select>
        </label>
        <span className="muted small">
          {visible.length} of {bundle.routes.length}
        </span>
        <button className="primary" onClick={add}>
          + Add route
        </button>
      </div>

      {(groupBy === "import" || groupBy === "product") && productsError && (
        <p className="muted small">
          Products could not be loaded ({productsError}). Routes are grouped as
          unresolved.
        </p>
      )}

      {bundle.routes.length === 0 ? (
        <div className="record-empty">
          <p>No routes yet.</p>
          <p className="muted small">
            Add one manually, or import an OpenAPI document from the Catalog tab.
          </p>
          <button className="primary" onClick={add}>
            + Add route
          </button>
        </div>
      ) : visible.length === 0 ? (
        <p className="muted">No routes match this filter.</p>
      ) : (
        grouped.flatMap((group) => {
          const cards = group.items.map(({ route, index }) => (
            <RouteCard
              key={`route-${index}`}
              route={route}
              index={index}
              open={expanded === index}
              upstreams={bundle.upstreams}
              policies={bundle.policies}
              errors={routeErrors[index] ?? []}
              importInfo={importInfoFor(route)}
              showImport={groupBy === "host" || groupBy === "none"}
              duplicateId={
                route.id.trim().length > 0 &&
                (idCounts.get(route.id.trim()) ?? 0) > 1
              }
              onToggle={() =>
                setExpanded((current) => (current === index ? null : index))
              }
              onUpdate={(patch) => update(index, patch)}
              onRemove={() => void remove(index)}
            />
          ));
          if (groupBy === "none") return cards;
          return [
            <div className="record-group-head" key={`head-${group.key}`}>
              <h3>{group.label}</h3>
              {group.meta && (
                <span className="muted small">{group.meta}</span>
              )}
              {group.state && (
                <span className="record-badge">{group.state}</span>
              )}
              {group.missing && (
                <span className="record-badge danger">missing product</span>
              )}
              {group.shared && (
                <span className="record-badge">shared</span>
              )}
              <span className="count">{group.items.length}</span>
            </div>,
            ...cards,
          ];
        })
      )}
    </div>
  );
}

function RouteCard({
  route,
  index,
  open,
  upstreams,
  policies,
  errors,
  duplicateId,
  importInfo,
  showImport,
  onToggle,
  onUpdate,
  onRemove,
}: {
  route: RouteSpec;
  index: number;
  open: boolean;
  upstreams: UpstreamSpec[];
  policies: PolicySpec[];
  errors: string[];
  duplicateId: boolean;
  importInfo?: RouteImportInfo | null;
  showImport?: boolean;
  onToggle: () => void;
  onUpdate: (patch: Partial<RouteSpec>) => void;
  onRemove: () => void;
}) {
  const knownUpstream = upstreams.some((upstream) => upstream.id === route.upstream);
  const unknownPolicies = route.policies.filter(
    (id) => !policies.some((policy) => policy.id === id),
  );

  const togglePolicy = (id: string) => {
    onUpdate({
      policies: route.policies.includes(id)
        ? route.policies.filter((policy) => policy !== id)
        : [...route.policies, id].sort(),
    });
  };

  const toggleMethod = (method: string) => {
    onUpdate({
      methods: route.methods.includes(method)
        ? route.methods.filter((item) => item !== method)
        : [...route.methods, method].sort(),
    });
  };

  return (
    <div
      className={`record-card ${open ? "open" : ""}`}
      id={`route-card-${index}`}
    >
      <div className="record-summary">
        <button
          type="button"
          className="record-toggle"
          aria-expanded={open}
          aria-controls={`route-body-${index}`}
          onClick={onToggle}
        >
          <span className="record-chevron">›</span>
          <span className="record-line">
            <span className="record-line-top">
              <span className="methods">
                {route.methods.length === 0 ? (
                  <span className="method method-any">ANY</span>
                ) : (
                  route.methods.map((method) => (
                    <span
                      key={method}
                      className={
                        HTTP_METHODS.includes(
                          method as (typeof HTTP_METHODS)[number],
                        )
                          ? `method method-${method.toLowerCase()}`
                          : "method method-other"
                      }
                    >
                      {method}
                    </span>
                  ))
                )}
              </span>
              <span className="route-path">{route.pathPrefix || "/"}</span>
            </span>
            <span className="record-meta">
              <span className="mono">{route.id || "no id"}</span>
              {showImport && importInfo && (
                <span
                  className={`record-badge${importInfo.missing ? " danger" : ""}`}
                  title={
                    importInfo.missing
                      ? "This route was imported, but its product is missing"
                      : `Imported by ${importInfo.label}${
                          importInfo.meta ? ` · ${importInfo.meta}` : ""
                        }`
                  }
                >
                  {importInfo.missing
                    ? "import missing"
                    : `import · ${importInfo.badge}`}
                </span>
              )}
              {importInfo?.shared && (
                <span className="record-badge" title="Shared by more than one import">
                  shared import
                </span>
              )}
              <span>{route.upstream || "no upstream"}</span>
              <span>
                {route.policies.length}{" "}
                {route.policies.length === 1 ? "policy" : "policies"}
              </span>
              {route.priority !== 0 && <span>priority {route.priority}</span>}
              {route.exact && <span className="record-badge">exact</span>}
              {route.stripPrefix && <span className="record-badge">strip prefix</span>}
              {duplicateId && (
                <span className="record-badge danger">duplicate id</span>
              )}
              {!knownUpstream && (
                <span className="record-badge danger">unknown upstream</span>
              )}
              {unknownPolicies.length > 0 && (
                <span className="record-badge warn">unknown policy</span>
              )}
              {errors.length > 0 && (
                <span className="record-badge danger">
                  {errors.length} {errors.length === 1 ? "error" : "errors"}
                </span>
              )}
            </span>
          </span>
        </button>
        <div className="record-actions">
          <button className="link danger" type="button" onClick={onRemove}>
            Remove
          </button>
        </div>
      </div>

      {open && (
        <div className="record-body" id={`route-body-${index}`}>
          {errors.length > 0 && (
            <div className="record-errors">
              {errors.map((message) => (
                <div key={message}>{message}</div>
              ))}
            </div>
          )}

          <div className="record-section">
            <span className="record-section-label">Match</span>
            <div className="card-grid">
              <Field label="ID">
                <input
                  value={route.id}
                  onChange={(event) => onUpdate({ id: event.target.value })}
                />
              </Field>
              <Field label="Host">
                <input
                  value={route.host ?? ""}
                  placeholder="any host"
                  onChange={(event) =>
                    onUpdate({ host: event.target.value || undefined })
                  }
                />
              </Field>
              <Field label="Path / prefix">
                <input
                  value={route.pathPrefix}
                  placeholder="/v1/users/{id}"
                  onChange={(event) =>
                    onUpdate({ pathPrefix: event.target.value })
                  }
                />
              </Field>
              {!route.pathPrefix.includes("{") && (
                <label className="check">
                  <input
                    type="checkbox"
                    checked={route.exact}
                    onChange={(event) =>
                      onUpdate({ exact: event.target.checked })
                    }
                  />
                  exact path (no subpaths)
                </label>
              )}
            </div>
            <div className="route-match-row">
              <div className="field">
                <span>Methods</span>
                <div className="method-picker">
                  {HTTP_METHODS.map((method) => (
                    <button
                      key={method}
                      type="button"
                      className={route.methods.includes(method) ? "on" : ""}
                      onClick={() => toggleMethod(method)}
                    >
                      {method}
                    </button>
                  ))}
                </div>
              </div>
              <Field label="Priority">
                <input
                  type="number"
                  value={route.priority}
                  onChange={(event) =>
                    onUpdate({ priority: Number(event.target.value) || 0 })
                  }
                />
              </Field>
            </div>
            <p className="muted small">
              No method selected means every method matches.
            </p>
          </div>

          <div className="record-section">
            <span className="record-section-label">Forward</span>
            <div className="card-grid">
              <Field label="Upstream">
                <select
                  value={route.upstream}
                  onChange={(event) =>
                    onUpdate({ upstream: event.target.value })
                  }
                >
                  {upstreams.map((upstream) => (
                    <option key={upstream.id} value={upstream.id}>
                      {upstream.id}
                    </option>
                  ))}
                  {upstreams.length === 0 && (
                    <option value="">define an upstream first</option>
                  )}
                </select>
              </Field>
              <label className="check">
                <input
                  type="checkbox"
                  checked={route.stripPrefix}
                  onChange={(event) =>
                    onUpdate({ stripPrefix: event.target.checked })
                  }
                />
                strip prefix upstream
              </label>
            </div>
          </div>

          <div className="record-section">
            <span className="record-section-label">Policies</span>
            {policies.length === 0 && unknownPolicies.length === 0 ? (
              <p className="muted small">
                No policies defined. Add them in the Policies tab.
              </p>
            ) : (
              <div className="policy-picker">
                {policies.map((policy) => (
                  <label key={policy.id}>
                    <input
                      type="checkbox"
                      checked={route.policies.includes(policy.id)}
                      onChange={() => togglePolicy(policy.id)}
                    />
                    <span className="mono">{policy.id}</span>
                    <span className="kind">{policy.kind}</span>
                  </label>
                ))}
                {unknownPolicies.map((id) => (
                  <label key={id}>
                    <input
                      type="checkbox"
                      checked
                      onChange={() => togglePolicy(id)}
                    />
                    <span className="mono">{id}</span>
                    <span className="kind warn">undefined</span>
                  </label>
                ))}
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

function UpstreamsEditor({
  bundle,
  onChange,
  gateway,
}: {
  bundle: SpecBundle;
  onChange: (bundle: SpecBundle) => void;
  gateway: string;
}) {
  const [tests, setTests] = useState<Record<string, UpstreamTest[]>>({});
  const [testing, setTesting] = useState("");

  async function testUpstream(upstream: UpstreamSpec) {
    setTesting(upstream.id);
    try {
      const results = await Promise.all(
        upstream.endpoints.map((endpoint) =>
          api.testUpstream(NAMESPACE, gateway, endpoint.host, endpoint.port),
        ),
      );
      setTests((current) => ({ ...current, [upstream.id]: results }));
    } catch (err) {
      setTests((current) => ({
        ...current,
        [upstream.id]: [
          {
            reachable: false,
            address: upstream.id,
            error: describeError(err),
          },
        ],
      }));
    } finally {
      setTesting("");
    }
  }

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
      {/* Key by list position: upstream.id is editable, so it cannot be the key. */}
      {bundle.upstreams.map((upstream, index) => (
        <div className="card" key={index}>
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

          <div className="actions">
            <button
              className="link"
              onClick={() => testUpstream(upstream)}
              disabled={testing === upstream.id}
            >
              {testing === upstream.id ? "Testing…" : "Test upstream"}
            </button>
          </div>

          {(tests[upstream.id] ?? []).map((result) => (
            <div
              key={result.address}
              className={`test-result ${result.reachable ? "ok-text" : "error-text"}`}
            >
              {result.address}:{" "}
              {result.reachable
                ? `reachable (${result.latencyMs ?? 0} ms)`
                : result.error}
            </div>
          ))}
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

function isRecordValue(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asStringArray(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string")
    : [];
}

function policyMatches(policy: PolicySpec, needle: string): boolean {
  if (!needle) return true;
  return [policy.id, policy.kind, JSON.stringify(policy.config)]
    .join(" ")
    .toLowerCase()
    .includes(needle);
}

function policySummary(policy: PolicySpec): string {
  const config = isRecordValue(policy.config) ? policy.config : {};
  switch (policy.kind) {
    case "rate_limit": {
      const rps = typeof config.rps === "number" ? config.rps : 0;
      return `${rps} rps`;
    }
    case "cors":
      return `allow ${
        typeof config.allowOrigin === "string" ? config.allowOrigin : "*"
      }`;
    case "header_transform": {
      const set = isRecordValue(config.responseSet) ? config.responseSet : {};
      const names = Object.keys(set);
      if (names.length === 0) return "no response headers";
      const shown = names.slice(0, 3).join(", ");
      return `${names.length} header${names.length === 1 ? "" : "s"} · ${shown}${
        names.length > 3 ? "…" : ""
      }`;
    }
    case "consumer_auth": {
      const methods = asStringArray(config.methods);
      const bits = [methods.length ? methods.join(" + ") : "api_key"];
      if (config.subscriptions === true) bits.push("subscriptions");
      const consumers = asStringArray(config.consumers);
      if (consumers.length) {
        bits.push(
          `${consumers.length} consumer${consumers.length === 1 ? "" : "s"}`,
        );
      } else if (config.subscriptions !== true) {
        bits.push("any authenticated consumer");
      }
      const scopes = asStringArray(config.scopes);
      if (scopes.length) {
        bits.push(`${scopes.length} scope${scopes.length === 1 ? "" : "s"}`);
      }
      return bits.join(" · ");
    }
    case "api_key": {
      const keys = asStringArray(config.keys);
      const hidden =
        typeof config.keysRedacted === "number" ? config.keysRedacted : null;
      const count = hidden ?? keys.length;
      const header =
        typeof config.header === "string" && config.header
          ? config.header
          : "x-api-key";
      const redacted = hidden === null ? "" : " · redacted";
      return `${count} key${count === 1 ? "" : "s"} · header ${header}${redacted}`;
    }
    default:
      return "unknown kind";
  }
}

function ListInput({
  label,
  values,
  placeholder,
  onChange,
}: {
  label: string;
  values: string[];
  placeholder?: string;
  onChange: (values: string[]) => void;
}) {
  const [text, setText] = useState(values.join(", "));

  useEffect(() => {
    setText(values.join(", "));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [values.join(", ")]);

  return (
    <Field label={label}>
      <input
        value={text}
        placeholder={placeholder}
        onChange={(event) => setText(event.target.value)}
        onBlur={() => onChange(splitList(text))}
        onKeyDown={(event) => {
          if (event.key === "Enter") event.currentTarget.blur();
        }}
      />
    </Field>
  );
}

function PolicyConfigJson({
  config,
  onApply,
}: {
  config: Record<string, unknown>;
  onApply: (config: Record<string, unknown>) => void;
}) {
  const serialized = JSON.stringify(config, null, 2);
  const [raw, setRaw] = useState(serialized);
  const [error, setError] = useState("");

  useEffect(() => {
    setRaw(serialized);
    setError("");
  }, [serialized]);

  const apply = () => {
    try {
      const parsed: unknown = JSON.parse(raw);
      if (!isRecordValue(parsed)) {
        throw new Error("config must be a JSON object");
      }
      onApply(parsed);
      setError("");
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <details className="advanced policy-json">
      <summary>Advanced config JSON</summary>
      <textarea
        className="policy-json-editor"
        spellCheck={false}
        value={raw}
        onChange={(event) => setRaw(event.target.value)}
      />
      {error && <div className="notice error">{error}</div>}
      <div className="actions">
        <button type="button" onClick={apply}>
          Apply config JSON
        </button>
      </div>
    </details>
  );
}

function PoliciesJsonEditor({
  bundle,
  onChange,
}: {
  bundle: SpecBundle;
  onChange: (bundle: SpecBundle) => void;
}) {
  const serialized = JSON.stringify(bundle.policies, null, 2);
  const [raw, setRaw] = useState(serialized);
  const [error, setError] = useState("");

  useEffect(() => {
    setRaw(serialized);
    setError("");
  }, [serialized]);

  const apply = () => {
    try {
      const parsed: unknown = JSON.parse(raw);
      if (!Array.isArray(parsed)) throw new Error("policies must be a JSON array");
      onChange({ ...bundle, policies: parsed as PolicySpec[] });
      setError("");
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <details className="advanced policy-json">
      <summary>Edit all policies as JSON</summary>
      <p className="muted small">
        Applying this replaces the whole policy list. Per-policy forms above stay
        in sync.
      </p>
      <textarea
        className="policy-json-editor"
        spellCheck={false}
        value={raw}
        onChange={(event) => setRaw(event.target.value)}
      />
      {error && <div className="notice error">{error}</div>}
      <div className="actions">
        <button type="button" onClick={apply}>
          Apply all policies
        </button>
      </div>
    </details>
  );
}

function PolicyCard({
  policy,
  index,
  open,
  usage,
  duplicateId,
  errors,
  onToggle,
  onUpdate,
  onRemove,
}: {
  policy: PolicySpec;
  index: number;
  open: boolean;
  usage: string[];
  duplicateId: boolean;
  errors: string[];
  onToggle: () => void;
  onUpdate: (patch: Partial<PolicySpec>) => void;
  onRemove: () => void;
}) {
  const { confirm } = useConfirm();
  const info = policyKindInfo(policy.kind);
  const config = isRecordValue(policy.config) ? policy.config : {};

  const patchConfig = (patch: Record<string, unknown>) => {
    const next: Record<string, unknown> = { ...config };
    for (const [key, value] of Object.entries(patch)) {
      if (value === undefined || value === "") {
        delete next[key];
      } else {
        next[key] = value;
      }
    }
    onUpdate({ config: next });
  };

  const changeKind = async (kind: PolicyKind) => {
    if (kind === policy.kind) return;
    const ok = await confirm({
      title: "Change policy kind?",
      description:
        "Changing the policy kind resets its current configuration. This only changes the draft.",
      confirmLabel: "Change kind",
      tone: "danger",
    });
    if (!ok) return;
    onUpdate({ kind, config: defaultPolicyConfig(kind) });
  };

  const responseSet = isRecordValue(config.responseSet)
    ? config.responseSet
    : {};
  const headerRows = Object.entries(responseSet).map(
    ([name, value]) => [name, String(value)] as [string, string],
  );

  const writeHeaders = (rows: Array<[string, string]>) => {
    const next: Record<string, string> = {};
    for (const [name, value] of rows) next[name] = value;
    patchConfig({ responseSet: next });
  };

  const renameHeader = (row: number, name: string) => {
    writeHeaders(
      headerRows.map((entry, i) =>
        i === row ? [name, entry[1]] : entry,
      ),
    );
  };

  const setHeaderValue = (row: number, value: string) => {
    writeHeaders(
      headerRows.map((entry, i) =>
        i === row ? [entry[0], value] : entry,
      ),
    );
  };

  const addHeader = () => {
    let name = "x-header";
    let suffix = 2;
    while (responseSet[name] !== undefined) {
      name = `x-header-${suffix}`;
      suffix += 1;
    }
    writeHeaders([...headerRows, [name, ""]]);
  };

  const removeHeader = (row: number) => {
    writeHeaders(headerRows.filter((_, i) => i !== row));
  };

  const keys = asStringArray(config.keys);
  const setKeys = (next: string[]) => patchConfig({ keys: next });

  const methods = asStringArray(config.methods);
  const effectiveMethods = methods.length ? methods : ["api_key"];
  const toggleMethod = (method: string) => {
    const selected = effectiveMethods.includes(method);
    if (selected && effectiveMethods.length === 1) return;
    const next = selected
      ? effectiveMethods.filter((item) => item !== method)
      : [...effectiveMethods, method].sort();
    patchConfig({ methods: next });
  };

  const renderConfig = () => {
    switch (policy.kind) {
      case "rate_limit":
        return (
          <div className="card-grid">
            <Field label="Requests per second">
              <input
                type="number"
                min={1}
                value={typeof config.rps === "number" ? config.rps : 0}
                onChange={(event) =>
                  patchConfig({ rps: Number(event.target.value) || 0 })
                }
              />
            </Field>
          </div>
        );
      case "cors":
        return (
          <>
            <div className="card-grid">
              <Field label="Allow origin">
                <input
                  value={
                    typeof config.allowOrigin === "string"
                      ? config.allowOrigin
                      : ""
                  }
                  placeholder="*"
                  onChange={(event) =>
                    patchConfig({ allowOrigin: event.target.value })
                  }
                />
              </Field>
            </div>
            <p className="muted small">Leave blank to allow any origin.</p>
          </>
        );
      case "header_transform":
        return (
          <>
            <div className="config-rows">
              {headerRows.length === 0 ? (
                <p className="muted small">No response headers yet.</p>
              ) : (
                headerRows.map(([name, value], row) => (
                  <div className="config-row" key={row}>
                    <input
                      value={name}
                      placeholder="header name"
                      onChange={(event) => renameHeader(row, event.target.value)}
                    />
                    <input
                      value={value}
                      placeholder="value"
                      onChange={(event) =>
                        setHeaderValue(row, event.target.value)
                      }
                    />
                    <button
                      className="link danger"
                      type="button"
                      onClick={() => removeHeader(row)}
                      aria-label={`Remove ${name || "header"}`}
                    >
                      ×
                    </button>
                  </div>
                ))
              )}
            </div>
            <div className="actions">
              <button className="link" type="button" onClick={addHeader}>
                + header
              </button>
            </div>
          </>
        );
      case "api_key":
        return (
          <>
            <div className="card-grid">
              <Field label="Header">
                <input
                  value={typeof config.header === "string" ? config.header : ""}
                  placeholder="x-api-key"
                  onChange={(event) =>
                    patchConfig({ header: event.target.value })
                  }
                />
              </Field>
            </div>
            <div className="config-rows">
              {keys.length === 0 ? (
                <p className="muted small">
                  No keys yet. Validation needs at least one.
                </p>
              ) : (
                keys.map((key, row) => (
                  <div className="config-row single" key={row}>
                    <input
                      value={key}
                      placeholder="k_live_…"
                      onChange={(event) =>
                        setKeys(
                          keys.map((item, i) =>
                            i === row ? event.target.value : item,
                          ),
                        )
                      }
                    />
                    <button
                      className="link danger"
                      type="button"
                      onClick={() =>
                        setKeys(keys.filter((_, i) => i !== row))
                      }
                      aria-label="Remove key"
                    >
                      ×
                    </button>
                  </div>
                ))
              )}
            </div>
            <div className="actions">
              <button
                className="link"
                type="button"
                onClick={() => setKeys([...keys, ""])}
              >
                + key
              </button>
            </div>
            <p className="muted small">
              Keys are stored in plaintext in the draft and every published
              revision. Prefer consumer auth.
            </p>
          </>
        );
      case "consumer_auth":
        return (
          <>
            <div className="card-grid">
              <div className="field">
                <span>Methods</span>
                <div className="policy-methods">
                  {["api_key", "oauth2"].map((method) => (
                    <label className="check" key={method}>
                      <input
                        type="checkbox"
                        checked={effectiveMethods.includes(method)}
                        disabled={
                          effectiveMethods.includes(method) &&
                          effectiveMethods.length === 1
                        }
                        onChange={() => toggleMethod(method)}
                      />
                      {method}
                    </label>
                  ))}
                </div>
              </div>
              <Field label="Header">
                <input
                  value={typeof config.header === "string" ? config.header : ""}
                  placeholder="x-api-key"
                  onChange={(event) =>
                    patchConfig({ header: event.target.value })
                  }
                />
              </Field>
            </div>
            <label className="check">
              <input
                type="checkbox"
                checked={config.subscriptions === true}
                onChange={(event) =>
                  patchConfig({
                    subscriptions: event.target.checked || undefined,
                  })
                }
              />
              require an approved catalog subscription
            </label>
            <div className="card-grid">
              <ListInput
                label="Consumers"
                values={asStringArray(config.consumers)}
                placeholder="acme, globex (blank = any)"
                onChange={(values) =>
                  patchConfig({ consumers: values.length ? values : undefined })
                }
              />
              <ListInput
                label="OAuth scopes"
                values={asStringArray(config.scopes)}
                placeholder="orders:read, orders:write"
                onChange={(values) =>
                  patchConfig({ scopes: values.length ? values : undefined })
                }
              />
            </div>
            <p className="muted small">
              {asStringArray(config.consumers).length === 0 &&
              config.subscriptions !== true
                ? "Any authenticated consumer can use this policy."
                : "Only listed consumers and approved subscriptions can use this policy."}
            </p>
          </>
        );
      default:
        return (
          <p className="muted small">
            Unknown policy kind. Use the JSON editor below to inspect its config.
          </p>
        );
    }
  };

  return (
    <div
      className={`record-card ${open ? "open" : ""}`}
      id={`policy-card-${index}`}
    >
      <div className="record-summary">
        <button
          type="button"
          className="record-toggle"
          aria-expanded={open}
          aria-controls={`policy-body-${index}`}
          onClick={onToggle}
        >
          <span className="record-chevron">›</span>
          <span className="record-line">
            <span className="record-line-top">
              <span className={`policy-kind kind-${policy.kind}`}>
                {info.label}
              </span>
              <span className="policy-id mono">{policy.id || "no id"}</span>
            </span>
            <span className="policy-summary">{policySummary(policy)}</span>
            <span className="record-meta">
              <span>
                {usage.length} {usage.length === 1 ? "route" : "routes"}
              </span>
              {info.legacy && <span className="record-badge warn">legacy</span>}
              {duplicateId && (
                <span className="record-badge danger">duplicate id</span>
              )}
              {errors.length > 0 && (
                <span className="record-badge danger">
                  {errors.length} {errors.length === 1 ? "error" : "errors"}
                </span>
              )}
            </span>
          </span>
        </button>
        <div className="record-actions">
          <button className="link danger" type="button" onClick={onRemove}>
            Delete
          </button>
        </div>
      </div>

      {open && (
        <div className="record-body" id={`policy-body-${index}`}>
          {errors.length > 0 && (
            <div className="record-errors">
              {errors.map((message) => (
                <div key={message}>{message}</div>
              ))}
            </div>
          )}

          <div className="record-section">
            <span className="record-section-label">Identity</span>
            <div className="card-grid">
              <Field label="ID">
                <input
                  value={policy.id}
                  onChange={(event) => onUpdate({ id: event.target.value })}
                />
              </Field>
              <Field label="Kind">
                <select
                  value={policy.kind}
                  onChange={(event) =>
                    void changeKind(event.target.value as PolicyKind)
                  }
                >
                  {POLICY_KINDS.map((kind) => (
                    <option key={kind.kind} value={kind.kind}>
                      {kind.label}
                    </option>
                  ))}
                  {!POLICY_KINDS.some((kind) => kind.kind === policy.kind) && (
                    <option value={policy.kind}>{policy.kind} (unknown)</option>
                  )}
                </select>
              </Field>
            </div>
            <p className="muted small">{info.description}</p>
          </div>

          <div className="record-section">
            <span className="record-section-label">Configuration</span>
            {renderConfig()}
          </div>

          {usage.length > 0 && (
            <div className="record-section">
              <span className="record-section-label">Used by</span>
              <div className="policy-usage">
                {usage.map((route) => (
                  <span className="policy-usage-route mono" key={route}>
                    {route}
                  </span>
                ))}
              </div>
            </div>
          )}

          <PolicyConfigJson
            config={config}
            onApply={(config) => onUpdate({ config })}
          />
        </div>
      )}
    </div>
  );
}

function PoliciesEditor({
  bundle,
  onChange,
  policyErrors,
}: {
  bundle: SpecBundle;
  onChange: (bundle: SpecBundle) => void;
  policyErrors: Record<number, string[]>;
}) {
  const [query, setQuery] = useState("");
  const [kindFilter, setKindFilter] = useState<"all" | PolicyKind>("all");
  const [addKind, setAddKind] = useState<PolicyKind>("consumer_auth");
  const [expanded, setExpanded] = useState<number | null>(
    bundle.policies.length === 1 ? 0 : null,
  );
  const { confirm } = useConfirm();

  const update = (index: number, patch: Partial<PolicySpec>) => {
    onChange({
      ...bundle,
      policies: bundle.policies.map((policy, i) =>
        i === index ? { ...policy, ...patch } : policy,
      ),
    });
  };

  const usage = new Map<string, string[]>();
  for (const route of bundle.routes) {
    for (const id of route.policies) {
      const routes = usage.get(id) ?? [];
      routes.push(route.id);
      usage.set(id, routes);
    }
  }

  const remove = async (index: number) => {
    const policy = bundle.policies[index];
    const usedBy = usage.get(policy.id) ?? [];
    const ok = await confirm({
      title: "Delete policy?",
      description: usedBy.length
        ? `${policy.id} is attached to ${usedBy.length} route${
            usedBy.length === 1 ? "" : "s"
          }. Removing it also detaches it from those routes in the draft.`
        : `${policy.id} will be removed from the draft.`,
      details:
        usedBy.length > 0 ? (
          <ul>
            {usedBy.map((route) => (
              <li key={route}>
                <code>{route}</code>
              </li>
            ))}
          </ul>
        ) : undefined,
      confirmLabel: "Delete policy",
      tone: "danger",
    });
    if (!ok) return;
    onChange({
      ...bundle,
      policies: bundle.policies.filter((_, i) => i !== index),
      routes: usedBy.length
        ? bundle.routes.map((route) =>
            route.policies.includes(policy.id)
              ? {
                  ...route,
                  policies: route.policies.filter((id) => id !== policy.id),
                }
              : route,
          )
        : bundle.routes,
    });
    setExpanded(null);
  };

  const add = () => {
    const index = bundle.policies.length;
    onChange({
      ...bundle,
      policies: [...bundle.policies, newPolicy(addKind)],
    });
    setQuery("");
    setKindFilter("all");
    setExpanded(index);
    setTimeout(() => {
      document
        .getElementById(`policy-card-${index}`)
        ?.scrollIntoView({ behavior: "smooth", block: "center" });
    }, 0);
  };

  const idCounts = new Map<string, number>();
  for (const policy of bundle.policies) {
    const id = policy.id.trim();
    if (id) idCounts.set(id, (idCounts.get(id) ?? 0) + 1);
  }

  const needle = query.trim().toLowerCase();
  const visible = bundle.policies
    .map((policy, index) => ({ policy, index }))
    .filter(({ policy, index }) => {
      if (kindFilter !== "all" && policy.kind !== kindFilter) return false;
      return index === expanded || policyMatches(policy, needle);
    });

  const groups: Array<{
    key: string;
    label: string;
    items: typeof visible;
  }> = POLICY_KINDS.map((kind) => ({
    key: kind.kind,
    label: kind.label,
    items: visible.filter(({ policy }) => policy.kind === kind.kind),
  })).filter((group) => group.items.length > 0);

  const knownKinds = new Set(POLICY_KINDS.map((kind) => kind.kind));
  const other = visible.filter(({ policy }) => !knownKinds.has(policy.kind));
  if (other.length > 0) {
    groups.push({ key: "other", label: "Other", items: other });
  }

  const firstError = Object.keys(policyErrors)
    .map(Number)
    .filter((index) => Number.isInteger(index) && index >= 0)
    .sort((a, b) => a - b)[0];

  useEffect(() => {
    if (firstError === undefined) return;
    setExpanded(firstError);
    setQuery("");
    setKindFilter("all");
    setTimeout(() => {
      document
        .getElementById(`policy-card-${firstError}`)
        ?.scrollIntoView({ behavior: "smooth", block: "center" });
    }, 0);
  }, [firstError, policyErrors]);

  return (
    <div className="stack">
      <p className="muted small">
        Policies are attached to routes by id. Changes stay in the draft until
        you save and publish.
      </p>

      <div className="record-toolbar">
        <input
          type="search"
          className="record-search"
          value={query}
          placeholder="Search id, kind, or config…"
          onChange={(event) => setQuery(event.target.value)}
        />
        <select
          value={kindFilter}
          onChange={(event) =>
            setKindFilter(event.target.value as "all" | PolicyKind)
          }
        >
          <option value="all">all kinds</option>
          {POLICY_KINDS.map((kind) => (
            <option key={kind.kind} value={kind.kind}>
              {kind.label}
            </option>
          ))}
        </select>
        <span className="muted small">
          {visible.length} of {bundle.policies.length}
        </span>
        <div className="record-add">
          <select
            value={addKind}
            aria-label="new policy kind"
            onChange={(event) => setAddKind(event.target.value as PolicyKind)}
          >
            {POLICY_KINDS.map((kind) => (
              <option key={kind.kind} value={kind.kind}>
                {kind.label}
              </option>
            ))}
          </select>
          <button className="primary" onClick={add}>
            + Add policy
          </button>
        </div>
      </div>

      {bundle.policies.length === 0 ? (
        <div className="record-empty">
          <p>No policies yet.</p>
          <p className="muted small">
            Start with consumer authentication or a rate limit, then attach the
            policy from a route.
          </p>
          <button className="primary" onClick={add}>
            + Add policy
          </button>
        </div>
      ) : visible.length === 0 ? (
        <p className="muted">No policies match this filter.</p>
      ) : (
        groups.map((group) => (
          <section className="record-group" key={group.key}>
            <div className="record-group-head">
              <h3>{group.label}</h3>
              <span className="count">{group.items.length}</span>
            </div>
            {group.items.map(({ policy, index }) => (
              <PolicyCard
                key={index}
                policy={policy}
                index={index}
                open={expanded === index}
                usage={usage.get(policy.id) ?? []}
                duplicateId={
                  policy.id.trim().length > 0 &&
                  (idCounts.get(policy.id.trim()) ?? 0) > 1
                }
                errors={policyErrors[index] ?? []}
                onToggle={() =>
                  setExpanded((current) => (current === index ? null : index))
                }
                onUpdate={(patch) => update(index, patch)}
                onRemove={() => void remove(index)}
              />
            ))}
          </section>
        ))
      )}

      <PoliciesJsonEditor bundle={bundle} onChange={onChange} />
    </div>
  );
}

// ---------------------------------------------------------------------------
// Bits
// ---------------------------------------------------------------------------

function CatalogPanel({
  gateway,
  savedRoutes,
  savedUpstreams,
  dirtyDraft,
  canPublish,
  onSaveDraft,
  onGoToRoutes,
  onImported,
}: {
  gateway: string;
  savedRoutes: RouteSpec[];
  savedUpstreams: string[];
  dirtyDraft: boolean;
  canPublish: boolean;
  onSaveDraft: () => Promise<boolean>;
  onGoToRoutes: () => void;
  onImported?: () => void;
}) {
  const [products, setProducts] = useState<ApiProductSummary[]>([]);
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const [createMode, setCreateMode] = useState<ProductCreateMode | null>(null);
  const [created, setCreated] = useState<{
    product: ApiProductSummary;
    message: string;
  } | null>(null);
  const [highlight, setHighlight] = useState("");
  const [reimport, setReimport] = useState<ApiProductSummary | null>(null);
  const [docsFor, setDocsFor] = useState<ApiProductSummary | null>(null);
  const [specFor, setSpecFor] = useState<ApiProductSummary | null>(null);
  const [lifecycleFor, setLifecycleFor] = useState<ApiProductSummary | null>(
    null,
  );
  const { confirm } = useConfirm();

  useEffect(() => {
    if (!highlight) return;
    const timer = window.setTimeout(() => setHighlight(""), 5000);
    return () => window.clearTimeout(timer);
  }, [highlight]);

  async function load() {
    try {
      const { items } = await api.listCatalog(NAMESPACE, gateway || undefined);
      setProducts(items);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  useEffect(() => {
    setCreated(null);
    setHighlight("");
    setCreateMode(null);
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [gateway]);

  async function handleCreated(
    product: ApiProductSummary,
    message: string,
    options: { imported: boolean },
  ) {
    setCreateMode(null);
    setCreated({ product, message });
    setHighlight(product.name);
    await load();
    if (options.imported) onImported?.();
  }

  async function update(
    product: ApiProductSummary,
    patch: {
      state?: "draft" | "published";
      listed?: boolean;
    },
  ) {
    setBusy(true);
    try {
      await api.updateProduct(NAMESPACE, product.name, patch);
      setNotice({
        kind: "ok",
        text:
          patch.state === "published"
            ? `${product.name} published.`
            : patch.state === "draft"
              ? `${product.name} unpublished.`
              : patch.listed
                ? `${product.name} is now listed in the developer portal.`
                : `${product.name} is no longer listed, but direct links still work.`,
      });
      await load();
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function remove(product: ApiProductSummary, force = false) {
    if (!force) {
      const ok = await confirm({
        title: "Delete product?",
        description: `${product.name} will be removed from the catalog.`,
        confirmLabel: "Delete product",
        tone: "danger",
      });
      if (!ok) return;
    }
    setBusy(true);
    try {
      await api.deleteProduct(NAMESPACE, product.name, force);
      setNotice({ kind: "ok", text: `Product ${product.name} deleted.` });
      await load();
    } catch (err) {
      if (err instanceof ApiError && err.code === "product_in_use") {
        const ok = await confirm({
          title: "Delete product and subscriptions?",
          description:
            "This product still has subscriptions. Deleting it also removes those subscriptions and revokes access on the next snapshot.",
          confirmLabel: "Delete product and subscriptions",
          tone: "danger",
        });
        if (ok) {
          await remove(product, true);
          return;
        }
      }
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function copyLink(product: ApiProductSummary) {
    const link = `${window.location.origin}${product.portalPath ?? `/developer/catalog/${product.name}`}`;
    try {
      await navigator.clipboard.writeText(link);
      setNotice({ kind: "ok", text: `Copied ${link}` });
    } catch {
      setNotice({ kind: "error", text: `Direct link: ${link}` });
    }
  }

  return (
    <div className="stack">
      <p className="muted small">
        Products group routes from this gateway. Publishing makes access
        approvable; the listed toggle controls developer-portal discovery.
        Unlisted products stay available by direct link.
      </p>

      <div className="catalog-toolbar">
        <span className="muted small">
          {products.length} product{products.length === 1 ? "" : "s"} on this
          gateway
        </span>
        <div className="catalog-toolbar-actions">
          <button
            className="link"
            disabled={!canPublish}
            onClick={() => setCreateMode("openapi")}
          >
            Import OpenAPI
          </button>
          <button
            className="primary"
            disabled={!canPublish}
            onClick={() => setCreateMode("manual")}
          >
            + New product
          </button>
        </div>
      </div>

      {!canPublish && (
        <p className="muted small">
          You need the publisher role to create or change products.
        </p>
      )}

      {created && (
        <div className="product-created" role="status" aria-live="polite">
          <div>
            <strong>{created.product.title}</strong>{" "}
            <span className="muted small">
              {created.product.name} · {created.product.version} · draft
            </span>
            <div className="muted small">{created.message}</div>
          </div>
          <div className="product-created-actions">
            <button
              className="primary"
              disabled={busy || !canPublish}
              onClick={() => {
                const product = created.product;
                setCreated(null);
                void update(product, { state: "published" });
              }}
            >
              Publish
            </button>
            <button
              className="link"
              onClick={() => {
                void copyLink(created.product);
              }}
            >
              Copy link
            </button>
            <button className="link" onClick={() => setCreated(null)}>
              Dismiss
            </button>
          </div>
        </div>
      )}

      {products.length === 0 ? (
        <div className="catalog-empty">
          <strong>No API products yet</strong>
          <p className="muted small">
            Products group routes so developers can discover them and request
            access. Start from existing routes, or import an OpenAPI document.
          </p>
          <div className="actions">
            <button
              className="primary"
              disabled={!canPublish}
              onClick={() => setCreateMode("manual")}
            >
              Create product
            </button>
            <button
              disabled={!canPublish}
              onClick={() => setCreateMode("openapi")}
            >
              Import OpenAPI
            </button>
          </div>
        </div>
      ) : (
        <table className="cred-table catalog-table">
          <thead>
            <tr>
              <th>Product</th>
              <th>Routes</th>
              <th>State</th>
              <th>Portal</th>
              <th>Subscriptions</th>
              <th className="actions-heading">Actions</th>
            </tr>
          </thead>
          <tbody>
            {products.map((product) => (
              <tr
                key={product.name}
                className={
                  highlight === product.name ? "row-highlight" : undefined
                }
              >
                <td>
                  <div>
                    <strong>{product.title}</strong>{" "}
                    <span className="muted small">{product.version}</span>{" "}
                    {product.stability && (
                      <span className={`stability stability-${product.stability}`}>
                        {product.stability}
                      </span>
                    )}{" "}
                    {product.deprecated && (
                      <span className="stability stability-deprecated">
                        deprecated
                      </span>
                    )}
                  </div>
                  <div className="muted small mono">{product.name}</div>
                  {product.family && product.family !== product.name && (
                    <div className="muted small">family · {product.family}</div>
                  )}
                  {product.openapi && (
                    <div className="muted small">
                      {product.operationCount ?? 0} operations ·{" "}
                      <button
                        className="link"
                        type="button"
                        onClick={() => setSpecFor(product)}
                      >
                        raw spec
                      </button>
                    </div>
                  )}
                </td>
                <td className="small">{product.routes.join(", ")}</td>
                <td>
                  <span
                    className={`phase phase-${product.state === "published" ? "ready" : "pending"}`}
                  >
                    {product.state}
                  </span>
                </td>
                <td>
                  {product.state === "published" ? (
                    <button
                      className="link"
                      disabled={busy || !canPublish}
                      onClick={() =>
                        update(product, { listed: !product.listed })
                      }
                    >
                      {product.listed ? "listed" : "unlisted"}
                    </button>
                  ) : (
                    <span className="muted small">—</span>
                  )}
                </td>
                <td className="small">
                  {product.pendingSubscriptions} pending ·{" "}
                  {product.approvedSubscriptions} approved
                </td>
                <td>
                  <div className="row-actions">
                    <button
                      className="link"
                      onClick={() => setLifecycleFor(product)}
                    >
                      Lifecycle
                    </button>
                    {product.openapi && (
                      <button
                        className="link"
                        onClick={() => setDocsFor(product)}
                      >
                        API reference
                      </button>
                    )}
                    {product.openapi && (
                      <button
                        className="link"
                        disabled={busy || !canPublish}
                        onClick={() => setReimport(product)}
                      >
                        Update spec
                      </button>
                    )}
                    {product.state === "published" ? (
                      <>
                        <button
                          className="link"
                          disabled={busy || !canPublish}
                          onClick={() => update(product, { state: "draft" })}
                        >
                          Unpublish
                        </button>
                        <button
                          className="link"
                          onClick={() => copyLink(product)}
                        >
                          Copy link
                        </button>
                      </>
                    ) : (
                      <button
                        className="primary"
                        disabled={busy || !canPublish}
                        onClick={() => update(product, { state: "published" })}
                      >
                        Publish
                      </button>
                    )}
                    <button
                      className="link danger"
                      disabled={busy || !canPublish}
                      onClick={() => remove(product)}
                    >
                      Delete
                    </button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      {reimport && (
        <OpenApiReimportDialog
          product={reimport}
          upstreamIds={savedUpstreams}
          canPublish={canPublish}
          onClose={() => setReimport(null)}
          onApplied={async (message) => {
            setReimport(null);
            setNotice({ kind: "ok", text: message });
            await load();
            onImported?.();
          }}
        />
      )}

      {specFor && (
        <SpecViewer
          product={specFor.name}
          namespace={NAMESPACE}
          title={specFor.title}
          onClose={() => setSpecFor(null)}
        />
      )}

      {lifecycleFor && (
        <ProductLifecycleDialog
          product={lifecycleFor}
          products={products}
          onClose={() => setLifecycleFor(null)}
          onSaved={async (message) => {
            setLifecycleFor(null);
            setNotice({ kind: "ok", text: message });
            await load();
          }}
        />
      )}

      {docsFor && (
        <div className="card reimport">
          <div className="spread">
            <strong>{docsFor.title} · API reference</strong>
            <button className="link" onClick={() => setDocsFor(null)}>
              Close
            </button>
          </div>
          <Suspense
            fallback={<p className="muted small">Loading API reference…</p>}
          >
            <ApiDocs product={docsFor.name} namespace={NAMESPACE} />
          </Suspense>
        </div>
      )}

      {createMode && (
        <ProductCreateDialog
          namespace={NAMESPACE}
          gateway={gateway}
          initialMode={createMode}
          savedRoutes={savedRoutes}
          savedUpstreams={savedUpstreams}
          products={products}
          canPublish={canPublish}
          dirtyDraft={dirtyDraft}
          onSaveDraft={onSaveDraft}
          onGoToRoutes={() => {
            setCreateMode(null);
            onGoToRoutes();
          }}
          onClose={() => setCreateMode(null)}
          onCreated={handleCreated}
        />
      )}

      {notice.text && <div className={`notice ${notice.kind}`}>{notice.text}</div>}
    </div>
  );
}

function ProductLifecycleDialog({
  product,
  products,
  onClose,
  onSaved,
}: {
  product: ApiProductSummary;
  products: ApiProductSummary[];
  onClose: () => void;
  onSaved: (message: string) => void | Promise<void>;
}) {
  const [family, setFamily] = useState(product.family ?? product.name);
  const [version, setVersion] = useState(product.version);
  const [deprecated, setDeprecated] = useState(Boolean(product.deprecated));
  const [sunsetAt, setSunsetAt] = useState(product.sunsetAt ?? "");
  const [replacement, setReplacement] = useState(product.replacement ?? "");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });

  const versionOk = /^v\d+(?:(alpha|beta|rc)\d+)?$/.test(version.trim());
  const familyName = family.trim();
  const replacements = products.filter(
    (item) =>
      item.name !== product.name &&
      (item.family ?? item.name) === familyName,
  );
  const replacementMissing =
    replacement.trim().length > 0 &&
    !replacements.some((item) => item.name === replacement.trim()) &&
    replacement.trim() !== product.replacement;

  async function save() {
    if (!versionOk) {
      setNotice({
        kind: "error",
        text: "Version must look like v1, v1beta2, or v2alpha1.",
      });
      return;
    }
    setBusy(true);
    try {
      await api.updateProduct(NAMESPACE, product.name, {
        family: familyName || undefined,
        version: version.trim(),
        deprecated,
        sunsetAt: sunsetAt.trim() || null,
        replacement: replacement.trim(),
      });
      await onSaved(`Lifecycle updated for ${product.name}.`);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="card reimport">
      <div className="spread">
        <strong>{product.title} · lifecycle</strong>
        <button className="link" onClick={onClose} disabled={busy}>
          Close
        </button>
      </div>
      <p className="muted small">
        URI versioning: every route in this product must start with{" "}
        <code>/{version.trim() || "v1"}</code>. Deprecated versions keep serving
        existing subscriptions but reject new ones.
      </p>

      <div className="card-grid">
        <Field label="Family">
          <input
            value={family}
            placeholder={product.name}
            onChange={(event) => setFamily(event.target.value)}
          />
        </Field>
        <Field label="Version">
          <input
            value={version}
            placeholder="v1, v1beta2, v2alpha1"
            onChange={(event) => setVersion(event.target.value)}
          />
        </Field>
        <Field label="Sunset at">
          <input
            value={sunsetAt}
            placeholder="2027-06-01"
            onChange={(event) => setSunsetAt(event.target.value)}
          />
        </Field>
        <Field label="Replacement">
          <select
            value={replacement}
            onChange={(event) => setReplacement(event.target.value)}
          >
            <option value="">no replacement</option>
            {replacements.map((item) => (
              <option key={item.name} value={item.name}>
                {item.name} ({item.version})
              </option>
            ))}
            {replacementMissing && (
              <option value={replacement.trim()}>
                {replacement.trim()} (not in this family)
              </option>
            )}
          </select>
        </Field>
      </div>

      <label className="check">
        <input
          type="checkbox"
          checked={deprecated}
          onChange={(event) => setDeprecated(event.target.checked)}
        />
        deprecated (block new subscriptions)
      </label>

      {!versionOk && (
        <div className="notice error">
          Version must be <code>v1</code>, <code>v1beta2</code>, or{" "}
          <code>v2alpha1</code>.
        </div>
      )}

      <div className="actions">
        <button className="primary" onClick={save} disabled={busy || !versionOk}>
          Save lifecycle
        </button>
      </div>

      {notice.text && <div className={`notice ${notice.kind}`}>{notice.text}</div>}
    </div>
  );
}

function OpenApiReimportDialog({
  product,
  upstreamIds,
  canPublish,
  onClose,
  onApplied,
}: {
  product: ApiProductSummary;
  upstreamIds: string[];
  canPublish: boolean;
  onClose: () => void;
  onApplied: (message: string) => void | Promise<void>;
}) {
  const [spec, setSpec] = useState("");
  const [host, setHost] = useState(product.openapiHost ?? "");
  const [upstream, setUpstream] = useState(
    product.openapiUpstream || upstreamIds[0] || "",
  );
  const [policies, setPolicies] = useState(
    (product.openapiPolicies ?? []).join(", "),
  );
  const [title, setTitle] = useState("");
  const [prune, setPrune] = useState(false);
  const [diff, setDiff] = useState<SpecDiff | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const { confirm } = useConfirm();

  function input() {
    return {
      spec,
      host: host.trim() || undefined,
      upstream: upstream.trim() || undefined,
      policies: splitList(policies),
      title: title.trim() || undefined,
      prune,
    };
  }

  async function loadFile(file: File | undefined) {
    if (!file) return;
    setSpec(await file.text());
    setDiff(null);
    setNotice({ kind: "idle", text: "" });
  }

  async function preview() {
    if (!spec.trim()) {
      setNotice({ kind: "error", text: "Choose or paste an OpenAPI document." });
      return;
    }
    setBusy(true);
    try {
      const next = await api.diffOpenApi(NAMESPACE, product.name, input());
      setDiff(next);
      setNotice({
        kind: next.unchanged ? "ok" : "idle",
        text: next.unchanged
          ? "No changes: this spec matches the imported document."
          : "",
      });
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function apply(mode: "draft" | "publish") {
    if (!spec.trim()) {
      setNotice({ kind: "error", text: "Choose or paste an OpenAPI document." });
      return;
    }
    setBusy(true);
    try {
      const message = `reimport ${product.name} from OpenAPI`;
      let result;
      try {
        result = await api.reimportOpenApi(NAMESPACE, product.name, {
          ...input(),
          mode,
          message,
        });
      } catch (err) {
        if (
          mode === "publish" &&
          err instanceof ApiError &&
          err.code === "revision_limit_reached"
        ) {
          const details = err.details as
            | {
                limit?: number;
                pruneCount?: number;
                oldest?: { name: string; message?: string };
              }
            | undefined;
          const oldest = details?.oldest;
          const target = oldest
            ? `, starting with ${oldest.name}${
                oldest.message ? ` (${oldest.message})` : ""
              }`
            : "";
          const count = details?.pruneCount ?? 1;
          const ok = await confirm({
            title: "Revision limit reached",
            description: `The reimport will delete ${count} old revision${
              count === 1 ? "" : "s"
            }${target}.`,
            confirmLabel: "Delete and reimport",
            tone: "danger",
          });
          if (!ok) {
            setNotice({ kind: "error", text: "Reimport cancelled." });
            return;
          }
          result = await api.reimportOpenApi(NAMESPACE, product.name, {
            ...input(),
            mode,
            message,
            pruneOldest: true,
          });
        } else {
          throw err;
        }
      }

      setDiff(result.diff);
      if (result.unchanged) {
        setNotice({
          kind: "ok",
          text: "No changes: this spec matches the imported document.",
        });
        return;
      }
      const counts = `+${result.diff.routes.added.length} ~${result.diff.routes.updated.length} -${result.diff.routes.removed.length}`;
      const suffix =
        result.revision
          ? ` Published ${result.revision}.`
          : result.pendingPublish
            ? " Draft updated; publish the gateway to serve it."
            : " Draft updated.";
      await onApplied(`Reimported ${product.name} (${counts}).${suffix}`);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="card reimport">
      <div className="spread">
        <strong>Update {product.title} from OpenAPI</strong>
        <button className="link" onClick={onClose} disabled={busy}>
          Close
        </button>
      </div>
      <p className="muted small">
        Whole-segment templates such as <code>/pets/&#123;id&#125;</code> match
        exactly. Routes that disappeared from the spec are kept unless you ask
        to prune them. Nothing is written until you apply.
      </p>

      <div className="card-grid">
        <Field label="OpenAPI file">
          <input
            type="file"
            accept=".json,.yaml,.yml,application/json,application/yaml"
            onChange={(event) => void loadFile(event.target.files?.[0])}
          />
        </Field>
        <Field label="Host">
          <input
            value={host}
            placeholder="api.example.com"
            onChange={(event) => setHost(event.target.value)}
          />
        </Field>
        <Field label="Upstream">
          <select
            value={upstream}
            onChange={(event) => setUpstream(event.target.value)}
          >
            {upstreamIds.map((id) => (
              <option key={id} value={id}>
                {id}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Policies">
          <input
            value={policies}
            placeholder="catalog-auth, burst"
            onChange={(event) => setPolicies(event.target.value)}
          />
        </Field>
        <Field label="Title override">
          <input
            value={title}
            placeholder="from the spec"
            onChange={(event) => setTitle(event.target.value)}
          />
        </Field>
      </div>

      <Field label="Document">
        <textarea
          rows={8}
          className="mono"
          value={spec}
          placeholder="Paste JSON or YAML, or choose a file above."
          onChange={(event) => {
            setSpec(event.target.value);
            setDiff(null);
          }}
        />
      </Field>

      <label className="check">
        <input
          type="checkbox"
          checked={prune}
          onChange={(event) => setPrune(event.target.checked)}
        />
        remove routes that are no longer in the spec
      </label>

      <div className="actions">
        <button onClick={preview} disabled={busy || !spec.trim()}>
          Check changes
        </button>
        <button
          className="primary"
          disabled={busy || !canPublish || !spec.trim()}
          onClick={() => apply("draft")}
        >
          Apply to draft
        </button>
        <button
          className="primary"
          disabled={busy || !canPublish || !spec.trim()}
          onClick={() => apply("publish")}
        >
          Apply and publish
        </button>
      </div>

      {notice.text && <div className={`notice ${notice.kind}`}>{notice.text}</div>}

      {diff && !diff.unchanged && (
        <div className="diff">
          {diff.breaking.length > 0 && (
            <div className="diff-breaking">
              <strong>Breaking changes</strong>
              <ul>
                {diff.breaking.map((message) => (
                  <li key={message}>{message}</li>
                ))}
              </ul>
            </div>
          )}

          {(diff.metadata.title ||
            diff.metadata.description ||
            diff.metadata.version) && (
            <div className="diff-group">
              <span className="muted small">Metadata</span>
              {diff.metadata.title && (
                <div>
                  title: {diff.metadata.title.from} → {diff.metadata.title.to}
                </div>
              )}
              {diff.metadata.version && (
                <div>
                  version: {diff.metadata.version.from} →{" "}
                  {diff.metadata.version.to}
                </div>
              )}
              {diff.metadata.description && <div>description changed</div>}
            </div>
          )}

          {(diff.operations.added.length > 0 ||
            diff.operations.removed.length > 0 ||
            diff.operations.changed.length > 0) && (
            <div className="diff-group">
              <span className="muted small">Operations</span>
              {diff.operations.added.map((operation) => (
                <div className="diff-add" key={`+${operation.method}${operation.path}`}>
                  + {operation.method} {operation.path}
                </div>
              ))}
              {diff.operations.removed.map((operation) => (
                <div className="diff-remove" key={`-${operation.method}${operation.path}`}>
                  - {operation.method} {operation.path}
                </div>
              ))}
              {diff.operations.changed.map((operation) => (
                <div
                  className="diff-change"
                  key={`~${operation.method}${operation.path}`}
                >
                  ~ {operation.method} {operation.path}
                  {operation.summary && " (summary changed)"}
                </div>
              ))}
            </div>
          )}

          {(diff.routes.added.length > 0 ||
            diff.routes.updated.length > 0 ||
            diff.routes.removed.length > 0 ||
            diff.routes.orphaned.length > 0) && (
            <div className="diff-group">
              <span className="muted small">Routes</span>
              {diff.routes.added.map((route) => (
                <div className="diff-add" key={`+${route.id}`}>
                  + {route.methods.join(", ") || "any"} {route.path}
                  {route.exact ? " (exact)" : " (prefix)"}
                </div>
              ))}
              {diff.routes.removed.map((route) => (
                <div className="diff-remove" key={`-${route.id}`}>
                  - {route.methods.join(", ") || "any"} {route.path}
                </div>
              ))}
              {diff.routes.orphaned.map((route) => (
                <div className="diff-change" key={`?${route.id}`}>
                  ? {route.methods.join(", ") || "any"} {route.path} (kept)
                </div>
              ))}
              {diff.routes.updated.map((route) => (
                <div className="diff-change" key={`~${route.id}`}>
                  ~ {route.path}
                  {route.changes.length > 0 && (
                    <span className="muted small">
                      {" "}
                      ({route.changes.map((change) => change.field).join(", ")})
                    </span>
                  )}
                </div>
              ))}
            </div>
          )}

          {diff.warnings.length > 0 && (
            <div className="diff-group">
              <span className="muted small">Warnings</span>
              {diff.warnings.map((warning) => (
                <div className="muted small" key={warning}>
                  {warning}
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function SubscriptionsPanel({
  gateway,
  canPublish,
  onChanged,
}: {
  gateway: string;
  canPublish: boolean;
  onChanged?: () => void;
}) {
  const [items, setItems] = useState<SubscriptionSummary[]>([]);
  const [phase, setPhase] = useState<"pending" | "all">("pending");
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const { ask } = useConfirm();

  async function load() {
    try {
      const { items: next } = await api.listSubscriptions(NAMESPACE, {
        gateway: gateway || undefined,
        phase: phase === "pending" ? "pending" : undefined,
      });
      setItems(next);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [gateway, phase]);

  async function decide(
    subscription: SubscriptionSummary,
    action: "approve" | "reject" | "revoke",
  ) {
    let reason = "";
    if (action !== "approve") {
      const answer = await ask({
        title:
          action === "reject" ? "Reject subscription?" : "Revoke subscription?",
        description: `${subscription.consumer} → ${subscription.product}. This takes effect on the next snapshot.`,
        inputLabel: "Reason (optional)",
        multiline: true,
        inputRequired: false,
        confirmLabel: action === "reject" ? "Reject" : "Revoke",
        tone: "danger",
      });
      if (answer === null) return;
      reason = answer;
    }
    setBusy(true);
    try {
      await api.decideSubscription(NAMESPACE, subscription.name, action, reason);
      setNotice({
        kind: "ok",
        text: `${subscription.consumer} → ${subscription.product} ${action}d.`,
      });
      await load();
      onChanged?.();
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="stack">
      <div className="actions">
        <label className="inline">
          show
          <select
            value={phase}
            onChange={(event) =>
              setPhase(event.target.value as "pending" | "all")
            }
          >
            <option value="pending">pending</option>
            <option value="all">all</option>
          </select>
        </label>
        <button className="link" onClick={load} disabled={busy}>
          Refresh
        </button>
      </div>

      {items.length === 0 ? (
        <p className="muted">
          {phase === "pending"
            ? "No pending subscription requests."
            : "No subscriptions yet."}
        </p>
      ) : (
        <table className="cred-table">
          <thead>
            <tr>
              <th>Consumer</th>
              <th>Product</th>
              <th>Phase</th>
              <th>Request</th>
              <th className="actions-heading">Actions</th>
            </tr>
          </thead>
          <tbody>
            {items.map((subscription) => (
              <tr key={subscription.name}>
                <td className="mono">{subscription.consumer}</td>
                <td>
                  <div>
                    {subscription.productTitle ?? subscription.product}
                  </div>
                  <div className="muted small mono">
                    {subscription.product}
                  </div>
                </td>
                <td>
                  <span className={`phase phase-${subscription.phase === "approved" ? "ready" : subscription.phase === "pending" ? "pending" : "invalid"}`}>
                    {subscription.phase}
                  </span>
                  {subscription.reason && (
                    <div className="muted small">{subscription.reason}</div>
                  )}
                </td>
                <td className="small">{subscription.message || "—"}</td>
                <td>
                  <div className="row-actions">
                    {subscription.phase === "pending" && (
                      <>
                        <button
                          className="primary"
                          disabled={busy || !canPublish}
                          onClick={() => decide(subscription, "approve")}
                        >
                          Approve
                        </button>
                        <button
                          className="danger"
                          disabled={busy || !canPublish}
                          onClick={() => decide(subscription, "reject")}
                        >
                          Reject
                        </button>
                      </>
                    )}
                    {subscription.phase === "approved" && (
                      <button
                        className="danger"
                        disabled={busy || !canPublish}
                        onClick={() => decide(subscription, "revoke")}
                      >
                        Revoke
                      </button>
                    )}
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      {notice.text && <div className={`notice ${notice.kind}`}>{notice.text}</div>}
    </div>
  );
}

function ConsumersPanel({ canPublish }: { canPublish: boolean }) {
  const [items, setItems] = useState<ConsumerSummary[]>([]);
  const [selected, setSelected] = useState("");
  const [detail, setDetail] = useState<ConsumerDetail | null>(null);
  const [name, setName] = useState("");
  const [display, setDisplay] = useState("");
  const [ownerEmail, setOwnerEmail] = useState("");
  const [ownerSub, setOwnerSub] = useState("");
  const [description, setDescription] = useState("");
  const [ownerSubEdit, setOwnerSubEdit] = useState("");
  const [ownerEmailEdit, setOwnerEmailEdit] = useState("");
  const [displayNameEdit, setDisplayNameEdit] = useState("");
  const [descriptionEdit, setDescriptionEdit] = useState("");
  const [created, setCreated] = useState<CreatedKey | null>(null);
  const [oauthCreated, setOauthCreated] = useState<CreatedOAuthClient | null>(null);
  const [notice, setNotice] = useState<Notice>({ kind: "idle", text: "" });
  const [busy, setBusy] = useState(false);
  const { confirm } = useConfirm();

  async function loadList() {
    try {
      const { items: next } = await api.listConsumers(NAMESPACE);
      setItems(next);
      setSelected((current) => current || next[0]?.name || "");
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  async function loadDetail(consumer: string) {
    if (!consumer) {
      setDetail(null);
      return;
    }
    try {
      setDetail(await api.getConsumer(NAMESPACE, consumer));
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    }
  }

  useEffect(() => {
    void loadList();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    setOauthCreated(null);
    void loadDetail(selected);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected]);

  async function createConsumer() {
    if (!name.trim()) return;
    setBusy(true);
    try {
      const consumer = await api.createConsumer(NAMESPACE, {
        name: name.trim(),
        displayName: display.trim() || name.trim(),
        ownerEmail: ownerEmail.trim() || undefined,
        ownerSub: ownerSub.trim() || undefined,
        description: description.trim() || undefined,
      });
      setName("");
      setDisplay("");
      setOwnerEmail("");
      setOwnerSub("");
      setDescription("");
      setNotice({ kind: "ok", text: `Consumer ${consumer.name} created.` });
      await loadList();
      setSelected(consumer.name);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  useEffect(() => {
    setOwnerSubEdit(detail?.consumer.ownerSub ?? "");
    setOwnerEmailEdit(detail?.consumer.ownerEmail ?? "");
    setDisplayNameEdit(detail?.consumer.displayName ?? "");
    setDescriptionEdit(detail?.consumer.description ?? "");
  }, [detail]);

  async function saveOwner() {
    if (!selected) return;
    if (!displayNameEdit.trim()) {
      setNotice({ kind: "error", text: "Display name cannot be empty." });
      return;
    }
    setBusy(true);
    try {
      await api.updateConsumer(NAMESPACE, selected, {
        displayName: displayNameEdit.trim(),
        description: descriptionEdit.trim(),
        ownerSub: ownerSubEdit.trim(),
        ownerEmail: ownerEmailEdit.trim(),
      });
      setNotice({ kind: "ok", text: "Consumer details updated." });
      await loadDetail(selected);
      await loadList();
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function removeConsumer(force = false) {
    if (!selected) return;
    if (!force) {
      const ok = await confirm({
        title: "Delete consumer?",
        description: `${selected} and its API keys will be removed. Existing keys stop authenticating on the next snapshot.`,
        confirmLabel: "Delete consumer",
        tone: "danger",
      });
      if (!ok) return;
    }

    setBusy(true);
    try {
      await api.deleteConsumer(NAMESPACE, selected, force);
      setCreated(null);
      setDetail(null);
      setItems((current) => current.filter((item) => item.name !== selected));
      setSelected("");
      setNotice({ kind: "ok", text: `Consumer ${selected} deleted.` });
      await loadList();
    } catch (err) {
      if (err instanceof ApiError && err.code === "consumer_in_use") {
        const details = err.details as
          | {
              references?: Array<{
                gateway: string;
                policyId: string;
                routes?: string[];
              }>;
            }
          | undefined;
        const references = details?.references ?? [];
        const ok = await confirm({
          title: "Delete consumer anyway?",
          description:
            "The consumer is still referenced by consumer_auth policies. Those policies keep the name, but this consumer will no longer authenticate.",
          details:
            references.length > 0 ? (
              <ul>
                {references.map((ref) => (
                  <li key={`${ref.gateway}/${ref.policyId}`}>
                    <code>{ref.gateway}</code> /{" "}
                    <code>{ref.policyId}</code>
                    {ref.routes?.length
                      ? ` (${ref.routes.join(", ")})`
                      : ""}
                  </li>
                ))}
              </ul>
            ) : undefined,
          confirmLabel: "Delete consumer",
          tone: "danger",
        });
        if (ok) {
          await removeConsumer(true);
          return;
        }
      }
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function createKey() {
    if (!selected) return;
    setBusy(true);
    try {
      const key = await api.createConsumerKey(NAMESPACE, selected);
      setCreated(key);
      setNotice({ kind: "ok", text: "Key created. Copy it now — it is shown once." });
      await loadDetail(selected);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function revoke(id: string) {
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
      await api.revokeConsumerKey(NAMESPACE, selected, id);
      setCreated(null);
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
      const client = await api.createOAuthClient(NAMESPACE, selected);
      setOauthCreated(client);
      setNotice({
        kind: "ok",
        text: "OAuth2 client created. Copy the secret now — it is shown once.",
      });
      await loadDetail(selected);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function removeOAuth() {
    if (!selected) return;
    const ok = await confirm({
      title: "Delete OAuth2 client?",
      description: `The client for ${selected} and its issued tokens will stop working after the next snapshot.`,
      confirmLabel: "Delete OAuth2 client",
      tone: "danger",
    });
    if (!ok) return;
    setBusy(true);
    try {
      await api.deleteOAuthClient(NAMESPACE, selected);
      setOauthCreated(null);
      setNotice({ kind: "ok", text: "OAuth2 client deleted." });
      await loadDetail(selected);
    } catch (err) {
      setNotice({ kind: "error", text: describeError(err) });
    } finally {
      setBusy(false);
    }
  }

  async function copyKey() {
    if (!created) return;
    try {
      await navigator.clipboard.writeText(created.key);
      setNotice({ kind: "ok", text: "Key copied to the clipboard." });
    } catch {
      setNotice({ kind: "error", text: "Could not access the clipboard; select the key manually." });
    }
  }

  return (
    <div className="consumer-layout">
      <div className="consumer-list">
        <div className="stack">
          <input
            value={name}
            placeholder="consumer-name (dns label)"
            onChange={(event) => setName(event.target.value)}
          />
          <input
            value={display}
            placeholder="display name"
            onChange={(event) => setDisplay(event.target.value)}
          />
          <input
            value={ownerEmail}
            placeholder="owner email (optional)"
            onChange={(event) => setOwnerEmail(event.target.value)}
          />
          <input
            value={description}
            placeholder="description (optional)"
            onChange={(event) => setDescription(event.target.value)}
          />
          <details className="advanced">
            <summary>Advanced</summary>
            <input
              value={ownerSub}
              placeholder="owner subject (Keycloak sub)"
              onChange={(event) => setOwnerSub(event.target.value)}
            />
          </details>
          <button onClick={createConsumer} disabled={busy || !canPublish}>
            Create consumer
          </button>
        </div>
        <ul className="gateway-list">
          {items.map((consumer) => (
            <li
              key={consumer.name}
              className={consumer.name === selected ? "active" : ""}
              onClick={() => setSelected(consumer.name)}
            >
              <span className="name">
                {consumer.displayName || consumer.name}
                {consumer.createdBy === "self-service" && (
                  <span className="badge">self-service</span>
                )}
              </span>
              <span className="hash">{consumer.name}</span>
            </li>
          ))}
        </ul>
      </div>

      <div className="consumer-detail">
        {!detail ? (
          <p className="muted">Select or create a consumer.</p>
        ) : (
          <>
            <h3>{detail.consumer.displayName}</h3>
            <p className="muted small">
              {detail.consumer.description || "No description"} · owner:{" "}
              {detail.consumer.ownerEmail || detail.consumer.ownerSub || "—"}
              {detail.consumer.ownerEmail && detail.consumer.ownerSub && (
                <> · sub: {detail.consumer.ownerSub}</>
              )}
              {detail.consumer.createdBy === "self-service" && (
                <> · self-service</>
              )}
            </p>

            <div className="card-grid">
              <Field label="Display name">
                <input
                  value={displayNameEdit}
                  onChange={(event) => setDisplayNameEdit(event.target.value)}
                />
              </Field>
              <Field label="Description">
                <input
                  value={descriptionEdit}
                  placeholder="optional"
                  onChange={(event) => setDescriptionEdit(event.target.value)}
                />
              </Field>
              <Field label="Owner email">
                <input
                  value={ownerEmailEdit}
                  placeholder="developer@example.com"
                  onChange={(event) => setOwnerEmailEdit(event.target.value)}
                />
              </Field>
              <Field label="Owner subject">
                <input
                  value={ownerSubEdit}
                  placeholder="Keycloak sub"
                  onChange={(event) => setOwnerSubEdit(event.target.value)}
                />
              </Field>
            </div>
            <div className="actions">
              <button onClick={saveOwner} disabled={busy || !canPublish}>
                Save details
              </button>
            </div>

            <div className="actions">
              <button onClick={createKey} disabled={busy || !canPublish}>
                Create API key
              </button>
              <button
                className="danger"
                onClick={() => removeConsumer()}
                disabled={busy || !canPublish}
              >
                Delete consumer
              </button>
            </div>

            {created && (
              <div className="notice ok">
                <div>
                  <strong>Copy this key now — it is not shown again.</strong>
                </div>
                <code className="key-value">{created.key}</code>
                {created.warnings && created.warnings.length > 0 && (
                  <div className="warning-text">{created.warnings.join(" ")}</div>
                )}
                <div className="actions">
                  <button onClick={copyKey}>Copy</button>
                  <button className="link" onClick={() => setCreated(null)}>
                    Dismiss
                  </button>
                </div>
              </div>
            )}

            <h3>Route access</h3>
            {(detail.access ?? []).length === 0 ? (
              <div className="notice error">
                This consumer is not allowed on any route. Add it to a{" "}
                <code>consumer_auth</code> policy and publish.
              </div>
            ) : (
              <ul className="access-list">
                {(detail.access ?? []).map((access) => (
                  <li key={`${access.gateway}-${access.policyId}-${access.routeId}`}>
                    <code>{access.gateway}</code> · {access.host ?? "*"}
                    {access.pathPrefix} <span className="muted">({access.routeId})</span>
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
                    token endpoint: <code>{detail.oauth.tokenEndpoint}</code>
                  </li>
                </ul>
                <code className="key-value">
                  {`curl -s -X POST ${detail.oauth.tokenEndpoint} \
  -d grant_type=client_credentials \
  -d client_id=${detail.oauth.clientId} \
  -d client_secret=$CLIENT_SECRET \
  -d audience=${detail.oauth.audience}`}
                </code>
                <div className="actions">
                  <button
                    className="danger"
                    onClick={removeOAuth}
                    disabled={busy || !canPublish}
                  >
                    Delete OAuth2 client
                  </button>
                </div>
              </>
            ) : (
              <>
                <p className="muted small">
                  Issue a Keycloak client for machine-to-machine access.
                  {!detail.oauth.provisioning &&
                    " Keycloak provisioning is not configured on this control plane."}
                </p>
                <div className="actions">
                  <button
                    onClick={createOAuth}
                    disabled={
                      busy || !canPublish || !detail.oauth.provisioning
                    }
                  >
                    Create OAuth2 client
                  </button>
                </div>
              </>
            )}

            {oauthCreated && (
              <div className="notice ok">
                <div>
                  <strong>
                    Copy the client secret now — it is not shown again.
                  </strong>
                </div>
                <code className="key-value">
                  {`client_id=${oauthCreated.clientId}\nclient_secret=${oauthCreated.clientSecret}`}
                </code>
                <div className="actions">
                  <button
                    onClick={() =>
                      void navigator.clipboard.writeText(
                        `client_id=${oauthCreated.clientId}\nclient_secret=${oauthCreated.clientSecret}`,
                      )
                    }
                  >
                    Copy
                  </button>
                  <button className="link" onClick={() => setOauthCreated(null)}>
                    Dismiss
                  </button>
                </div>
              </div>
            )}

            <h3>Credentials</h3>
            {detail.credentials.length === 0 ? (
              <p className="muted">No keys yet.</p>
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
                          disabled={busy || !canPublish}
                          onClick={() => revoke(credential.id)}
                        >
                          Revoke
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}

            {notice.text && <div className={`notice ${notice.kind}`}>{notice.text}</div>}
          </>
        )}
      </div>
    </div>
  );
}

function Field({ label, children }: { label: string; children: ReactNode }) {  return (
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

function policyChangeSummary(changes: PolicyChanges): string {
  return [
    changes.added.length ? `+${changes.added.length}` : "",
    changes.removed.length ? `-${changes.removed.length}` : "",
    changes.changed.length ? `~${changes.changed.length}` : "",
  ]
    .filter(Boolean)
    .join(" ");
}

function policyChangeTitle(changes: PolicyChanges): string {
  return [
    changes.added.length ? `added: ${changes.added.join(", ")}` : "",
    changes.removed.length ? `removed: ${changes.removed.join(", ")}` : "",
    changes.changed.length ? `changed: ${changes.changed.join(", ")}` : "",
  ]
    .filter(Boolean)
    .join("; ");
}

type SectionDiff = {
  added: string[];
  removed: string[];
  changed: string[];
};

function diffById<T extends { id: string }>(
  current: T[],
  target: T[],
): SectionDiff {
  const currentById = new Map(current.map((item) => [item.id, item]));
  const targetById = new Map(target.map((item) => [item.id, item]));
  const added: string[] = [];
  const removed: string[] = [];
  const changed: string[] = [];

  for (const [id, item] of targetById) {
    const previous = currentById.get(id);
    if (!previous) added.push(id);
    else if (JSON.stringify(previous) !== JSON.stringify(item)) changed.push(id);
  }
  for (const id of currentById.keys()) {
    if (!targetById.has(id)) removed.push(id);
  }
  return { added, removed, changed };
}

function diffLabel(diff: SectionDiff): string {
  return [
    diff.added.length ? `+${diff.added.length}` : "",
    diff.removed.length ? `-${diff.removed.length}` : "",
    diff.changed.length ? `~${diff.changed.length}` : "",
  ]
    .filter(Boolean)
    .join(" ");
}

function diffTitle(diff: SectionDiff): string {
  return (
    [
      diff.added.length ? `added: ${diff.added.join(", ")}` : "",
      diff.removed.length ? `removed: ${diff.removed.join(", ")}` : "",
      diff.changed.length ? `changed: ${diff.changed.join(", ")}` : "",
    ]
      .filter(Boolean)
      .join("; ") || "No changes"
  );
}

function RevisionDiffRow({
  label,
  diff,
}: {
  label: string;
  diff: SectionDiff;
}) {
  return (
    <div className="revision-diff-row" title={diffTitle(diff)}>
      <span>{label}</span>
      <span className="mono">{diffLabel(diff) || "no changes"}</span>
    </div>
  );
}

function RevisionPreview({
  revision,
  draft,
}: {
  revision: RevisionDetail;
  draft: SpecBundle;
}) {
  const routes = diffById(draft.routes, revision.bundle.routes);
  const upstreams = diffById(draft.upstreams, revision.bundle.upstreams);
  const policies = diffById(draft.policies, revision.bundle.policies);

  return (
    <div className="revision-preview">
      <div className="muted small">
        {revision.author || "unknown"} · {formatTime(revision.createdAt)} ·{" "}
        <code>{revision.hash.slice(0, 12)}…</code>
      </div>
      {revision.message && <div className="small">{revision.message}</div>}
      <p className="muted small">
        Compared with the current draft. Rolling back replaces the draft and
        publishes this bundle as a new revision.
      </p>
      <div className="revision-diff-grid">
        <RevisionDiffRow label="Routes" diff={routes} />
        <RevisionDiffRow label="Upstreams" diff={upstreams} />
        <RevisionDiffRow label="Policies" diff={policies} />
      </div>
      <details className="advanced">
        <summary>Full revision config</summary>
        <pre className="revision-json">
          {JSON.stringify(
            {
              routes: revision.bundle.routes,
              upstreams: revision.bundle.upstreams,
              policies: revision.bundle.policies,
            },
            null,
            2,
          )}
        </pre>
      </details>
    </div>
  );
}

function isDnsLabel(value: string): boolean {
  return (
    value.length > 0 &&
    value.length <= 63 &&
    !value.startsWith("-") &&
    !value.endsWith("-") &&
    /^[a-z0-9-]+$/.test(value)
  );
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

export default function App() {
  if (window.location.pathname.startsWith("/admin")) {
    return <AdminApp />;
  }
  return window.location.pathname.startsWith("/developer") ? (
    <ConsumerApp />
  ) : (
    <PublisherApp />
  );
}
