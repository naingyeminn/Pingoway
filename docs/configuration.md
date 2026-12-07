# Configuration reference

Two things are configured here: the **bundle** that describes routes, upstreams,
and policies (stored in the `Gateway` CR and compiled into a snapshot), and the
**environment variables** read by the control plane and data plane.

## Route

| Field | Notes |
| --- | --- |
| `id` | unique; used in metrics and errors |
| `host` | exact host, port stripped; omit to match any host |
| `pathPrefix` | prefix by default; whole `{name}` segments make it an exact template |
| `exact` | match a no-parameter path exactly instead of as a prefix |
| `methods` | empty means any |
| `priority` | tie-breaker after path specificity |
| `upstream` | upstream id |
| `stripPrefix` | remove the prefix before forwarding |
| `policies` | policy ids |
| `timeoutMs` | compiled today; enforcement is on the roadmap |

Matching is specificity-aware:

1. exact host before wildcard host;
2. literal segments before parameter segments before prefix wildcards;
3. longer matching patterns;
4. higher `priority`;
5. route id for deterministic ties.

Examples:

```json
{ "id": "user",    "pathPrefix": "/v1/users/{id}", "upstream": "app" }
{ "id": "me",      "pathPrefix": "/v1/users/me",   "exact": true, "upstream": "app" }
{ "id": "users",   "pathPrefix": "/v1/users",      "upstream": "app" }
```

`/v1/users/me` selects `me`, `/v1/users/42` selects `user`, and `/v1/users`
selects `users`. Parameters are whole segments only; mixed segments such as
`/files/{name}.json` are rejected. `stripPrefix` strips the static prefix before
the first parameter.

## Policy config

```json
{ "id": "keys",  "kind": "api_key",         "config": { "header": "x-api-key", "keys": ["k_live_abc"] } }
{ "id": "auth",  "kind": "consumer_auth",   "config": { "methods": ["api_key", "oauth2"], "subscriptions": true } }
{ "id": "burst", "kind": "rate_limit",      "config": { "rps": 50 } }
{ "id": "cors",  "kind": "cors",            "config": { "allowOrigin": "https://app.example.com" } }
{ "id": "brand", "kind": "header_transform", "config": { "requestSet": {}, "responseSet": { "x-served-by": "pingoway" } } }
```

Policies are part of the draft bundle. Publishing freezes them into an immutable
revision, so a policy change is tracked in history. Rollback republishes the
selected revision's bundle as a new revision, which keeps snapshot sequences
monotonic so running data planes accept it. Consumer credentials and
subscription grants are the only inputs that update without a revision.

## Environment variables

Every setting is read from the environment, so the same binary runs in a pod, in
`kind`, or on a laptop.

### Control plane

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_NAMESPACE` | `default` | namespace whose `Gateway` CRs this instance reconciles |
| `PINGOWAY_HTTP_ADDR` | `0.0.0.0:8080` | publisher API listen address |
| `PINGOWAY_GRPC_ADDR` | `0.0.0.0:50051` | distribution stream listen address |
| `PINGOWAY_TOKENS_FILE` | — | JSON file mapping bearer tokens to principals and roles |
| `PINGOWAY_PORTAL_TOKEN` | — | single publisher token; local-dev fallback |
| `PINGOWAY_CORS_ORIGINS` | — (any) | comma-separated browser origins allowed to call the API; set this in production |
| `PINGOWAY_REVISION_LIMIT` | `5` | default revision history per gateway; `0` unlimited, `1` is rejected (the active revision is always kept) |
| `PINGOWAY_UPSTREAM_TEST_ALLOW_LOOPBACK` | `false` | allow `validate-upstream` to dial loopback; local development only |
| `PINGOWAY_SELF_SERVICE_CONSUMER_LIMIT` | `5` | default consumers per developer; `0` disables self-service |
| `PINGOWAY_CONSUMER_KEY_LIMIT` | `10` | maximum API keys one consumer may hold; `0` unlimited |
| `PINGOWAY_PENDING_SUBSCRIPTION_LIMIT` | `5` | maximum pending subscriptions one consumer may open; `0` unlimited |
| `PINGOWAY_RECONCILE_SECS` | `300` | full reconcile period; watch events trigger immediate reconciles too |
| `PINGOWAY_REQUIRE_JWKS` | `false` | return `503` from `/readyz` when a configured JWKS has no keys |
| `PINGOWAY_NODE_ID` | `HOSTNAME` | instance identity for acks, logs, and leader election |
| `PINGOWAY_LEASE_NAME` | `pingoway-control-plane` | coordination `Lease` name for status writes |

### Data plane

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_PROXY_ADDR` | `0.0.0.0:8000` | downstream listener the proxy serves on |
| `PINGOWAY_METRICS_ADDR` | `0.0.0.0:9090` | Prometheus scrape endpoint |
| `PINGOWAY_CONTROL_PLANE` | `http://127.0.0.1:50051` | control-plane gRPC endpoint; `https://` for TLS/mTLS |
| `PINGOWAY_CONTROL_PLANE_CA` | — | CA used to verify the control plane |
| `PINGOWAY_CONTROL_PLANE_CERT` / `_KEY` | — | client certificate and key presented to the control plane |
| `PINGOWAY_CONTROL_PLANE_DOMAIN` | — | SNI/verification name when the endpoint is an IP or alias |
| `PINGOWAY_GATEWAY` | `edge` | `Gateway` CR name this instance serves |
| `PINGOWAY_STATE_DIR` | `/var/lib/pingoway` | where the last-known-good snapshot is cached |
| `PINGOWAY_NODE_ID` | `HOSTNAME` | stable instance identity, used for acks and logs |
| `PINGOWAY_MODE` | `grpc` | snapshot source: `grpc` or `file`; inferred as `file` when `PINGOWAY_SNAPSHOT_FILE` is set |
| `PINGOWAY_SNAPSHOT_FILE` | — | signed `snapshot.json` for file mode |
| `PINGOWAY_SNAPSHOT_SIG` | `<file>.sig` | detached Ed25519 signature |
| `PINGOWAY_SNAPSHOT_PUBKEY` | — | trusted public key(s), one base64 key per line |
| `PINGOWAY_SNAPSHOT_REQUIRE_SIGNATURE` | `true` | refuse unsigned artifacts |
| `PINGOWAY_SNAPSHOT_POLL_SECS` | `5` | file poll interval (minimum 1) |
| `PINGOWAY_PROXY_TLS_ADDR` | — | optional downstream TLS listener, e.g. `0.0.0.0:8443` |
| `PINGOWAY_PROXY_TLS_CERT` / `_KEY` | — | PEM certificate chain and key for the TLS listener |
| `PINGOWAY_OIDC_CA` | — | extra CA for Keycloak JWKS (falls back to `PINGOWAY_TOKEN_CA`) |
| `PINGOWAY_TOKEN_CA` | — | extra CA for the `/token` upstream (falls back to `PINGOWAY_OIDC_CA`) |
| `PINGOWAY_TOKEN_CORS_ORIGINS` | — | comma-separated origins allowed to call `/token` |
| `PINGOWAY_TOKEN_RPS` | `10` | per-client-IP token requests per second; `0` disables |
| `PINGOWAY_UPSTREAM_CONNECT_TIMEOUT_MS` | `5000` | upstream connect timeout; `0` leaves it unset (OS default); otherwise `100`–`60000` |
| `PINGOWAY_UPSTREAM_FAILURE_THRESHOLD` | `3` | consecutive connect failures before passive ejection; `0` disables ejection |
| `PINGOWAY_UPSTREAM_EJECTION_SECS` | `30` | how long an ejected endpoint stays out of rotation; `0`–`3600` |
| `PINGOWAY_UPSTREAM_MAX_RETRIES` | `2` | extra connect attempts on other endpoints; `0` disables failover; `0`–`10` |

### gRPC TLS

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_GRPC_TLS_CERT` / `PINGOWAY_GRPC_TLS_KEY` | — | server identity; both must be set to enable TLS |
| `PINGOWAY_GRPC_TLS_CLIENT_CA` | — | require and verify data-plane client certificates |
| `PINGOWAY_GRPC_ALLOWED_CLIENT_FINGERPRINTS` | — | optional comma-separated SHA-256 pins of allowed client certificates |

### OIDC

Issuer, audience, and a JWKS source must be set together.

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_OIDC_ISSUER` | — | expected `iss` |
| `PINGOWAY_OIDC_AUDIENCE` | — | expected `aud` (client id) |
| `PINGOWAY_OIDC_JWKS` | — | JWKS file path or http(s) URL (`PINGOWAY_OIDC_JWKS_FILE` also accepted) |
| `PINGOWAY_OIDC_ROLES_CLAIM` | `groups` | dot path into the claims, e.g. `realm_access.roles` |
| `PINGOWAY_OIDC_NAME_CLAIM` | `preferred_username` | falls back to `sub` |
| `PINGOWAY_OIDC_ROLE_PREFIX` | `pingoway-` | accept `pingoway-publisher` or `publisher` |

### JWKS

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_JWKS_REFRESH_SECS` | `300` | normal refresh interval (minimum 5) |
| `PINGOWAY_JWKS_RETRY_MAX_SECS` | `60` | retry backoff cap |
| `PINGOWAY_JWKS_TIMEOUT_SECS` | `5` | per-fetch timeout |
| `PINGOWAY_JWKS_CACHE` | `configmap` | `configmap` or `none` |
| `PINGOWAY_REQUIRE_JWKS` | `false` | strict readiness when keys are missing |

### OAuth2

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_OAUTH_ISSUER` | — | public issuer for consumer tokens; falls back to `PINGOWAY_OIDC_ISSUER` |
| `PINGOWAY_OAUTH_JWKS` | — | JWKS reachable from data planes (`PINGOWAY_OAUTH_JWKS_FILE` also accepted) |
| `PINGOWAY_OAUTH_AUDIENCE` | `pingoway-api` | accepted audience |
| `PINGOWAY_OAUTH_CLIENT_SCOPE` | same as audience | Keycloak client scope that adds the audience |
| `PINGOWAY_OAUTH_TOKEN_ENDPOINT` | `{issuer}/protocol/openid-connect/token` | endpoint returned to consumers |

### Portal server

The portal image runs `crates/portal-server`, which serves the Vite build and
proxies the API prefixes so the browser stays on one origin.

| Variable | Default | Meaning |
| --- | --- | --- |
| `CONTROL_PLANE_UPSTREAM` | `http://control-plane:8080` | where `/v1`, `/auth`, `/healthz`, and `/readyz` are proxied |
| `KEYCLOAK_UPSTREAM` | — | when set, `/iam` is proxied to Keycloak; unset returns 404 |
| `PORT` | `8080` | plain HTTP listen port for probes and in-cluster traffic |
| `PORTAL_ROOT` | `/srv` | directory containing the Vite build |
| `PORTAL_TLS_ADDR` | — | optional TLS listener, e.g. `0.0.0.0:8443`; no-Gateway installs only |
| `PORTAL_TLS_CERT` / `PORTAL_TLS_KEY` | — | PEM certificate chain and key; required with `PORTAL_TLS_ADDR` |
| `PORTAL_HSTS_MAX_AGE` | — (off) | `Strict-Transport-Security: max-age=N`; only sent by the TLS listener |

### Keycloak

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_KEYCLOAK_URL` | — | in-cluster Keycloak base URL |
| `PINGOWAY_KEYCLOAK_REALM` | `pingoway` | realm |
| `PINGOWAY_KEYCLOAK_CLIENT_ID` / `_SECRET` | — | OAuth-client provisioner service account |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_URL` | falls back to `PINGOWAY_KEYCLOAK_URL` | base URL for user administration |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_REALM` | falls back to `PINGOWAY_KEYCLOAK_REALM` | user-administration realm |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_ID` | `pingoway-user-admin` | admin-console service account |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_SECRET` | — | service-account secret |

### BFF browser login

Both the publisher BFF and the consumer BFF use the same suffixes under different
prefixes:

- `PINGOWAY_BFF_*` — publishers (`/auth/callback`, cookie `pingoway_session`)
- `PINGOWAY_CONSUMER_BFF_*` — developers (`/auth/consumer/callback`, cookie
  `pingoway_consumer_session`)

| Publisher | Consumer | Default | Meaning |
| --- | --- | --- | --- |
| `PINGOWAY_BFF_ISSUER` | `PINGOWAY_CONSUMER_BFF_ISSUER` | falls back to `PINGOWAY_OIDC_ISSUER` | issuer the browser sees (token `iss`) |
| `PINGOWAY_BFF_CLIENT_ID` | `PINGOWAY_CONSUMER_BFF_CLIENT_ID` | — | confidential client id |
| `PINGOWAY_BFF_CLIENT_SECRET` | `PINGOWAY_CONSUMER_BFF_CLIENT_SECRET` | — | confidential client secret |
| `PINGOWAY_BFF_JWKS` | `PINGOWAY_CONSUMER_BFF_JWKS` | falls back to `PINGOWAY_OIDC_JWKS` | in-cluster JWKS URL |
| `PINGOWAY_BFF_TOKEN_ENDPOINT` | `PINGOWAY_CONSUMER_BFF_TOKEN_ENDPOINT` | `{issuer}/protocol/openid-connect/token` | in-cluster code-exchange endpoint |
| `PINGOWAY_BFF_END_SESSION_ENDPOINT` | `PINGOWAY_CONSUMER_BFF_END_SESSION_ENDPOINT` | `{issuer}/protocol/openid-connect/logout` | Keycloak logout endpoint |
| `PINGOWAY_BFF_REDIRECT_URL` | `PINGOWAY_CONSUMER_BFF_REDIRECT_URL` | — | external `.../auth/callback` |
| `PINGOWAY_BFF_LOGOUT_REDIRECT_URL` | `PINGOWAY_CONSUMER_BFF_LOGOUT_REDIRECT_URL` | portal origin | where Keycloak returns after logout |
| `PINGOWAY_BFF_SESSION_KEY` | `PINGOWAY_CONSUMER_BFF_SESSION_KEY` | — | at least 64 bytes of hex; cookie encryption |
| `PINGOWAY_BFF_COOKIE_NAME` | `PINGOWAY_CONSUMER_BFF_COOKIE_NAME` | `pingoway_session` / `pingoway_consumer_session` | session cookie name |
| `PINGOWAY_BFF_TTL_SECS` | `PINGOWAY_CONSUMER_BFF_TTL_SECS` | `28800` | session lifetime |
| `PINGOWAY_BFF_SECURE` | `PINGOWAY_CONSUMER_BFF_SECURE` | `false` | `Secure` cookie attribute |
| `PINGOWAY_BFF_ALLOWED_ORIGINS` | `PINGOWAY_CONSUMER_BFF_ALLOWED_ORIGINS` | origin of `REDIRECT_URL` | origins allowed to build the redirect URI |
| `PINGOWAY_BFF_POST_LOGIN` | `PINGOWAY_CONSUMER_BFF_POST_LOGIN` | `/` (publisher) / `/developer` (consumer) | where to send the browser after login |
