# Disconnected data planes

A disconnected data plane serves traffic without a control plane. It loads a
signed snapshot that was compiled elsewhere, usually by CI or a bastion host,
and polls the file for replacements. Nothing in the data plane needs
Kubernetes, a CRD watcher, or connectivity to the control plane.

```mermaid
flowchart LR
  cr[ConfigRevision<br/>Gateway / bundle] --> pgwctl
  keys[Signing keys] --> pgwctl
  auth["Consumers + OAuth clients<br/>(API keys, issuer)"] --> pgwctl

  subgraph iam["Keycloak (IAM)"]
    kc["OIDC / OAuth2<br/>issuer · clients"]
  end

  pgwctl -.->|"OIDC discovery · JWKS"| kc
  pgwctl --> art["snapshot.json<br/>snapshot.json.sig"]
  art -->|"verify signature + hash"| dp1[data plane A]
  art --> dp2[data plane B]

  consumer["Consumer"] -->|"client credentials<br/>(/token)"| dp1
  consumer -->|"API key / OAuth2 JWT"| dp1
  dp1 <-->|"token request"| kc
  dp2 <-->|"token request"| kc
```

Keycloak stays the IAM in this mode: `pgwctl` bakes the issuer, JWKS, and
consumer client mappings into the snapshot, so the data plane validates OAuth2
tokens locally. When the snapshot carries a token endpoint, the data plane also
proxies `/token` to Keycloak, which keeps clients on one address even when
Keycloak is only reachable from the data plane.

The artifact is a normal `CompiledSnapshot` (the same JSON the gRPC stream
carries) with a detached Ed25519 signature. The data plane verifies the
signature, then the snapshot hash, then applies the usual staleness rules.

## 1. Get `pgwctl`

`pgwctl` is a standalone binary with no shared-library dependencies. Use the
container image, or build the static musl binary yourself:

```bash
# Container (the entrypoint is /usr/local/bin/pgwctl)
docker run --rm ghcr.io/naingyeminn/pingoway-pgwctl:1.1.0 --help

# Static musl binary from this repository
cargo build --release --locked -p pgwctl --target x86_64-unknown-linux-musl

# Or build the image
docker build -f Dockerfile.pgwctl -t ghcr.io/naingyeminn/pingoway-pgwctl:1.1.0 .
```

When running the container, mount the working directory and pass your own UID so
written artifacts belong to you:

```bash
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD:/work" -w /work \
  ghcr.io/naingyeminn/pingoway-pgwctl:1.1.0 \
  compile --revision revision.yaml --auth auth.yaml \
  --signing-key keys/pgwctl.key --out artifact
```

## 2. Create a signing key

```bash
pgwctl keygen --out keys
```

This writes `keys/pgwctl.key` (base64 Ed25519 secret, mode `0600`) and
`keys/pgwctl.pub` (base64 public key). It refuses to overwrite an existing pair
unless you pass `--force`. Keep the secret in CI or an HSM-backed secret store;
only the public key goes to the data plane.

The signature covers `pgwctl-snapshot-v1\0` followed by the exact snapshot
bytes, so a signature cannot be replayed as a signature over another file type.

## 3. Describe consumers and OAuth

Create an auth file. Static API keys are hashed by `pgwctl`; the plaintext key
never enters the artifact.

```yaml
# auth.yaml
consumers:
  - name: acme
    keys:
      - key: pk_live_acme_7d91f0c2b6a34e18
        scopes: ["orders:read"]

oauth:
  # Public issuer that appears in access tokens.
  issuer: https://sso.example.com/realms/pingoway
  # Optional when discovery is allowed: jwks and tokenEndpoint are fetched from
  # {issuer}/.well-known/openid-configuration.
  jwks: https://sso.example.com/realms/pingoway/protocol/openid-connect/certs
  tokenEndpoint: https://sso.example.com/realms/pingoway/protocol/openid-connect/token
  audiences: ["pingoway-api"]
  clients:
    - clientId: pingoway-consumer-acme
      consumer: acme
```

API keys use `pk_<environment>_<prefix>_<secret>`. The snapshot stores only the
prefix and a SHA-256 of the full key; presenting the same string is what
authenticates the consumer.

`tokenEndpoint` is optional. When present it is embedded in the snapshot and the
data plane exposes it as `/token`. Older snapshots without the field still work;
`/token` simply returns `503` until a snapshot with a token endpoint is loaded.

Advanced users can supply pre-hashed `credentials` (`consumer`, `prefix`,
`hash`, `scopes`) instead of `consumers`.

### OIDC discovery

When `jwks` or `tokenEndpoint` is missing, `pgwctl` fetches:

```text
{issuer}/.well-known/openid-configuration
```

and requires the returned `issuer` to match the configured issuer after
trailing-slash normalization. Use `--ca-file` when discovery is served by a
private CA:

```bash
pgwctl compile ... --ca-file company-ca.pem
```

Overrides and offline mode:

| Flag | Effect |
| --- | --- |
| `--ca-file` | Trust this PEM CA for discovery |
| `--jwks-override` | Use this JWKS URL instead of discovery/config |
| `--token-endpoint-override` | Use this token URL instead of discovery/config |
| `--no-discovery` | Never call the network; require `jwks` and `tokenEndpoint` |

## 4. Compile and sign

From a `ConfigRevision` (or any document with `spec.bundle`):

```bash
pgwctl compile \
  --revision revision.yaml \
  --auth auth.yaml \
  --signing-key keys/pgwctl.key \
  --out artifact
```

[`deploy/disconnected/revision.example.yaml`](../deploy/disconnected/revision.example.yaml)
and [`auth.example.yaml`](../deploy/disconnected/auth.example.yaml) together
compile into a working artifact.

From a raw `SpecBundle`:

```bash
pgwctl compile \
  --bundle bundle.yaml \
  --gateway edge \
  --sequence 42 \
  --auth auth.yaml \
  --signing-key keys/pgwctl.key \
  --out artifact
```

`spec.gateway` and `spec.sequence` are used when present; `--gateway` and
`--sequence` override them. `--auth-generation` stamps the credential
generation when you want a revocation to win against an older snapshot.
`--generated-at` pins the snapshot timestamp (RFC 3339) so an unchanged input
compiles to the same artifact.

Output:

| File | Purpose |
| --- | --- |
| `snapshot.json` | The compiled snapshot |
| `snapshot.json.sig` | Detached Ed25519 signature over `snapshot.json` |
| `manifest.json` | Gateway, sequence, hash, timestamp, signer |

`manifest.json` is informational; the data plane verifies only the snapshot and
its signature. `--allow-unsigned` writes an unsigned artifact for testing; the
default refuses to write one.

Inspect and verify an artifact before shipping it:

```bash
pgwctl inspect artifact/snapshot.json
pgwctl verify artifact/snapshot.json --pubkey keys/pgwctl.pub
```

### Validation specific to disconnected mode

`pgwctl` rejects configurations that cannot work without a control plane:

- A `consumer_auth` policy with `subscriptions: true` and no explicit
  `consumers`. There are no catalog grants to expand, so list consumers
  explicitly (or set `subscriptions: false`).
- A `consumer_auth` policy that enables `oauth2` while no OAuth provider is
  configured.
- Duplicate OAuth client ids and duplicate API-key prefixes.
- Empty client ids or consumer names.

## 5. Run the data plane

Set the source to `file` and point it at the artifact:

| Variable | Required | Meaning |
| --- | --- | --- |
| `PINGOWAY_MODE` | no | `file` or `grpc`; inferred as `file` when `PINGOWAY_SNAPSHOT_FILE` is set |
| `PINGOWAY_SNAPSHOT_FILE` | yes | Path to `snapshot.json` |
| `PINGOWAY_SNAPSHOT_SIG` | no | Signature path; defaults to `<file>.sig` |
| `PINGOWAY_SNAPSHOT_PUBKEY` | yes unless unsigned | Public-key file |
| `PINGOWAY_SNAPSHOT_REQUIRE_SIGNATURE` | no | Defaults to `true` |
| `PINGOWAY_SNAPSHOT_POLL_SECS` | no | Defaults to `5`, minimum `1` |
| `PINGOWAY_GATEWAY` | yes | Must match the snapshot's gateway; defaults to `edge` |
| `PINGOWAY_STATE_DIR` | no | Last-known-good cache, defaults to `/var/lib/pingoway` |
| `PINGOWAY_OIDC_CA` | no | Extra CA for Keycloak JWKS |
| `PINGOWAY_TOKEN_CA` | no | Extra CA for the `/token` upstream |
| `PINGOWAY_TOKEN_CORS_ORIGINS` | no | Comma-separated browser origins |
| `PINGOWAY_TOKEN_RPS` | no | Per-IP token requests/second, `0` disables |
| `PINGOWAY_PROXY_TLS_ADDR` | no | Extra TLS listener, e.g. `0.0.0.0:8443` |
| `PINGOWAY_PROXY_TLS_CERT` | with TLS addr | PEM certificate chain |
| `PINGOWAY_PROXY_TLS_KEY` | with TLS addr | PEM private key |

The public-key file may contain several base64 keys separated by newlines or
spaces and `#` comments. The signature is accepted when any key matches.

The poller applies a file only when it is valid and newer:

- signature and snapshot hash must verify;
- `gateway` must match `PINGOWAY_GATEWAY`;
- a lower `sequence` is rejected;
- an equal `sequence` with a lower `auth_generation` is rejected;
- a snapshot from a recreated Gateway (`gatewayUid`) is ordered by creation time.

Invalid, stale, or unreadable files are ignored and the current snapshot keeps
serving. Applied snapshots are cached in `PINGOWAY_STATE_DIR` for cold starts.

`PINGOWAY_OIDC_CA` and `PINGOWAY_TOKEN_CA` each fall back to the other, so a
single private CA needs only one variable. Set both when JWKS and the token
endpoint use different CAs.

### Docker Compose

```yaml
services:
  data-plane:
    image: ghcr.io/naingyeminn/pingoway-data-plane:1.1.0
    environment:
      PINGOWAY_MODE: file
      PINGOWAY_GATEWAY: edge
      PINGOWAY_SNAPSHOT_FILE: /etc/pingoway-snapshot/snapshot.json
      PINGOWAY_SNAPSHOT_SIG: /etc/pingoway-snapshot/snapshot.json.sig
      PINGOWAY_SNAPSHOT_PUBKEY: /etc/pingoway-keys/pgwctl.pub
      PINGOWAY_SNAPSHOT_POLL_SECS: "5"
      PINGOWAY_STATE_DIR: /var/lib/pingoway
      PINGOWAY_TOKEN_CORS_ORIGINS: https://portal.example.com
      PINGOWAY_TOKEN_RPS: "10"
    ports:
      - "8000:8000"
      - "9090:9090"
    volumes:
      - ./artifact:/etc/pingoway-snapshot:ro
      - ./keys:/etc/pingoway-keys:ro
      - data-plane-state:/var/lib/pingoway

volumes:
  data-plane-state:
```

A ready-to-edit copy lives at
[`deploy/disconnected/docker-compose.yaml`](../deploy/disconnected/docker-compose.yaml).

Add the TLS listener only when the data plane itself terminates client TLS:

```yaml
    environment:
      PINGOWAY_PROXY_TLS_ADDR: 0.0.0.0:8443
      PINGOWAY_PROXY_TLS_CERT: /etc/pingoway-tls/tls.crt
      PINGOWAY_PROXY_TLS_KEY: /etc/pingoway-tls/tls.key
    ports:
      - "8443:8443"
    volumes:
      - ./tls:/etc/pingoway-tls:ro
```

HTTP stays enabled on `PINGOWAY_PROXY_ADDR`; publish only the TLS port if
clients must not use plaintext.

### Compose with a local Keycloak

The example also ships a lab Keycloak and Postgres:

- `deploy/disconnected/docker-compose.keycloak.yaml`
- `deploy/disconnected/keycloak/pingoway-realm.json`
- `deploy/disconnected/auth.keycloak.yaml`
- `deploy/disconnected/revision.keycloak.yaml`

Compile the snapshot with the internal issuer and explicit endpoints. The host
cannot resolve the Compose service name, so use `--no-discovery`:

```bash
pgwctl keygen --out keys

pgwctl compile \
  --revision deploy/disconnected/revision.keycloak.yaml \
  --auth deploy/disconnected/auth.keycloak.yaml \
  --signing-key keys/pgwctl.key \
  --out artifact \
  --no-discovery
```

Then start the stack:

```bash
docker compose \
  -f deploy/disconnected/docker-compose.yaml \
  -f deploy/disconnected/docker-compose.keycloak.yaml \
  up -d
```

If you are testing a locally built data-plane image, set the tag:

```bash
PINGOWAY_VERSION=dev docker compose \
  -f deploy/disconnected/docker-compose.yaml \
  -f deploy/disconnected/docker-compose.keycloak.yaml \
  up -d
```

| Endpoint | Value |
| --- | --- |
| Issuer | `http://localhost:8081/iam/realms/pingoway` |
| Host admin console | `http://localhost:8081/iam/admin` |
| Admin user | `admin` / `admin` |
| Client | `pingoway-consumer-acme` |
| Client secret | `acme-secret` |
| Audience | `pingoway-api` |

Keycloak imports `keycloak/pingoway-realm.json` only into an empty database. To
re-import after editing the realm, run the same Compose command with `down -v`
first. The admin password and client secret are dev-only.

The realm file name must match the realm name for `--import-realm`:
`pingoway` → `pingoway-realm.json`.

The data plane fetches JWKS and token requests through the internal
`keycloak:8080` service name, so the issuer can remain the host-facing
`localhost:8081` URL. Clients still use the data plane's `/token`.

### Kubernetes

Create the snapshot ConfigMap and install the data-plane chart with snapshot
mode:

```bash
kubectl create namespace pingoway --dry-run=client -o yaml | kubectl apply -f -
kubectl -n pingoway create configmap pingoway-snapshot \
  --from-file=snapshot.json=artifact/snapshot.json \
  --from-file=snapshot.json.sig=artifact/snapshot.json.sig

helm upgrade --install pingoway-data-plane deploy/helm/pingoway-data-plane \
  -n pingoway \
  --set gateway=edge \
  --set snapshot.enabled=true \
  --set snapshot.existingConfigMap=pingoway-snapshot \
  --set-file snapshot.publicKey=keys/pgwctl.pub
```

Or keep the public key in a Secret you manage:

```yaml
snapshot:
  enabled: true
  # Use existingConfigMap for small snapshots, existingClaim for large ones.
  existingConfigMap: pingoway-snapshot
  existingPublicKeySecret: pingoway-snapshot-key
  publicKeyKey: pgwctl.pub
  pollSeconds: 5
```

The chart mounts the ConfigMap or PVC at `snapshot.mountPath` and the public key
at `/etc/pingoway-snapshot-key`. ConfigMaps are capped at 1 MiB by Kubernetes;
use `existingClaim` for larger snapshots and place the artifact there yourself.

For the full values, see
[`deploy/disconnected/values-helm.yaml`](../deploy/disconnected/values-helm.yaml).

## 6. The `/token` proxy

When the snapshot has a `tokenEndpoint`, the data plane answers `POST /token`
by forwarding the request to Keycloak. It is a transparent proxy for every
grant type (`client_credentials`, `password`, `refresh_token`,
`authorization_code`, device flows, and so on), so clients never need direct
network access to Keycloak.

- `/token` bypasses route matching and consumer auth; Keycloak still verifies
  the client credentials.
- `Content-Type`, `Authorization`, `Accept`, and the request body are
  forwarded; the response status, content type, and body are returned.
- CORS is configurable with `PINGOWAY_TOKEN_CORS_ORIGINS` (comma-separated
  origins, or `*`). Preflight requests are answered locally.
- A fixed-window, per-client-IP limit uses `PINGOWAY_TOKEN_RPS`; the default is
  `10` requests per second. `0` disables it. The key is the direct peer
  address, so behind an ingress the limit applies per ingress instance.
- Bodies larger than 1 MiB are rejected with `413`, and a missing
  `Content-Length` with `411`; the proxy buffers the body, so both bounds are
  enforced before forwarding.
- Token responses are marked `cache-control: no-store` and are never logged or
  cached by the gateway.
- Only `POST` is proxied; other non-preflight methods get `405`. Without an
  OAuth provider in the snapshot, the endpoint returns `503`.

If you deploy behind the bundled Gateway API ingress, disable the Keycloak
shortcut so `/token` reaches the data plane:

```yaml
# deploy/helm/pingoway-ingress values
routes:
  apiToken:
    enabled: false
```

`routes.apiToken` rewrites `/token` directly to Keycloak. With it enabled, the
data-plane handler is never reached. The normal `routes.api` catch-all already
forwards `/token` to the data plane.

## 7. Key rotation

The data plane trusts every key in its public-key file. To rotate without
downtime:

1. Generate the new key.
2. Append the new public key to the file the data planes read (and to the
   Kubernetes Secret/ConfigMap).
3. Wait for data planes to observe the file change, or roll them once.
4. Start signing with the new secret.
5. Remove the old public key after every data plane has applied a
   new-key-signed snapshot.

`pgwctl verify` accepts the same multi-key file.

## 8. Troubleshooting

| Symptom | Check |
| --- | --- |
| `PINGOWAY_SNAPSHOT_PUBKEY is required` | Set it, or set `PINGOWAY_SNAPSHOT_REQUIRE_SIGNATURE=false` for a test |
| `snapshot signature does not match any trusted key` | The artifact was signed by a different key, or the file was modified after signing |
| Snapshot never applies | Look for `ignoring stale snapshot` or a gateway mismatch in the data-plane log |
| `/token` returns `503` | The loaded snapshot has no `oauth.tokenEndpoint`; recompile with OAuth configured |
| `/token` reaches Keycloak directly | `routes.apiToken.enabled` is still `true` in the ingress chart |
| Discovery fails with a private CA | Pass `--ca-file` to `pgwctl compile` |
| JWKS or `/token` fails with a private CA | Set `PINGOWAY_OIDC_CA` and/or `PINGOWAY_TOKEN_CA` |

## Related

- [Consumers](./consumers.md) for API keys, OAuth clients, and `consumer_auth`.
- [Configuration](./configuration.md) for the bundle schema and environment
  reference.
- [Deploying](./deploying.md) for the connected deployment path.
