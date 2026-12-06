# Operations

## Failure behaviour

| Failure | What happens |
| --- | --- |
| Control plane down | Data planes keep serving; they retry the stream with capped backoff |
| Data plane restarted | Restores the last snapshot from `/var/lib/pingoway/<gateway>.json` |
| Control plane restarted | Recompiles every active revision from CRDs and repopulates the stream |
| Keycloak / JWKS unavailable | Control plane starts, keeps the last keys from its ConfigMap, `/readyz` reports `degraded`, and refresh retries with backoff |
| Bad draft | Rejected with `422`; nothing is persisted or distributed |
| Bad active revision | Status flips to `Invalid`; the previously distributed snapshot is untouched |
| Upstream connect failure | The request is retried on another endpoint, up to `PINGOWAY_UPSTREAM_MAX_RETRIES`; repeated failures eject an endpoint for `PINGOWAY_UPSTREAM_EJECTION_SECS` |
| Gateway deleted | Data planes keep serving the last snapshot until they are stopped or redeployed; products/subscriptions are only removed with an explicit cascade |
| Schema mismatch | Data plane refuses the payload and keeps its current snapshot |

Only connect failures trigger failover; the request is never sent twice, so
non-idempotent methods are safe. Retry count, connect timeout, ejection
threshold, and ejection cooldown are tuned with the
`PINGOWAY_UPSTREAM_*` variables listed in
[`configuration.md`](configuration.md#data-plane).

## Observability

```bash
curl -s localhost:9090/metrics | grep -E 'pingoway_requests_total|pingoway_upstream_'
kubectl get gw -n pingoway
kubectl get rev -n pingoway
```

Every response carries `x-pingoway-snapshot`, which is the cheapest way to confirm
which config served a request. Counters are per instance; fleet aggregation is
Prometheus's job. `/v1/status` reports JWKS, reconcile, catalog, consumer, gateway,
and revision counts.

## Tests

```bash
cargo test -p gateway-config   # compiler: validation, ordering, hashing
cargo test -p gateway-jwks     # cache refresh, persistence, backoff
cargo test -p data-plane       # routing, path rewrite, limiter, disk restore, OAuth2
cargo test -p control-plane    # settings, token compare, catalog index, summaries, Keycloak client
```

The compiler tests are the important ones: they pin down ordering and hash
determinism, which the publish/rollback story depends on.

With the control plane, data plane and a local upstream running, the full loop is
one script:

```bash
./scripts/smoke.sh
```

## Cross-cluster distribution

The data plane can run in a different cluster from the control plane. It needs no
Kubernetes credentials: it opens one outbound gRPC watch stream, caches the last
snapshot on disk, and reconnects with backoff while continuing to serve.

On the control plane, set `PINGOWAY_GRPC_TLS_CERT` and `PINGOWAY_GRPC_TLS_KEY` to
enable TLS, `PINGOWAY_GRPC_TLS_CLIENT_CA` to require and verify data-plane client
certificates, and optionally `PINGOWAY_GRPC_ALLOWED_CLIENT_FINGERPRINTS` to pin
allowed client certificates.

On the data plane, point `PINGOWAY_CONTROL_PLANE` at `https://…:50051`, set
`PINGOWAY_CONTROL_PLANE_CA` to verify the server, present
`PINGOWAY_CONTROL_PLANE_CERT` / `_KEY`, and use `PINGOWAY_CONTROL_PLANE_DOMAIN`
for SNI when the endpoint is an IP or alias. The variables are listed under
[gRPC TLS](./configuration.md#grpc-tls) and
[Data plane](./configuration.md#data-plane).

`make mtls-demo` generates a local CA, server certificate, and data-plane client
certificate, patches both deployments (`deploy/mtls/`), pins the client
fingerprint, and verifies the handshake. The deployment stays on mTLS; re-run
`make kind-up` for the plaintext default.

For a real multi-cluster deployment:

- expose the control-plane gRPC port through an L4 internal load balancer,
  PrivateLink, or a private overlay; do not expose plaintext `:50051`;
- allow data-plane egress to the control plane, the JWKS endpoint, upstreams, and
  DNS;
- upstream hostnames must resolve from every data-plane cluster, or run a separate
  `Gateway` per cluster with cluster-local upstreams;
- issue one client certificate per data-plane cluster and keep the fingerprint
  allowlist current;
- upgrade the control plane and data planes together when the snapshot schema
  changes; a data plane holds its last-known-good snapshot while disconnected.

The watch stream carries hashed credentials and catalog grants. Protect it with
mTLS and network policy, and do not terminate TLS at a shared proxy that strips
client certificates.
