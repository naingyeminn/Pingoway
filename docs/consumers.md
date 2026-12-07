# Consumers and credentials

A `Consumer` is an application that calls published APIs. Credentials are never
stored in the gateway bundle:

- API keys look like `pk_live_<prefix>_<secret>` and are shown **once**.
- Only the SHA-256 hash and lookup prefix live in a labelled Secret.
- The control plane reads those secrets and includes hashes in the data-plane
  snapshot; plaintext never enters etcd or revision history.
- Adding or revoking a key produces a new snapshot without creating a revision.

## Route access

Route traffic to consumers with `consumer_auth`:

```json
{
  "id": "partner-auth",
  "kind": "consumer_auth",
  "config": { "consumers": ["acme"], "methods": ["api_key"] }
}
```

```bash
./scripts/consumer-demo.sh   # create demo consumer + key, migrate the route, test 401/200
make consumer-demo
```

The portal's **Consumers** tab creates consumers, issues/revokes keys, and shows
each key once. A consumer can carry an owner email, a description, and a Keycloak
`sub` for self-service login. The tab also lists which routes currently allow the
consumer, and warns when a new consumer has no route access yet — creating a key
does not authorize it on a route.

To gate routes by subscription instead of an explicit list, set
`"subscriptions": true`; see [Catalog](./catalog.md#api-catalog-and-subscriptions).

## Deleting a consumer

Deleting a consumer removes its credential Secrets, catalog subscriptions, and
the `Consumer` CR. It refuses with `409 consumer_in_use` when a `consumer_auth`
policy still lists the consumer; `?force=true` deletes anyway. Policies keep the
name so the removal stays visible in config history, and that consumer simply
stops authenticating.

```json
{
  "error": {
    "code": "consumer_in_use",
    "message": "consumer `acme` is referenced by 1 consumer_auth policy(ies); …",
    "details": {
      "references": [{ "gateway": "edge", "policyId": "partner-auth", "routes": ["example-api"] }]
    }
  }
}
```

## 401 responses

`401` responses from the data plane carry a reason:

```json
{ "error": "invalid_api_key", "reason": "consumer_not_allowed" }
```

Reasons: `missing_key`, `malformed_key`, `unknown_key`, `consumer_not_allowed`,
`invalid_key`.

## Developer console

Consumers can sign in at `https://portal.pingoway.test/developer`. The console
uses a second Keycloak BFF client (`pingoway-consumers`) and a separate encrypted
cookie, and only shows consumers whose `spec.ownerSub` equals the Keycloak `sub`.

The active view and selected consumer live in the URL, so reloads and shared links
keep their place:

```text
/developer?view=subscriptions&consumer=bob
/developer/catalog/{product}
/developer/catalog/{product}/docs
```

Publishers assign ownership in the Consumers tab (Owner subject) or via:

```bash
curl -sS -X PATCH \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"ownerEmail":"bob@example.com","ownerSub":"<keycloak-sub>"}' \
  https://portal.pingoway.test/v1/namespaces/pingoway/consumers/knowyourlinux
```

The developer can then issue/revoke API keys and create/delete the OAuth2 client.
`/v1/me` is the only consumer API; a consumer session receives `403` on the
publisher `/v1/namespaces/...` routes.

### Self-service consumers

Developers can create their own consumers from the portal sidebar or API:

```bash
POST   /v1/me/consumers
{ "name": "my-app", "displayName": "My app", "description": "…" }

PATCH  /v1/me/consumers/my-app
{ "displayName": "My app v2", "description": "…" }

DELETE /v1/me/consumers/my-app
```

Ownership is always set from the Keycloak `sub`; clients cannot choose another
owner. Names are globally unique in the namespace and collisions return
`409 consumer_exists`. The consumer is labelled
`pingoway.dev/created-by=self-service` so publishers can tell it apart.

The default limit is **5 consumers per developer**, configurable with
`PINGOWAY_SELF_SERVICE_CONSUMER_LIMIT`. Per-user overrides live in Keycloak:

```text
Users → select user → Attributes
pingowayConsumerLimit = 10
```

- absent: use the control-plane default
- `0`: disable self-service creation for that user
- positive integer: custom limit

The control plane reads the attribute from the Keycloak Admin API on each create,
so changes do not require a new token. The setup scripts grant the control-plane
service account `view-users` and set the realm user profile to `ADMIN_EDIT`, so
only admins can change the attribute.

Per-consumer resource caps apply to both self-service and publisher-issued
credentials:

- `PINGOWAY_CONSUMER_KEY_LIMIT` (default `10`): API keys one consumer may hold.
  Another key returns `409 credential_limit_reached`; revoke old keys first.
- `PINGOWAY_PENDING_SUBSCRIPTION_LIMIT` (default `5`): pending subscriptions one
  consumer may open. Further requests return `409 subscription_limit_reached`
  until one is decided or cancelled.

`0` disables either cap. Caps are enforced per replica at write time, so two
concurrent creates can briefly exceed them; the next request sees the true count.

Quota responses:

```text
409 consumer_quota_exceeded    limit reached
403 self_service_disabled     per-user limit is 0
409 consumer_exists           name already taken
403 subject_required          static token, no Keycloak subject
503 quota_unavailable         Keycloak lookup failed
```

`GET /v1/me/consumers` returns the effective quota:

```json
{ "quota": { "limit": 5, "used": 2, "remaining": 3, "source": "default", "enabled": true } }
```

`source` is `user` when the Keycloak attribute supplied the limit.

```bash
./scripts/consumer-self-service-demo.sh
```

`scripts/bff-demo.sh` provisions the developer BFF client, the `/developers`
group and `pingoway-developer` realm role, and demo user `bob` / `bob`. The
consumer BFF is configured with `PINGOWAY_CONSUMER_BFF_*` variables; see the
[BFF environment table](./configuration.md#bff-browser-login).

## OAuth2 client credentials

Consumers can also authenticate machine-to-machine with Keycloak tokens.
Provisioning is done from the control plane:

```bash
curl -sS -X POST \
  -H "authorization: Bearer $TOKEN" \
  https://portal.pingoway.test/v1/namespaces/pingoway/consumers/acme/oauth-client
```

The response contains `clientId` and `clientSecret` once. Keycloak creates a
confidential client with service accounts enabled and an audience mapper for
`PINGOWAY_OAUTH_AUDIENCE` (default `pingoway-api`). The client id is stored on the
`Consumer`; the secret stays in Keycloak. The developer credentials view shows
a ready-to-copy client-credentials token request, pre-filled with the client id
and a one-time secret when the client is created.

```bash
./scripts/oauth-demo.sh   # enables oauth2 for demo, provisions a client, calls the API

TOKEN=$(curl -s -X POST https://api.pingoway.test/token \
  -d grant_type=client_credentials \
  -d client_id=pingoway-consumer-acme \
  -d client_secret="$CLIENT_SECRET" | jq -r .access_token)

curl -H "authorization: Bearer $TOKEN" https://api.pingoway.test/
```

`api.pingoway.test/token` is an ingress alias for Keycloak's token endpoint
(`deploy/optional/gateway.yaml`, HTTPRoute `api-token`). It rewrites the path and
Host, so the token issuer stays `https://portal.pingoway.test/iam/realms/pingoway`.
The full Keycloak URL keeps working under `/iam`, and OIDC discovery still points
at Keycloak.
`/token` is reserved on the API host.

A route opts in per consumer:

```json
{
  "id": "partner-auth",
  "kind": "consumer_auth",
  "config": {
    "methods": ["api_key", "oauth2"],
    "consumers": ["acme"],
    "scopes": ["read"]
  }
}
```

The data plane validates the JWT against a shared JWKS cache (same refresh and
offline behaviour as publisher OIDC), maps `azp` to the consumer, and enforces
`scopes`. `api_key` and `oauth2` may be enabled together or separately.

Provisioning requires a Keycloak admin client. `scripts/bff-demo.sh` creates
`pingoway-control-plane` with `manage-clients` on the `realm-management` client,
assigns the `kc-admin-api` client scope (required by Keycloak 26.8+), and creates
the `pingoway-api` audience scope. The `PINGOWAY_OAUTH_*` variables are listed
under [OAuth2](./configuration.md#oauth2); the admin client is under
[Keycloak](./configuration.md#keycloak).

The legacy `api_key` policy (inline plaintext keys) remains for compatibility and
is deprecated.
