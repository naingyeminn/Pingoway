import type {
  GatewayDetail,
  GatewaySummary,
  Identity,
  SpecBundle,
} from "./types";

const BASE = import.meta.env.VITE_API_BASE ?? "";

let token = localStorage.getItem("pingoway.token") ?? "";

export function getToken(): string {
  return token;
}

export function setToken(value: string): void {
  token = value;
  localStorage.setItem("pingoway.token", value);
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
  if (init.body) {
    headers.set("Content-Type", "application/json");
  }
  if (token) {
    headers.set("Authorization", `Bearer ${token}`);
  }

  const response = await fetch(`${BASE}${path}`, { ...init, headers });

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
};
