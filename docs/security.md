# Security and status

## Security posture

This is a working vertical slice, not a hardened deployment.

- Publisher access uses bearer tokens mapped to viewer/editor/publisher roles in
  `PINGOWAY_TOKENS_FILE`. Replace the static token file with OIDC ID-token
  validation (mapping claims to the same roles) before exposing it widely; see
  [OIDC](./identity.md#oidc).
- The distribution stream is plaintext by default for local development. The
  production Helm profile and the prod kustomize overlay enable TLS with
  client-certificate verification; see
  [Cross-cluster distribution](./operations.md#cross-cluster-distribution).
  Set `PINGOWAY_GRPC_TLS_*` (and the data-plane `PINGOWAY_CONTROL_PLANE_CA/CERT/KEY`)
  for any cluster you do not fully trust.
- CORS is wide open for the Vite dev server when `PINGOWAY_CORS_ORIGINS` is
  unset. The Helm chart defaults it to the portal URL; set it explicitly for
  every real deployment.
- JWKS fetches do not follow redirects and are capped at 1 MiB. Configure the
  final JWKS URL instead of relying on a redirect.
- The portal serves a strict CSP plus `nosniff`, `frame-ancestors 'none'` and a
  restrictive `Permissions-Policy`. Its container runs as uid 101 with a
  read-only root filesystem in Kubernetes.
- Developer bearer tokens are kept in `sessionStorage`, not persistent
  `localStorage`, and are cleared on sign-out.
- Logout is `POST`-only and requires the session CSRF token.
- Unlisted published products stay reachable by direct link by design; access
  still requires an approved subscription and a credential.
- Demo users and trivial demo passwords are only created when
  `demoUsers.enabled=true`; never enable that profile on a reachable cluster.
- Certs and secrets never enter the bundle; they belong in `Secret`s.
- Disconnected snapshots are verified with a detached Ed25519 signature and the
  snapshot hash before they are applied. Unsigned artifacts are only accepted
  when `PINGOWAY_SNAPSHOT_REQUIRE_SIGNATURE=false` is set explicitly. See
  [Disconnected data planes](./disconnected.md).
- `/token` bypasses consumer auth by design and delegates client authentication
  to Keycloak. It is rate-limited per client IP, caps request bodies, and never
  logs or caches token responses.
- The data plane runs with `automountServiceAccountToken: false`.
- Read-only `viewer` requests redact legacy `api_key` values; the compiled
  snapshot endpoint requires `editor`. Editors already author policy config.
- `validate-upstream` refuses loopback, link-local and cloud-metadata
  destinations. Set `PINGOWAY_UPSTREAM_TEST_ALLOW_LOOPBACK=true` only for local
  development.
- `/readyz` is unauthenticated and returns availability only. JWKS and reconcile
  diagnostics live on the authenticated `/v1/status` endpoint.
- Per-consumer API keys and pending subscriptions are bounded by
  `PINGOWAY_CONSUMER_KEY_LIMIT` and `PINGOWAY_PENDING_SUBSCRIPTION_LIMIT`.
- The Helm control-plane and data-plane charts default to the same pod/container
  security contexts as the hardened kustomize prod overlay, and can render the
  same NetworkPolicies (`networkPolicy.*` values).

## Known limitations

- Upstream connect failure ejection and `least_conn` are per data plane
  instance. There are no active health checks yet, and a 5xx response is not
  treated as an endpoint failure.
- Rate limits are per data plane instance, not fleet-global. Buckets are keyed
  by the consumer when authenticated and by the client IP otherwise (never by
  the `x-api-key` header), so clients behind one NAT share a quota.
- Consumer self-service uses `Consumer.spec.ownerSub`; a publisher must assign the
  Keycloak subject before the developer sees the consumer.
- The legacy inline `api_key` policy still exists for compatibility; use
  `consumer_auth` for new routes.
- Credentials are part of the snapshot hash but not of a revision, so adding or
  revoking a key changes the served snapshot without creating a revision.
- Gateway deletion removes the CR and its revisions but does not drain data
  planes. A data plane already serving the gateway keeps the last snapshot,
  including its routes, credentials, and grants, until it is stopped or
  redeployed. Cascading products or subscriptions therefore cleans the catalog
  without revoking access on those data planes.
- Per-route `timeoutMs` is compiled but not enforced.
- Path parameters are whole-segment only; no partial-segment, regex, or catch-all
  parameters.
- Exact-host and path matching only; no wildcard hosts or header/query matching.
- Snapshot payload is canonical JSON. That is deliberate for one source of truth;
  swap in protobuf when size or CPU warrants it.
- Upstream DNS is resolved per request (Pingora's `HttpPeer::new` path). Fine for a
  demo, but production needs a service-discovery integration or a DNS cache.
- The control plane runs two active-active replicas. Each watches and compiles
  independently; a `coordination.k8s.io/v1` Lease elects one replica to write
  gateway status. Data planes reject a snapshot with a lower `sequence`, so a
  reconnect to a lagging replica cannot roll traffic back. Credential and grant
  changes do not create a revision, so snapshots also carry a monotonic
  `authGeneration`; the controller persists its high-water mark in gateway
  status and bumps it when the auth inputs change.
- The HA guarantee is only as good as the node topology. The demo kind cluster has
  one node, so both replicas can be lost together; production needs multiple nodes
  and a stricter topology spread/anti-affinity policy.
- `/readyz` returns `503 starting` until the first successful reconcile, so a new
  replica does not receive data-plane streams with an empty registry.
- The current Keycloak profiles are deliberately non-HA: one CNPG instance and no
  automated database backup. Losing the database pod or its node causes downtime.
  Multi-node CNPG HA and a backup target are future work.
- The control-plane watches Gateway, ConfigRevision, Consumer, ApiProduct,
  Subscription and credential Secrets. `PINGOWAY_RECONCILE_SECS` (default 300) is
  only the safety resync; `/v1/status` reports last reconcile duration, trigger and
  error.
- Catalog reads come from a per-replica in-memory index, so a change is visible
  after the watch event rather than transactionally. Subscription counts and
  browsing are eventually consistent; approval and revocation apply on the next
  snapshot.
- Catalog grants are authorization only. The consumer still needs a live API key or
  OAuth2 client mapping; deleting a consumer removes both halves.
- Data planes in separate clusters need reachable JWKS and upstream endpoints;
  there is no per-cluster upstream overlay. Fleet acks are logged, not persisted,
  so there is no cross-cluster node inventory yet.

## Roadmap

1. Per-gateway authorization and persisted fleet status for multi-cluster data
   planes.
2. Path trie, wildcard hosts, partial-segment parameters, and header/query
   matchers.
3. Schema-level OpenAPI diffing.
4. Fleet-global quotas (Redis) and circuit breaking.
5. Per-route timeouts, active health checks, and fleet-global circuit breaking.
6. Helm chart and a GitOps-friendly `kubectl apply` path (CRDs already support it;
   the portal is not the only authoring surface).
