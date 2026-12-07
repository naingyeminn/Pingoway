# Identity and access

Publishers can authenticate with static bearer tokens, OIDC ID tokens, or
Keycloak browser login (BFF). Consumers sign in to the developer console through
a separate Keycloak client. Static token configuration and roles live in the
[Publisher API](./api.md#authentication); environment variables are collected in
the [configuration reference](./configuration.md#environment-variables).

## OIDC

Set `PINGOWAY_OIDC_ISSUER`, `PINGOWAY_OIDC_AUDIENCE` and `PINGOWAY_OIDC_JWKS`
together to accept OIDC ID tokens in addition to static tokens. The roles claim
defaults to `groups`, the name claim to `preferred_username` (falling back to
`sub`), and the role prefix to `pingoway-`. The full table is under
[OIDC settings](./configuration.md#oidc).

Only asymmetric algorithms are accepted (RS256/384/512, ES256/384); `exp`, `iss`
and `aud` are required, with 30s leeway. The JWKS is refreshed in the background,
so key rotation does not require a restart.

## Identity provider resilience

The control plane never fails startup because Keycloak is unavailable.

- The last good JWKS is kept in memory and in a ConfigMap
  (`control-plane-jwks-<hash>`) in the control-plane namespace.
- A background task refreshes it every 5 minutes. Failures keep the previous keys
  and retry with `5s → 10s → 20s → 40s → 60s` backoff.
- If the first fetch fails and there is no cache, the API still starts; OIDC
  requests fail closed until a refresh succeeds.
- `/readyz` returns `200` with `status: degraded` while keys are stale or missing.
  Static tokens, existing sessions, and the last published snapshot keep working.
  Set `PINGOWAY_REQUIRE_JWKS=true` to return `503` instead when a configured JWKS
  has no keys.
- `/v1/status` shows refresh timestamps, the last error, and the cache source.

The refresh, retry, timeout, and cache variables are listed under
[JWKS settings](./configuration.md#jwks).

`scripts/oidc-demo.sh` generates a throwaway key and token to exercise the path
without an IdP:

```bash
./scripts/oidc-demo.sh            # prints whoami and a JWT to paste in the portal
PUBLISH=1 ./scripts/oidc-demo.sh  # also publish with the JWT
```

## Keycloak

Keycloak runs under the **Keycloak Operator**. Profiles live under
`deploy/keycloak/`:

| Profile | Database | Keycloak | Use |
| --- | --- | --- | --- |
| `demo` | CNPG, 1 instance | 2 replicas | Kind, lab, demo users and self-registration |
| `operator-prod` | CNPG, 1 instance | 1 replica | Initial non-HA on-prem production |

Common settings:

- public issuer `https://portal.pingoway.test/iam/realms/pingoway`; Envoy
  terminates TLS and the portal proxies `/iam` to Keycloak
- `http-relative-path=/iam`, `sslRequired=external`
- JWKS and token endpoints remain reachable from the control plane over the
  internal `/iam` path
- the previous `/idp` prefix is no longer served; it returns `404`
- realm settings, clients, groups, roles, and the user profile are provisioned
  declaratively by `keycloak-config-cli` as a Kubernetes Job

The current profiles are **non-HA**: one CNPG instance and no automated
database backup. A lost node or database pod causes downtime. The demo profile
adds demo users and self-registration; production does not.

Install the operators once:

```bash
./scripts/install-keycloak-operators.sh
```

This script is for the kustomize/demo path. If you install the Helm charts on a
fresh cluster, install the `pingoway-operators` release first; do not run both
paths for the same cluster.

Demo:

```bash
./scripts/keycloak-demo.sh            # prints whoami and a token
PUBLISH=1 ./scripts/keycloak-demo.sh  # also publish as alice
```

Production requires Secrets before applying the profile:

```bash
kubectl -n pingoway create secret generic keycloak-admin \
  --from-literal=username=admin \
  --from-literal=password='REPLACE_WITH_A_STRONG_PASSWORD'

kubectl -n pingoway create secret generic keycloak-client-secrets \
  --from-literal=BFF_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=CONTROL_PLANE_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=USER_ADMIN_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=CONSUMER_BFF_CLIENT_SECRET='REPLACE_ME'

./scripts/keycloak-config.sh operator-prod
```

For a values-driven install, use the Helm charts under
[`deploy/helm`](../deploy/helm/README.md); set `global.domain` and keep the
Keycloak chart and ingress chart on the same hostnames.

The realm files are
[`deploy/keycloak/realms/base/10-pingoway-realm.json`](../deploy/keycloak/realms/base/10-pingoway-realm.json)
and, for the demo only,
[`deploy/keycloak/realms/demo/20-demo-users.json`](../deploy/keycloak/realms/demo/20-demo-users.json).
`keycloak-config.sh` recreates the Job because Kubernetes Jobs are immutable and
the realm ConfigMaps are mounted at `/config`.

CNPG creates the database credentials (`keycloak-db-app`) and the
`keycloak-db-rw` service. There is currently no S3 or volume-snapshot backup
configuration; realm JSON in Git recreates clients and groups, not users,
credentials, sessions, or audit data. See
[Manual deployment](./manual-deployment.md#oidc-keycloak-and-browser-login) and
the [Keycloak profile README](../deploy/keycloak/README.md) for profile details.

### Users, groups, and self-registration

Keycloak groups are the assignment surface; realm roles are the application
contract. `keycloak-config-cli` creates this mapping:

| Group | Realm role | Capability |
| --- | --- | --- |
| `/admins` | `pingoway-admin` | user administration, plus all publisher capabilities |
| `/publishers` | `pingoway-publisher` | publish gateways, manage catalog and subscriptions |
| `/developers` | `pingoway-developer` | developer console, owned consumers, catalog subscriptions |
| `/pending` | — | registered but not approved |

Users can belong to several groups; realm roles are the union, and tokens still
carry `realm_access.roles`. `pingoway-developer` maps to the control plane's
`consumer` role; the legacy `pingoway-consumer` role is still accepted.

Self-registration is enabled only in the demo profile:

```text
registrationAllowed          = true
registrationEmailAsUsername  = false
verifyEmail                  = false   # demo only; use SMTP in production
defaultGroups                = ["/pending"]
```

A new account therefore lands in `/pending` and must be approved before it can use
the developer workspace. Production sets `registrationAllowed=false`; create
users through the admin console instead.

Pending users can sign in, but the portal shows an approval screen instead of the
developer workspace.

Administrators manage membership in the Keycloak console:

```text
https://portal.pingoway.test/iam/admin/pingoway/console
carol / carol
```

The `/admins` group has only `view-users`, `query-users`, `manage-users`,
`view-realm`, and `query-groups` on the `realm-management` client. It is not a
realm superuser. The bootstrap `admin` / `admin` account remains the break-glass
credential in the master realm.

The realm user profile uses `unmanagedAttributePolicy=ADMIN_EDIT`, so the
`pingowayConsumerLimit` attribute is visible and editable to admins but not
editable from the user account console. The control-plane service account also has
`view-users`, which lets it read that attribute for self-service quotas.

Roles are baked into tokens and the BFF session. After an admin changes a user's
group, the user clicks **Refresh permissions** in the portal (or signs out and
back in) to obtain a new token. The portal shows this action on the approval
screen and in the header.

Production should enable SMTP + email verification, require OTP for `/admins`, and
keep registration invitation-only if the portal is not public.

## Pingoway admin console

Administrators can manage users without opening the Keycloak console:

```text
https://portal.pingoway.test/admin
carol / carol
```

The page lists Keycloak users with their managed group, enabled state, owned
consumers, and effective consumer limit. It can:

- move a user between `/pending`, `/developers`, `/publishers`, and `/admins`
- set a per-user `pingowayConsumerLimit`, or clear it to use the default
- disable or enable an account
- search by username or email

Role changes still require the user to click **Refresh permissions** or sign in
again. Consumer-limit changes apply immediately because the control plane reads
the Keycloak attribute at creation time.

The admin page uses a dedicated Keycloak service account, separate from the
OAuth-client provisioner. Its variables (`PINGOWAY_KEYCLOAK_USER_ADMIN_*`) are
listed under [Keycloak](./configuration.md#keycloak).

`scripts/bff-demo.sh` creates that client and grants only `manage-users`,
`view-users`, `query-users`, `view-realm`, and `query-groups`. If the variables
are missing, `/v1/admin` returns `503 admin_not_configured`; the rest of the
control plane keeps working.

The admin console uses the publisher BFF session. Static bearer tokens with the
`admin` role can call the `/v1/admin` API, but the browser page itself requires
browser login.

## Browser login (BFF)

`scripts/bff-demo.sh` turns the portal's paste-token field into Keycloak login:

- confidential client `pingoway-publishers` with authorization code + PKCE
- realm-role mapper into the ID token
- encrypted HttpOnly session cookie plus a CSRF token for mutations
- separate browser-facing issuer and in-cluster JWKS/token endpoint

```bash
./scripts/bff-demo.sh
# open https://portal.pingoway.test and sign in as alice / alice
# developer console: /developer (bob / bob)
# Keycloak admin console: https://portal.pingoway.test/iam/admin/pingoway/console (carol / carol)
```

In the demo profile the login page also offers self-registration. New accounts
land in the `/pending` group by default and must be approved in the Pingoway
admin console; production has registration disabled.

The flow is verifiable without a browser:

```bash
./scripts/ingress-smoke.sh   # bff-smoke.sh is a compatibility alias
# drives Keycloak's login form, completes the exchange, publishes via session
```

The portal calls the API with the session cookie; publishing still requires the
`publisher` role. Bearer tokens remain supported for automation, and the portal
offers "Use a token instead" as a fallback. The redirect URI is derived from the
request origin (allowlisted), so `localhost` and `127.0.0.1` both work; Keycloak
must have the matching callback registered.

### Realm clients

The base realm ships two browser-facing clients:

- `pingoway-publishers` / `pingoway-consumers` — confidential clients used by the
  BFF, authorization code + PKCE, with explicit redirect URIs.
- `pingoway-portal` — public audience client with explicit redirect URIs, S256
  PKCE required, and the password grant disabled.

Demo scripts that mint user tokens with the password grant use
`pingoway-demo-tokens`, which exists only in the demo overlay. Its audience
mapper adds `pingoway-portal`, which is what the control plane validates. The
demo overlay sets `IMPORT_MANAGED_CLIENT=no-delete` so importing that extra
client file does not purge the rest of the realm's clients.

If login lands back on the callback URL with a connection error, the port-forward
died (usually because a pod rolled) — restart `./scripts/kind-forward.sh`. Callback
failures otherwise redirect to the portal with a `login_error` message. The
settings are listed under
[BFF environment variables](./configuration.md#bff-browser-login).

Sign-out clears the local encrypted session cookie and then redirects the browser
to Keycloak's RP-initiated logout endpoint with the ID token as `id_token_hint`, so
the Keycloak SSO session is terminated too. The ID token is kept inside the
encrypted session cookie; it is never exposed to the portal. `scripts/bff-demo.sh`
registers the portal root as a valid logout redirect and sets
`post.logout.redirect.uris=+`.
