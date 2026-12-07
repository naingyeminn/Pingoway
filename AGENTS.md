# AGENTS.md

Guidance for coding agents working in this repository. User-facing
documentation lives in [`docs/`](./docs); this file is the fast map, the
commands, and the traps.

## What this is

Pingoway is a programmable API gateway: a Rust control plane (axum + Kubernetes
CRDs + a gRPC distributor), a Pingora data plane that consumes immutable
compiled snapshots, and a Vite/React portal (three consoles: publisher,
developer, admin).

Read [`README.md`](./README.md) for the design, then
[`docs/security.md`](./docs/security.md) for the security posture.

## Architecture invariants (do not break these)

- Config lives in CRDs (`deploy/crds/`). Publishing freezes a `ConfigRevision`
  and moves `Gateway.spec.activeRevision`; rollback is a pointer move.
- The data plane never reads etcd/Postgres/Kubernetes. It receives one
  content-addressed snapshot over gRPC (or a signed file) and swaps it with
  `ArcSwap`.
- `gateway-config` is the single wire contract (`SpecBundle` in,
  `CompiledSnapshot` out). Compilation is deterministic; `hash` is the
  identity; `verify()` must pass before a snapshot is applied.
- Snapshot ordering is `sequence`, then `authGeneration`, then the Gateway
  UID/creation time for recreated gateways. Credential and grant changes do not
  create revisions; they bump `authGeneration`.
- Credentials are hashed before they reach a snapshot. Plaintext API keys are
  shown once at creation.
- Every mutation emits `tracing::info!(target: "audit", action = ..., actor = ...)`.

## Repo map

| Area | Where |
| --- | --- |
| Wire contract, validation, compile | `crates/gateway-config/src/{spec,snapshot,compile,error}.rs` |
| Publisher REST API (~80 handlers) | `crates/control-plane/src/api.rs` — see section anchors below |
| Auth (static tokens, OIDC, roles) | `crates/control-plane/src/auth.rs` |
| Browser login (BFF, PKCE, cookies) | `crates/control-plane/src/bff.rs` |
| Keycloak Admin API (clients, users) | `crates/control-plane/src/oauth.rs` |
| Reconcile loop, credentials, status | `crates/control-plane/src/controller.rs`, `state.rs` |
| Catalog index, pagination, grants | `crates/control-plane/src/catalog.rs` |
| gRPC distribution + mTLS | `crates/control-plane/src/distributor.rs`, `proto/distribution.proto` |
| OpenAPI import/diff | `crates/control-plane/src/{openapi,openapi_diff,version}.rs` |
| Proxy hot path, auth policies, balancing | `crates/data-plane/src/proxy.rs`, `routing.rs`, `credentials.rs` |
| Rate limits, `/token` proxy, JWT | `crates/data-plane/src/{limits,token,oauth}.rs` |
| Snapshot cache/watch, signatures | `crates/data-plane/src/{store,watch,file_watch,signature}.rs` |
| Offline compiler/signer | `crates/pgwctl/src/main.rs` |
| Portal API client / errors / utils | `portal/src/{api,errors,util}.ts` |
| Portal consoles | `portal/src/{App,ConsumerApp,AdminApp}.tsx` |
| Deployment | `deploy/` (base, overlays, crds, helm, keycloak), `scripts/` |
| Guides | `docs/` (start with `configuration.md`, `security.md`, `operations.md`) |

`api.rs` section anchors (grep these instead of reading the file):
`// Gateways`, `// Draft + validation`, `// Publish, revisions, rollback`,
`// Consumers and credentials`, `// API catalog and subscriptions`,
`// Developer catalog (owner-scoped)`, `// Admin (Keycloak users, groups, quotas)`,
`// Developer console (owner-scoped)`, `// Helpers`.

`App.tsx` components: `PublisherApp`, `RoutesEditor`, `UpstreamsEditor`,
`PoliciesEditor`, `CatalogPanel`, `SubscriptionsPanel`, `ConsumersPanel`,
`ProductCreateDialog`, `OpenApiReimportDialog`.

## Commands

Prerequisites are in [`docs/getting-started.md`](./docs/getting-started.md#prerequisites).

```bash
# Inner loop
cargo check -p control-plane            # or data-plane / gateway-config
cargo test -p gateway-config            # targeted tests
cd portal && npm run typecheck          # tsc only

# Full gate (one command, summary output, logs in $TMPDIR/pingoway-verify)
make verify                             # fmt+clippy+tests, portal, manifests, audit
make verify-fast                        # fmt+clippy+Rust tests
make verify-portal
make verify-manifests
make verify-audit

# Cluster validation (slow; builds images)
make kind-up                            # ./scripts/kind-deploy.sh
./scripts/keycloak-demo.sh              # demo realm + OIDC wiring + token check
./scripts/keycloak-config.sh operator-prod
make kind-status
make kind-down

# Targeted deploy checks
kubectl kustomize deploy/overlays/prod
helm lint deploy/helm/pingoway-control-plane
helm dependency build deploy/helm/pingoway-stack   # then restore charts/ tarballs
docker run --rm -v "$PWD:/repo" -w /repo rhysd/actionlint:1.7.12
```

## Verification matrix

| Change | Run |
| --- | --- |
| Rust source | `make verify-fast` (fmt, clippy `-D warnings`, tests) |
| Portal source | `make verify-portal` (oxlint, vitest, `tsc` + build) |
| CRDs, kustomize, Helm, workflows | `make verify-manifests` |
| Dependencies (`Cargo.lock`) | `make verify-fast` + `make verify-audit` |
| Anything user-visible | update `docs/` in the same change |

## Conventions

- Rust: 2021 edition, `rustfmt`, clippy clean. Put unit tests in the same file
  (`#[cfg(test)] mod tests`) next to the logic.
- API errors use `ApiError` (`code`, `message`, optional `details`); validation
  returns all problems at once with `422 invalid_spec`. Never leak Kubernetes
  or Keycloak internals to clients — log the detail, return a generic message.
- Long-running writes use optimistic concurrency: include
  `metadata.resourceVersion` in the patch and map `409` (see
  `conflict_to_invalid_transition`, `draft_patch_error`).
- New environment variables need: parsing in `config.rs`, a row in
  `docs/configuration.md`, and a Helm value if the chart should expose it.
- Changing a CRD means updating `deploy/crds/` **and** running `make helm-crds`
  (the chart copies are committed).
- Anything visual in docs/diagrams is rendered (Mermaid/TikZ in notes); the
  repo's own docs use Mermaid.
- Portal: all HTTP goes through `portal/src/api.ts`; errors through
  `portal/src/errors.ts`; shared helpers in `util.ts`. Tokens live in
  `sessionStorage`, never `localStorage`.
- Deploy: kustomize and Helm are both supported. Keep their behaviour in sync
  (security contexts, probes, env, ports). Chart tarballs under
  `deploy/helm/pingoway-stack/charts/` are release artifacts — don't commit
  locally rebuilt ones.

## Environment traps (learned the hard way)

- **`target/` can be root-owned** (container builds). `cargo` then fails with
  `Permission denied`; either `sudo chown -R "$USER" target` or set
  `CARGO_TARGET_DIR` (the verify script falls back automatically).
- **Fresh kind clusters are slow**: CNPG's PostgreSQL and Keycloak images take
  minutes to pull. If `keycloak-demo.sh` times out at `keycloak-config`, wait
  for Keycloak (`kubectl -n pingoway wait --for=condition=Ready pod/keycloak-0
  --timeout=420s`) and re-run it.
- **keycloak-config-cli treats `clients` as fully managed**: an import file
  with a `clients` array replaces the whole client set. The demo overlay
  imports an extra client file, so it sets `IMPORT_MANAGED_CLIENT=no-delete`.
  Do not add another `clients`-bearing realm file without the same guard.
  Re-running an unchanged file on an existing realm is also a no-op (stored
  checksum); to force a fresh import of the demo realm, delete the realm first.
- **Portal CSP hash**: the inline theme script in `portal/index.html` is allowed
  by a `sha256-…` in `portal/default.conf.template`. If you edit that script,
  recompute the hash (command is in the comment above the header) or the
  script silently stops running in the nginx image.
- **`cargo audit` advisories** appear in CI with little notice. Reproduce with
  `cargo audit` (install once: `cargo install cargo-audit --locked`), then
  `cargo update -p <crate>` for patched versions. Unmaintained/yanked entries
  are warnings; vulnerabilities fail.
- **CI `manifests` workflow** renders every overlay/chart and runs actionlint.
  Reusable-workflow permission caps fail at dispatch time — grant the nested
  job's permissions (including `security-events: write` / `actions: read`) in
  the caller job.

## Working efficiently (agent rules)

- **Locate before reading.** `grep`/ripgrep for symbols, use the section
  anchors above, and read only the needed range. Never dump a 5k-line file.
- **Capture, then summarise.** Redirect builds/tests to a log and show
  `tail`/error lines; run `make verify` instead of separate commands.
- **Batch.** `cargo check -p <crate>` while iterating; full verification at
  commit boundaries, not after every edit.
- **Subagents**: give them a bounded area and require ranked findings with
  `file:line`, evidence, and a fixed max length. Do not ask for full-file
  dumps.
- **Prefer docs over code** for intended behaviour: `docs/configuration.md`,
  `docs/security.md`, `docs/api.md`, `docs/identity.md`, `docs/catalog.md`,
  `docs/operations.md`.
- **History**: `git log --oneline`, `git diff --stat`, `git show <path>` before
  re-reading files.

## Branch and commit flow

- One branch per change (`fix/…`, `chore/…`), conventional commit subjects,
  merge with `--no-ff`, run `make verify` before merging, then push `main`
  when asked. Never rewrite pushed history.
