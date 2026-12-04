import type {
  AdminUsersResponse,
  ApiProductSummary,
  ConsumerDetail,
  ConsumerQuota,
  ConsumerSummary,
  CreatedKey,
  CreatedOAuthClient,
  GatewayDetail,
  GatewaySummary,
  Identity,
  Readiness,
  ReimportResult,
  RevisionDetail,
  SessionInfo,
  SpecBundle,
  SpecDiff,
  SubscriptionCounts,
  SubscriptionSummary,
  UpstreamTest,
} from "./types";

const BASE = import.meta.env.VITE_API_BASE ?? "";

const TOKEN_KEY = "pingoway.token";

function readStoredToken(): string {
  // Older builds kept the dev token in persistent storage. Move it into
  // sessionStorage so it disappears when the tab closes.
  const legacy = localStorage.getItem(TOKEN_KEY);
  if (legacy) {
    localStorage.removeItem(TOKEN_KEY);
    sessionStorage.setItem(TOKEN_KEY, legacy);
    return legacy;
  }
  return sessionStorage.getItem(TOKEN_KEY) ?? "";
}

let token = readStoredToken();
let csrfToken = "";
let bearerMode = token.length > 0;

export function getToken(): string {
  return token;
}

export function setToken(value: string): void {
  token = value;
  bearerMode = value.length > 0;
  if (value) {
    sessionStorage.setItem(TOKEN_KEY, value);
  } else {
    sessionStorage.removeItem(TOKEN_KEY);
  }
}

export type BffFlow = "publisher" | "consumer";

export function loginUrl(
  flow: BffFlow = "publisher",
  returnTo?: string,
): string {
  const base = `${BASE}/auth/${flow}/login`;
  return returnTo ? `${base}?returnTo=${encodeURIComponent(returnTo)}` : base;
}

export function productOpenApiUrl(
  namespace: string,
  product: string,
  developer = false,
): string {
  if (developer) {
    return `${BASE}/v1/me/catalog/${encodeURIComponent(product)}/openapi`;
  }
  return `${BASE}/v1/namespaces/${encodeURIComponent(namespace)}/catalog/${encodeURIComponent(product)}/openapi`;
}

export function myProductOpenApiUrl(product: string): string {
  return productOpenApiUrl("", product, true);
}

export type SessionResult =
  | { state: "session"; session: SessionInfo }
  | { state: "anonymous" }
  | { state: "disabled" };

export async function getSession(
  flow: BffFlow = "publisher",
): Promise<SessionResult> {
  try {
    const session = await request<SessionInfo>(`/auth/${flow}/session`);
    csrfToken = session.csrf;
    return { state: "session", session };
  } catch (err) {
    if (err instanceof ApiError && err.status === 404) {
      return { state: "disabled" };
    }
    if (err instanceof ApiError && err.status === 401) {
      return { state: "anonymous" };
    }
    throw err;
  }
}

export async function logout(
  flow: BffFlow = "publisher",
): Promise<{ logoutUrl?: string }> {
  const result = await request<{ logoutUrl?: string }>(`/auth/${flow}/logout`, {
    method: "POST",
  });
  csrfToken = "";
  return result;
}

export class ApiError extends Error {
  status = 0;
  code?: string;
  details?: unknown;
}

export interface SpecSummary {
  routes: number;
  upstreams: number;
  policies: number;
  routeIds: string[];
}

async function fetchApi(
  path: string,
  init: RequestInit = {},
): Promise<Response> {
  const headers = new Headers(init.headers);
  const method = (init.method ?? "GET").toUpperCase();
  if (init.body) {
    headers.set("Content-Type", "application/json");
  }
  if (bearerMode && token) {
    headers.set("Authorization", `Bearer ${token}`);
  } else if (csrfToken && !["GET", "HEAD", "OPTIONS"].includes(method)) {
    headers.set("X-CSRF-Token", csrfToken);
  }

  const response = await fetch(`${BASE}${path}`, {
    ...init,
    headers,
    credentials: "include",
  });

  if (!response.ok) {
    let payload: { error?: { code?: string; message?: string; details?: unknown } } | null = null;
    try {
      payload = await response.json();
    } catch {
      // Non-JSON error body (proxy, gateway timeout): fall through.
    }

    const error = new ApiError(
      payload?.error?.message ?? `request failed with HTTP ${response.status}`,
    );
    error.status = response.status;
    error.code = payload?.error?.code;
    error.details = payload?.error?.details;
    throw error;
  }

  return response;
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const response = await fetchApi(path, init);

  if (response.status === 204) {
    return undefined as T;
  }

  return (await response.json()) as T;
}

async function requestText(
  path: string,
  init: RequestInit = {},
): Promise<string> {
  const response = await fetchApi(path, init);
  return await response.text();
}

const enc = encodeURIComponent;

export interface ReimportOpenApiInput {
  spec: string;
  host?: string;
  upstream?: string;
  policies?: string[];
  title?: string;
  prune?: boolean;
  mode?: "draft" | "publish";
  ifMatch?: string;
  message?: string;
  pruneOldest?: boolean;
}

export const api = {
  whoami() {
    return request<Identity>("/v1/whoami");
  },

  importOpenApi(
    namespace: string,
    input: {
      gateway: string;
      upstream: string;
      name: string;
      family?: string;
      title?: string;
      host?: string;
      policies?: string[];
      listed?: boolean;
      spec: string;
    },
  ) {
    return request<{
      product: ApiProductSummary;
      routes: string[];
      operations: number;
      warnings: string[];
    }>(`/v1/namespaces/${enc(namespace)}/catalog/import-openapi`, {
      method: "POST",
      body: JSON.stringify(input),
    });
  },

  meProductOpenApi(product: string) {
    return requestText(`/v1/me/catalog/${enc(product)}/openapi`);
  },

  productOpenApi(namespace: string, product: string) {
    return requestText(
      `/v1/namespaces/${enc(namespace)}/catalog/${enc(product)}/openapi`,
    );
  },

  diffOpenApi(
    namespace: string,
    product: string,
    input: ReimportOpenApiInput,
  ) {
    return request<SpecDiff>(
      `/v1/namespaces/${enc(namespace)}/catalog/${enc(product)}/openapi/diff`,
      { method: "POST", body: JSON.stringify(input) },
    );
  },

  reimportOpenApi(
    namespace: string,
    product: string,
    input: ReimportOpenApiInput,
  ) {
    return request<ReimportResult>(
      `/v1/namespaces/${enc(namespace)}/catalog/${enc(product)}/openapi`,
      { method: "PUT", body: JSON.stringify(input) },
    );
  },

  readyz() {
    return request<Readiness>("/readyz");
  },

  listGateways(namespace: string) {
    return request<{ items: GatewaySummary[] }>(
      `/v1/namespaces/${enc(namespace)}/gateways`,
    );
  },

  getGateway(namespace: string, name: string) {
    return request<GatewayDetail>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}`,
    );
  },

  createGateway(namespace: string, name: string, bundle: SpecBundle) {
    return request<GatewaySummary>(
      `/v1/namespaces/${enc(namespace)}/gateways`,
      { method: "POST", body: JSON.stringify({ name, bundle }) },
    );
  },

  deleteGateway(namespace: string, name: string, force = false) {
    return request<void>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}${
        force ? "?force=true" : ""
      }`,
      { method: "DELETE" },
    );
  },

  saveDraft(namespace: string, name: string, bundle: SpecBundle) {
    return request<{ saved: boolean; summary: SpecSummary }>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/draft`,
      { method: "PUT", body: JSON.stringify(bundle) },
    );
  },

  validate(namespace: string, name: string, bundle: SpecBundle) {
    return request<{ valid: boolean; summary: SpecSummary }>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/validate`,
      { method: "POST", body: JSON.stringify(bundle) },
    );
  },

  publish(
    namespace: string,
    name: string,
    message: string,
    pruneOldest = false,
  ) {
    return request<{
      revision: string;
      sequence: number;
      hash: string;
      pruned?: string[];
      warnings?: string[];
    }>(`/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/publish`, {
      method: "POST",
      body: JSON.stringify({ message, pruneOldest }),
    });
  },

  getRevision(namespace: string, name: string, revision: string) {
    return request<RevisionDetail>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/revisions/${enc(revision)}`,
    );
  },

  deleteRevision(namespace: string, name: string, revision: string) {
    return request<void>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/revisions/${enc(revision)}`,
      { method: "DELETE" },
    );
  },

  updateGatewaySettings(
    namespace: string,
    name: string,
    revisionLimit: number | null,
  ) {
    return request<GatewaySummary>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}`,
      {
        method: "PATCH",
        body: JSON.stringify(
          revisionLimit === null
            ? { clearRevisionLimit: true }
            : { revisionLimit },
        ),
      },
    );
  },

  rollback(
    namespace: string,
    name: string,
    revision: string,
    options: {
      message?: string;
      pruneOldest?: boolean;
      restoreDraft?: boolean;
    } = {},
  ) {
    return request<{
      revision: string;
      sequence: number;
      hash: string;
      rolledBackTo: string;
      restoredDraft: boolean;
      pruned?: string[];
      warnings?: string[];
    }>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/rollback/${enc(revision)}`,
      {
        method: "POST",
        body: JSON.stringify({
          message: options.message ?? "",
          pruneOldest: options.pruneOldest ?? false,
          restoreDraft: options.restoreDraft ?? true,
        }),
      },
    );
  },

  listConsumers(namespace: string) {
    return request<{ items: ConsumerSummary[] }>(
      `/v1/namespaces/${enc(namespace)}/consumers`,
    );
  },

  createConsumer(
    namespace: string,
    input: {
      name: string;
      displayName: string;
      ownerEmail?: string;
      ownerSub?: string;
      description?: string;
    },
  ) {
    return request<ConsumerSummary>(
      `/v1/namespaces/${enc(namespace)}/consumers`,
      {
        method: "POST",
        body: JSON.stringify(input),
      },
    );
  },

  updateConsumer(
    namespace: string,
    name: string,
    input: {
      displayName?: string;
      ownerSub?: string;
      ownerEmail?: string;
      description?: string;
    },
  ) {
    return request<ConsumerSummary>(
      `/v1/namespaces/${enc(namespace)}/consumers/${enc(name)}`,
      { method: "PATCH", body: JSON.stringify(input) },
    );
  },

  deleteConsumer(namespace: string, name: string, force = false) {
    const query = force ? "?force=true" : "";
    return request<void>(
      `/v1/namespaces/${enc(namespace)}/consumers/${enc(name)}${query}`,
      { method: "DELETE" },
    );
  },

  getConsumer(namespace: string, name: string) {
    return request<ConsumerDetail>(
      `/v1/namespaces/${enc(namespace)}/consumers/${enc(name)}`,
    );
  },

  createConsumerKey(namespace: string, name: string) {
    return request<CreatedKey>(
      `/v1/namespaces/${enc(namespace)}/consumers/${enc(name)}/keys`,
      { method: "POST" },
    );
  },

  createOAuthClient(namespace: string, name: string) {
    return request<CreatedOAuthClient>(
      `/v1/namespaces/${enc(namespace)}/consumers/${enc(name)}/oauth-client`,
      { method: "POST" },
    );
  },

  deleteOAuthClient(namespace: string, name: string) {
    return request<void>(
      `/v1/namespaces/${enc(namespace)}/consumers/${enc(name)}/oauth-client`,
      { method: "DELETE" },
    );
  },

  revokeConsumerKey(namespace: string, name: string, keyId: string) {
    return request<void>(
      `/v1/namespaces/${enc(namespace)}/consumers/${enc(name)}/keys/${enc(keyId)}`,
      { method: "DELETE" },
    );
  },

  meConsumers() {
    return request<{ items: ConsumerSummary[]; quota?: ConsumerQuota | null }>(
      "/v1/me/consumers",
    );
  },

  adminUsers(search = "", offset = 0, limit = 50) {
    const params = new URLSearchParams();
    if (search) params.set("q", search);
    params.set("offset", String(offset));
    params.set("limit", String(limit));
    return request<AdminUsersResponse>(`/v1/admin/users?${params.toString()}`);
  },

  adminUpdateUser(
    id: string,
    input: {
      group?: string;
      consumerLimit?: number;
      clearConsumerLimit?: boolean;
      enabled?: boolean;
    },
  ) {
    return request<{ updated: boolean }>(`/v1/admin/users/${enc(id)}`, {
      method: "PATCH",
      body: JSON.stringify(input),
    });
  },

  createMyConsumer(input: {
    name: string;
    displayName?: string;
    description?: string;
  }) {
    return request<ConsumerSummary>("/v1/me/consumers", {
      method: "POST",
      body: JSON.stringify(input),
    });
  },

  deleteMyConsumer(name: string) {
    return request<void>(`/v1/me/consumers/${enc(name)}`, {
      method: "DELETE",
    });
  },

  meConsumer(name: string) {
    return request<ConsumerDetail>(`/v1/me/consumers/${enc(name)}`);
  },

  updateMyConsumer(
    name: string,
    input: { displayName?: string; description?: string },
  ) {
    return request<ConsumerSummary>(`/v1/me/consumers/${enc(name)}`, {
      method: "PATCH",
      body: JSON.stringify(input),
    });
  },

  createMyConsumerKey(name: string) {
    return request<CreatedKey>(`/v1/me/consumers/${enc(name)}/keys`, {
      method: "POST",
    });
  },

  revokeMyConsumerKey(name: string, keyId: string) {
    return request<void>(
      `/v1/me/consumers/${enc(name)}/keys/${enc(keyId)}`,
      { method: "DELETE" },
    );
  },

  createMyOAuthClient(name: string) {
    return request<CreatedOAuthClient>(
      `/v1/me/consumers/${enc(name)}/oauth-client`,
      { method: "POST" },
    );
  },

  deleteMyOAuthClient(name: string) {
    return request<void>(`/v1/me/consumers/${enc(name)}/oauth-client`, {
      method: "DELETE",
    });
  },

  listCatalog(namespace: string, gateway?: string, limit?: number) {
    const params = new URLSearchParams();
    if (gateway) params.set("gateway", gateway);
    if (limit) params.set("limit", String(limit));
    const query = params.toString();
    return request<{ items: ApiProductSummary[]; next?: string | null }>(
      `/v1/namespaces/${enc(namespace)}/catalog${query ? `?${query}` : ""}`,
    );
  },

  createProduct(
    namespace: string,
    input: {
      name: string;
      title: string;
      description?: string;
      version?: string;
      family?: string;
      gateway: string;
      routes: string[];
      docsUrl?: string;
      state?: "draft" | "published";
      listed?: boolean;
      deprecated?: boolean;
      sunsetAt?: string;
      replacement?: string;
    },
  ) {
    return request<ApiProductSummary>(
      `/v1/namespaces/${enc(namespace)}/catalog`,
      { method: "POST", body: JSON.stringify(input) },
    );
  },

  updateProduct(
    namespace: string,
    name: string,
    input: {
      title?: string;
      description?: string;
      version?: string;
      family?: string;
      routes?: string[];
      docsUrl?: string;
      state?: "draft" | "published";
      listed?: boolean;
      deprecated?: boolean;
      sunsetAt?: string | null;
      replacement?: string;
    },
  ) {
    return request<ApiProductSummary>(
      `/v1/namespaces/${enc(namespace)}/catalog/${enc(name)}`,
      { method: "PATCH", body: JSON.stringify(input) },
    );
  },

  deleteProduct(namespace: string, name: string, force = false) {
    const query = force ? "?force=true" : "";
    return request<void>(
      `/v1/namespaces/${enc(namespace)}/catalog/${enc(name)}${query}`,
      { method: "DELETE" },
    );
  },

  listSubscriptions(
    namespace: string,
    filter: {
      gateway?: string;
      product?: string;
      consumer?: string;
      phase?: string;
    } = {},
  ) {
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(filter)) {
      if (value) params.set(key, value);
    }
    const query = params.toString();
    return request<{ items: SubscriptionSummary[]; next?: string | null }>(
      `/v1/namespaces/${enc(namespace)}/subscriptions${query ? `?${query}` : ""}`,
    );
  },

  subscriptionSummary(namespace: string, gateway?: string) {
    const query = gateway ? `?gateway=${enc(gateway)}` : "";
    return request<SubscriptionCounts>(
      `/v1/namespaces/${enc(namespace)}/subscriptions/summary${query}`,
    );
  },

  decideSubscription(
    namespace: string,
    name: string,
    action: "approve" | "reject" | "revoke",
    reason = "",
  ) {
    return request<SubscriptionSummary>(
      `/v1/namespaces/${enc(namespace)}/subscriptions/${enc(name)}/${action}`,
      { method: "POST", body: JSON.stringify({ reason }) },
    );
  },

  meCatalog(consumer?: string) {
    const query = consumer ? `?consumer=${enc(consumer)}` : "";
    return request<{ items: ApiProductSummary[]; next?: string | null }>(
      `/v1/me/catalog${query}`,
    );
  },

  meCatalogProduct(product: string, consumer?: string) {
    const query = consumer ? `?consumer=${enc(consumer)}` : "";
    return request<ApiProductSummary>(
      `/v1/me/catalog/${enc(product)}${query}`,
    );
  },

  meSubscriptions(consumer?: string) {
    const query = consumer ? `?consumer=${enc(consumer)}` : "";
    return request<{ items: SubscriptionSummary[]; next?: string | null }>(
      `/v1/me/subscriptions${query}`,
    );
  },

  createSubscription(input: {
    product: string;
    consumer: string;
    message?: string;
  }) {
    return request<SubscriptionSummary>("/v1/me/subscriptions", {
      method: "POST",
      body: JSON.stringify(input),
    });
  },

  cancelSubscription(name: string) {
    return request<void>(`/v1/me/subscriptions/${enc(name)}`, {
      method: "DELETE",
    });
  },

  testUpstream(namespace: string, gateway: string, host: string, port: number) {
    return request<UpstreamTest>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(gateway)}/validate-upstream`,
      { method: "POST", body: JSON.stringify({ host, port }) },
    );
  },
};
