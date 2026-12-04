export type PolicyKind = "api_key" | "consumer_auth" | "rate_limit" | "cors" | "header_transform";
export type LbAlgorithm = "round_robin" | "least_conn";
export type Role = "consumer" | "viewer" | "editor" | "publisher" | "admin";

export interface Identity {
  name: string;
  subject?: string;
  roles: Role[];
  mode: string;
}

/** Human-facing name for a capability role. */
export function formatRoles(roles: Role[]): string {
  return roles.map((role) => (role === "consumer" ? "developer" : role)).join(", ");
}

export interface SessionInfo {
  name: string;
  subject?: string;
  roles: Role[];
  csrf: string;
  via: string;
}

export interface ConsumerSummary {
  name: string;
  displayName: string;
  ownerSub?: string;
  ownerEmail?: string;
  description?: string;
  oauthClientId?: string;
  createdBy?: string | null;
  createdAt?: string;
}

export interface ConsumerQuota {
  limit: number;
  used: number;
  remaining: number;
  source: "default" | "user";
  enabled: boolean;
}

export interface AdminGroup {
  id: string;
  name: string;
  path: string;
}

export interface AdminUser {
  id: string;
  username: string;
  email: string;
  firstName?: string;
  lastName?: string;
  enabled: boolean;
  groups: AdminGroup[];
  primaryGroup?: string | null;
  consumerLimit?: number | null;
  consumerLimitEffective: number;
  consumersUsed: number;
}

export interface AdminUsersResponse {
  items: AdminUser[];
  groups: AdminGroup[];
  defaultConsumerLimit: number;
  total: number;
  offset: number;
  limit: number;
  nextOffset?: number | null;
  pageSize: number;
}

export interface SubscriptionCounts {
  pending: number;
  approved: number;
  rejected: number;
  revoked: number;
  cancelled: number;
}

export interface CredentialInfo {
  id: string;
  prefix: string;
  consumer: string;
  scopes: string[];
  createdAt?: string;
}

export interface OAuthInfo {
  issuer: string;
  audience: string;
  tokenEndpoint: string;
  clientId: string;
  provisioning: boolean;
}

export interface CreatedOAuthClient {
  clientId: string;
  clientSecret: string;
  issuer: string;
  audience: string;
  tokenEndpoint: string;
  note?: string;
}

export interface ConsumerDetail {
  consumer: ConsumerSummary;
  credentials: CredentialInfo[];
  access: ConsumerAccess[];
  oauth?: OAuthInfo | null;
}

export interface ConsumerAccess {
  gateway: string;
  routeId: string;
  host?: string;
  pathPrefix: string;
  policyId: string;
}

export interface UpstreamTest {
  reachable: boolean;
  address: string;
  latencyMs?: number;
  error?: string;
}

export interface JwksStatus {
  keys: number;
  source?: "network" | "cache" | null;
  lastSuccess?: string | null;
  lastAttempt?: string | null;
  lastError?: string | null;
}

export interface Readiness {
  status: "ok" | "degraded" | "starting";
  auth: {
    mode: string;
    staticTokens: boolean;
    oidc: JwksStatus | null;
    bff: JwksStatus | null;
  };
}

export interface CreatedKey {
  key: string;
  id: string;
  prefix: string;
  consumer: string;
  createdAt: string;
  warnings?: string[];
  access?: ConsumerAccess[];
  note?: string;
}

export interface EndpointSpec {
  host: string;
  port: number;
  weight: number;
}

export interface UpstreamSpec {
  id: string;
  endpoints: EndpointSpec[];
  tls: boolean;
  lb: LbAlgorithm;
}

export interface RouteSpec {
  id: string;
  host?: string;
  pathPrefix: string;
  exact: boolean;
  methods: string[];
  priority: number;
  upstream: string;
  stripPrefix: boolean;
  policies: string[];
  timeoutMs?: number;
}

export const HTTP_METHODS = [
  "GET",
  "POST",
  "PUT",
  "PATCH",
  "DELETE",
  "HEAD",
  "OPTIONS",
  "TRACE",
] as const;

export interface PolicySpec {
  id: string;
  kind: PolicyKind;
  config: Record<string, unknown>;
}

export interface SpecBundle {
  routes: RouteSpec[];
  upstreams: UpstreamSpec[];
  policies: PolicySpec[];
}

export interface GatewayStatus {
  phase?: string;
  observedRevision?: string;
  sequence?: number;
  snapshotHash?: string;
  message?: string;
  authGeneration?: number;
  updatedAt?: string;
}

export interface GatewaySummary {
  name: string;
  namespace?: string;
  activeRevision?: string | null;
  revisionLimit?: number | null;
  revisionLimitEffective?: number;
  status: GatewayStatus;
  counts: { routes: number; upstreams: number; policies: number };
  createdAt?: string;
}

export interface PolicyChanges {
  added: string[];
  removed: string[];
  changed: string[];
}

export interface RevisionSummary {
  name: string;
  sequence: number;
  hash: string;
  message: string;
  author: string;
  createdAt: string;
  policies?: number;
  policyChanges?: PolicyChanges;
}

export interface RevisionDetail extends RevisionSummary {
  bundle: SpecBundle;
}

export interface GatewayDetail {
  gateway: GatewaySummary;
  bundle: SpecBundle;
  revisions: RevisionSummary[];
}

export interface ValidationIssue {
  path: string;
  message: string;
}

export type ProductState = "draft" | "published";
export type SubscriptionPhase =
  | "pending"
  | "approved"
  | "rejected"
  | "revoked"
  | "cancelled";

export interface MySubscription {
  name: string;
  phase: SubscriptionPhase;
  reason?: string;
}

export interface ApiProductSummary {
  name: string;
  title: string;
  description: string;
  version: string;
  family?: string;
  major?: number | null;
  stability?: "alpha" | "beta" | "rc" | "stable" | null;
  ordinal?: number | null;
  prerelease?: boolean;
  deprecated?: boolean;
  sunsetAt?: string | null;
  replacement?: string;
  gateway: string;
  routes: string[];
  docsUrl: string;
  state: ProductState;
  listed: boolean;
  subscriptionCount: number;
  pendingSubscriptions: number;
  approvedSubscriptions: number;
  operationCount?: number;
  openapi?: boolean;
  openapiHash?: string;
  openapiHost?: string;
  openapiUpstream?: string;
  openapiPolicies?: string[];
  openapiRoutes?: string[];
  operations?: ApiOperation[];
  portalPath?: string;
  createdAt?: string;
  subscription?: MySubscription | null;
}

export interface ValueChange<T> {
  from: T;
  to: T;
}

export interface DiffRoute {
  id: string;
  path: string;
  exact: boolean;
  methods: string[];
}

export interface DiffRouteUpdate {
  id: string;
  path: string;
  changes: { field: string; from: string; to: string }[];
}

export interface SpecDiff {
  unchanged: boolean;
  metadata: {
    title?: ValueChange<string>;
    description?: ValueChange<string>;
    version?: ValueChange<string>;
  };
  operations: {
    added: ApiOperation[];
    removed: ApiOperation[];
    changed: {
      method: string;
      path: string;
      pathChange?: ValueChange<string>;
      operationId?: ValueChange<string>;
      summary?: ValueChange<string>;
      tags?: ValueChange<string[]>;
    }[];
  };
  routes: {
    added: DiffRoute[];
    updated: DiffRouteUpdate[];
    removed: DiffRoute[];
    orphaned: DiffRoute[];
  };
  breaking: string[];
  warnings: string[];
}

export interface ReimportResult {
  product: ApiProductSummary;
  diff: SpecDiff;
  unchanged: boolean;
  pendingPublish: boolean;
  revision: string | null;
  pruned: string[];
}

export interface ApiOperation {
  method: string;
  path: string;
  operationId?: string;
  summary?: string;
  tags?: string[];
}

export interface SubscriptionSummary {
  name: string;
  consumer: string;
  product: string;
  message: string;
  phase: SubscriptionPhase;
  reason: string;
  decidedBy: string;
  decidedAt?: string;
  gateway?: string;
  productTitle?: string;
  version?: string;
  routes?: string[];
  docsUrl?: string;
  createdAt?: string;
}

export function emptyBundle(): SpecBundle {
  return { routes: [], upstreams: [], policies: [] };
}

export function newUpstream(): UpstreamSpec {
  return {
    id: `upstream-${Math.random().toString(36).slice(2, 7)}`,
    endpoints: [{ host: "127.0.0.1", port: 9000, weight: 1 }],
    tls: false,
    lb: "round_robin",
  };
}

export function newRoute(upstream: string): RouteSpec {
  return {
    id: `route-${Math.random().toString(36).slice(2, 7)}`,
    pathPrefix: "/",
    exact: false,
    methods: [],
    priority: 0,
    upstream,
    stripPrefix: false,
    policies: [],
  };
}

export interface PolicyKindInfo {
  kind: PolicyKind;
  label: string;
  description: string;
  defaultConfig: Record<string, unknown>;
  legacy?: boolean;
}

export const POLICY_KINDS: PolicyKindInfo[] = [
  {
    kind: "consumer_auth",
    label: "Consumer auth",
    description:
      "Require a consumer API key or OAuth2 token; optionally gate access by catalog subscription.",
    defaultConfig: { methods: ["api_key"], subscriptions: true },
  },
  {
    kind: "api_key",
    label: "Inline API keys",
    description:
      "Legacy plaintext keys stored in the draft and revisions. Prefer consumer auth.",
    defaultConfig: { keys: [] },
    legacy: true,
  },
  {
    kind: "rate_limit",
    label: "Rate limit",
    description: "Fixed-window requests per second, enforced per data-plane instance.",
    defaultConfig: { rps: 10 },
  },
  {
    kind: "cors",
    label: "CORS",
    description: "Allow cross-origin requests from one origin.",
    defaultConfig: { allowOrigin: "*" },
  },
  {
    kind: "header_transform",
    label: "Response headers",
    description: "Add or replace response headers.",
    defaultConfig: { responseSet: { "x-served-by": "pingoway" } },
  },
];

export function policyKindInfo(kind: PolicyKind | string): PolicyKindInfo {
  return (
    POLICY_KINDS.find((info) => info.kind === kind) ?? {
      kind: kind as PolicyKind,
      label: String(kind),
      description: "Unknown policy kind",
      defaultConfig: {},
    }
  );
}

export function defaultPolicyConfig(kind: PolicyKind): Record<string, unknown> {
  return JSON.parse(
    JSON.stringify(policyKindInfo(kind).defaultConfig),
  ) as Record<string, unknown>;
}

export function newPolicy(kind: PolicyKind = "consumer_auth"): PolicySpec {
  return {
    id: `policy-${Math.random().toString(36).slice(2, 7)}`,
    kind,
    config: defaultPolicyConfig(kind),
  };
}
