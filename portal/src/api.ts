import type {
  ConsumerDetail,
  ConsumerSummary,
  CreatedKey,
  CreatedOAuthClient,
  GatewayDetail,
  GatewaySummary,
  Identity,
  Readiness,
  SessionInfo,
  SpecBundle,
  UpstreamTest,
} from "./types";

const BASE = import.meta.env.VITE_API_BASE ?? "";

let token = localStorage.getItem("pingoway.token") ?? "";
let csrfToken = "";
let bearerMode = token.length > 0;

export function getToken(): string {
  return token;
}

export function setToken(value: string): void {
  token = value;
  bearerMode = value.length > 0;
  localStorage.setItem("pingoway.token", value);
}

export type BffFlow = "publisher" | "consumer";

export function loginUrl(flow: BffFlow = "publisher"): string {
  return `${BASE}/auth/${flow}/login`;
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

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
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

  if (response.status === 204) {
    return undefined as T;
  }

  return (await response.json()) as T;
}

const enc = encodeURIComponent;

export const api = {
  whoami() {
    return request<Identity>("/v1/whoami");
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

  publish(namespace: string, name: string, message: string) {
    return request<{ revision: string; sequence: number; hash: string }>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/publish`,
      {
        method: "POST",
        body: JSON.stringify({ message }),
      },
    );
  },

  rollback(namespace: string, name: string, revision: string) {
    return request<{ activeRevision: string; hash: string }>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(name)}/rollback/${enc(revision)}`,
      { method: "POST" },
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
    return request<{ items: ConsumerSummary[] }>("/v1/me/consumers");
  },

  meConsumer(name: string) {
    return request<ConsumerDetail>(`/v1/me/consumers/${enc(name)}`);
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

  testUpstream(namespace: string, gateway: string, host: string, port: number) {
    return request<UpstreamTest>(
      `/v1/namespaces/${enc(namespace)}/gateways/${enc(gateway)}/validate-upstream`,
      { method: "POST", body: JSON.stringify({ host, port }) },
    );
  },
};
