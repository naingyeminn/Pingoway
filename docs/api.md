# Publisher API

The control plane exposes the publisher API on `PINGOWAY_HTTP_ADDR`
(default `0.0.0.0:8080`). All `/v1` routes require
`Authorization: Bearer <token>` when a token source is configured. See
[Identity](./identity.md) for OIDC and browser login.

## Authentication

Tokens live in a JSON file (`PINGOWAY_TOKENS_FILE`), normally mounted from the
`control-plane` Secret:

```json
{
  "tokens": [
    { "token": "…", "name": "alice", "roles": ["publisher"] },
    { "token": "…", "name": "bob",   "roles": ["editor"] },
    { "token": "…", "name": "carol", "roles": ["viewer"] }
  ]
}
```

`PINGOWAY_PORTAL_TOKEN` still works for local development: one token, publisher
role. With neither configured the API is open (anonymous publisher). Mutating
requests emit `target: "audit"` events with actor, roles, gateway, revision and
hash, so `RUST_LOG=audit=info` gives a clean audit stream.

`GET /v1/whoami` returns the caller's identity, which the portal uses to gate
buttons:

```json
{ "name": "publisher", "roles": ["publisher"], "mode": "token" }
```

## Roles

| Role | Can |
| --- | --- |
| `consumer` | developer console: list and manage only consumers whose `ownerSub` matches the caller's `sub` |
| `viewer` | list and read gateways and revisions; secret policy values (legacy `api_key` keys) are redacted |
| `editor` | everything a viewer can, plus save drafts and validate |
| `publisher` | everything an editor can, plus create and delete gateways, publish and roll back, and manage consumers/keys |
| `admin` | everything a publisher can, plus Keycloak user/group administration; intended for the `/admins` group |

With Keycloak, `pingoway-developer` maps to `consumer`, `pingoway-publisher`
maps to `publisher`, and `pingoway-admin` maps to `admin`. A user in several
groups gets the union of their realm roles.

## Endpoint reference

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/healthz` | liveness (unauthenticated) |
| GET | `/readyz` | readiness + JWKS availability (unauthenticated; diagnostics on `/v1/status`) |
| GET | `/v1/whoami` | caller name, roles, auth mode |
| GET | `/v1/status` | JWKS, reconcile, catalog, consumer, gateway, and revision counts |
| GET/POST | `/v1/namespaces/{ns}/gateways` | list / create |
| GET/PATCH/DELETE | `/v1/namespaces/{ns}/gateways/{gw}` | detail + bundle + revisions; patch `revisionLimit`; delete with optional product cascade |
| PUT | `/v1/namespaces/{ns}/gateways/{gw}/draft` | validate then save draft |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/validate` | compile without saving |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/publish` | freeze a revision and serve it (`pruneOldest` opt-in) |
| GET | `/v1/namespaces/{ns}/gateways/{gw}/revisions` | history |
| GET/DELETE | `/v1/namespaces/{ns}/gateways/{gw}/revisions/{rev}` | frozen bundle (legacy `api_key` values redacted below editor) / delete a non-active revision |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/rollback/{rev}` | publish the old bundle as a new revision; restore the draft |
| GET | `/v1/namespaces/{ns}/gateways/{gw}/snapshot` | the snapshot the fleet is serving, including credentials and grants; falls back to a compiled preview (`x-pingoway-snapshot-source: preview`) before this replica has distributed one (editor+) |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/validate-upstream` | dial an endpoint (`host`, `port`) before publishing; loopback, link-local and metadata addresses are refused |
| GET/POST | `/v1/namespaces/{ns}/consumers` | list / create consumers |
| GET/PATCH | `/v1/namespaces/{ns}/consumers/{consumer}` | detail + credential prefixes + route access; patch owner/display fields |
| DELETE | `/v1/namespaces/{ns}/consumers/{consumer}` | delete a consumer and its keys (`?force=true` skips the reference check) |
| POST | `/v1/namespaces/{ns}/consumers/{consumer}/keys` | issue a key (shown once) |
| DELETE | `/v1/namespaces/{ns}/consumers/{consumer}/keys/{id}` | revoke a key |
| POST | `/v1/namespaces/{ns}/consumers/{consumer}/oauth-client` | provision a Keycloak client (secret shown once) |
| DELETE | `/v1/namespaces/{ns}/consumers/{consumer}/oauth-client` | delete the Keycloak client and revoke its tokens |
| GET/POST | `/v1/me/consumers` | list owned consumers + quota / create a consumer |
| GET/PATCH/DELETE | `/v1/me/consumers/{consumer}` | owned consumer detail / edit display metadata / delete it and its credentials |
| POST/DELETE | `/v1/me/consumers/{consumer}/keys[/{id}]` | issue / revoke an owned consumer's key |
| POST/DELETE | `/v1/me/consumers/{consumer}/oauth-client` | manage an owned consumer's Keycloak client |
| GET/POST | `/v1/namespaces/{ns}/catalog` | list / create API products |
| POST | `/v1/namespaces/{ns}/catalog/import-openapi` | import an OpenAPI 3 spec into draft routes and a draft product (optional `ifMatch` pins the expected gateway draft) |
| GET | `/v1/namespaces/{ns}/catalog/{product}/openapi` | raw imported OpenAPI document |
| PUT | `/v1/namespaces/{ns}/catalog/{product}/openapi` | reimport a spec (draft or publish) |
| POST | `/v1/namespaces/{ns}/catalog/{product}/openapi/diff` | preview a reimport without writing |
| GET/PATCH/DELETE | `/v1/namespaces/{ns}/catalog/{product}` | product detail, publish/unlist, delete (`?force=true` cascades subscriptions) |
| GET | `/v1/namespaces/{ns}/subscriptions` | subscription queue (`phase`, `gateway`, `product`, `consumer`) |
| GET | `/v1/namespaces/{ns}/subscriptions/summary` | pending/approved/rejected/revoked/cancelled counts |
| POST | `/v1/namespaces/{ns}/subscriptions/{name}/approve\|reject\|revoke` | decide a request |
| GET | `/v1/me/catalog` | published + listed products (`?consumer=` adds your status) |
| GET | `/v1/me/catalog/{product}` | direct-link detail for any published product |
| GET | `/v1/me/catalog/{product}/openapi` | raw OpenAPI document for a published product |
| GET/POST | `/v1/me/subscriptions` | own subscriptions / request access |
| DELETE | `/v1/me/subscriptions/{name}` | cancel a pending or approved subscription |
| GET | `/v1/admin/users` | list Keycloak users, groups, quotas, and ownership (`offset`, `limit`, `q`) |
| GET | `/v1/admin/groups` | managed Keycloak groups |
| PATCH | `/v1/admin/users/{id}` | assign group, set/clear consumer limit, enable/disable |

Deleting a gateway also deletes its revision history. If any API product still
references it, the request fails with `409 gateway_in_use`; retry with
`?force=true` to delete those products and their subscriptions first. Deleting
a gateway does **not** stop connected data planes: they keep serving the last
snapshot until they are stopped or redeployed.

## Policies and revisions

A revision freezes the whole bundle, including policies. Publishing a policy
change therefore creates a new revision, and rolling back restores the policies
from that revision. The portal's Policies tab exposes a **Save & publish**
action for publishers; it publishes the current draft and generates a policy
message when the publish message is empty.

Revision responses include the policy count and the diff from the previous
revision:

```json
{
  "name": "edge-000004",
  "sequence": 4,
  "policies": 3,
  "policyChanges": {
    "added": ["burst"],
    "removed": [],
    "changed": ["cors"]
  }
}
```

Only consumer credentials and subscription grants update without a revision.

## Rollback

Rollback is roll-forward. The control plane creates a new revision from the
selected revision's bundle, assigns the next sequence, and makes it active. A
pointer-only move to an older sequence is not used because data planes reject a
lower sequence as stale.

```http
POST /v1/namespaces/{ns}/gateways/{gw}/rollback/{rev}
{
  "message": "rollback to edge-000003",
  "restoreDraft": true,
  "pruneOldest": false
}
```

- `message` defaults to `rollback to <rev>`.
- `restoreDraft` defaults to `true`: routes, upstreams, and policies from the
  selected revision replace the draft, so the editor and the serving revision
  match. Set it to `false` to leave the draft untouched.
- Rolling back consumes a revision slot. At the history limit the request
  returns `409 revision_limit_reached`; retry with `pruneOldest: true` to delete
  the oldest non-active revision, exactly like publish.

The response includes the new `revision`, `sequence`, `hash`, `rolledBackTo`,
and `activeRevision` (the new revision name, kept for older clients). The
selected revision remains in history.

The portal previews the rollback before publishing it. Fetch the frozen bundle
with:

```http
GET /v1/namespaces/{ns}/gateways/{gw}/revisions/{rev}
```

The response contains the revision metadata and its `bundle`. Callers below
`editor` receive the bundle with legacy `api_key` values redacted.

## Revision retention

Each gateway keeps a bounded revision history. The default is **5**, set with
`PINGOWAY_REVISION_LIMIT`; `0` means unlimited. A gateway can override it:

```yaml
spec:
  revisionLimit: 3
```

Publishing at the limit returns `409 revision_limit_reached` instead of silently
deleting history:

```json
{
  "error": {
    "code": "revision_limit_reached",
    "message": "revision limit 5 reached; retry with pruneOldest=true …",
    "details": {
      "limit": 5,
      "count": 5,
      "activeRevision": "edge-000005",
      "pruneCount": 1,
      "oldest": { "name": "edge-000001", "sequence": 1, "message": "…" }
    }
  }
}
```

The portal asks first. Confirming sends:

```json
{ "message": "…", "pruneOldest": true }
```

Automation that should not prompt must send `pruneOldest: true` explicitly; the
demo scripts do this.

Publishing then:

1. creates the new revision,
2. moves `activeRevision` to it,
3. deletes enough oldest non-active revisions to return to the limit.

The active revision is never deleted. A publisher can also delete any non-active
revision manually:

```http
DELETE /v1/namespaces/{ns}/gateways/{gw}/revisions/{rev}
```

Active revisions return `409 revision_active`.

Set a per-gateway limit:

```http
PATCH /v1/namespaces/{ns}/gateways/{gw}
{ "revisionLimit": 10 }
```

Use `{"clearRevisionLimit": true}` to fall back to the control-plane default.

```bash
./scripts/revision-limit-demo.sh
```

## Error format

Validation failures return `422` with every problem at once:

```json
{
  "error": {
    "code": "invalid_spec",
    "message": "the spec has validation errors",
    "details": {
      "errors": [
        { "path": "routes[0].upstream", "message": "route references unknown upstream `files`" }
      ]
    }
  }
}
```

Conflicts follow the same shape, with a stable `code` such as
`revision_limit_reached`, `revision_active`, `consumer_in_use`, `consumer_exists`,
`credential_limit_reached`, `subscription_limit_reached`, `subscription_exists`,
`subscription_name_conflict`, or `draft_conflict`. See [Consumers](./consumers.md)
and [Catalog](./catalog.md) for the codes specific to those resources.
