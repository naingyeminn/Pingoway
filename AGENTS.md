# AGENTS.md

Guidance for coding agents in this repository. User-facing documentation lives in
[`docs/`](./docs). This file is the map, the commands, and the traps — not a
tutorial. Read [`README.md`](./README.md) for the design and
[`docs/security.md`](./docs/security.md) for the security posture.

## Where to look

| Area or task | Files |
| --- | --- |
| Wire contract, validation, compile | `crates/gateway-config/src/{spec,snapshot,compile,error}.rs` |
| Publisher REST API | `crates/control-plane/src/api.rs` (anchors below), `portal/src/api.ts`, `docs/api.md` |
| Auth: static tokens, OIDC, roles | `crates/control-plane/src/auth.rs`, `docs/identity.md` |
| Browser login: BFF, PKCE, cookies | `crates/control-plane/src/bff.rs` |
| Keycloak Admin API: clients, users | `crates/control-plane/src/oauth.rs` |
| Reconcile loop, credentials, status | `crates/control-plane/src/{controller,state}.rs` |
| Catalog index, pagination, grants, subscriptions | `crates/control-plane/src/{catalog,api}.rs`, `docs/catalog.md` |
| gRPC distribution, mTLS | `crates/control-plane/src/distributor.rs`, `proto/distribution.proto` |
| OpenAPI import and diff | `crates/control-plane/src/{openapi,openapi_diff,version}.rs` |
| Proxy hot path, auth policies, balancing | `crates/data-plane/src/{proxy,routing,credentials}.rs` |
| Rate limits, `/token`, JWT | `crates/data-plane/src/{limits,token,oauth}.rs` |
| Snapshot cache/watch, signatures | `crates/data-plane/src/{store,watch,file_watch,signature}.rs` |
| Offline compiler and signer | `crates/pgwctl/src/main.rs` |
| Portal consoles | `portal/src/{App,ConsumerApp,AdminApp}.tsx` |
| Portal HTTP, errors, helpers | `portal/src/{api,errors,util}.ts` |
| Portal static server + API proxy | `crates/portal-server/src/{router,proxy,headers,tls}.rs` |
| Environment variables | `crates/<crate>/src/config.rs`, `docs/configuration.md`, `deploy/helm/<chart>/values.yaml` |
| CRDs | `deploy/crds/`, then `make helm-crds` |
| Deploy, manifests, scripts | `deploy/` (base, overlays, crds, helm, keycloak), `scripts/`, `docs/deploying.md` |
| Guides | `docs/` — start with `configuration.md`, `security.md`, `operations.md` |

`api.rs` section anchors (grep these instead of reading the 5.6k-line file):
`// Gateways`, `// Draft + validation`, `// Publish, revisions, rollback`,
`// Consumers and credentials`, `// API catalog and subscriptions`,
`// Developer catalog (owner-scoped)`, `// Admin (Keycloak users, groups, quotas)`,
`// Developer console (owner-scoped)`, `// Helpers`.

`App.tsx` components: `PublisherApp`, `RoutesEditor`, `UpstreamsEditor`,
`PoliciesEditor`, `CatalogPanel`, `SubscriptionsPanel`, `ConsumersPanel`,
`ProductCreateDialog`, `OpenApiReimportDialog`.

## Invariants (do not break these)

- Config lives in CRDs. Publishing freezes a `ConfigRevision` and moves
  `Gateway.spec.activeRevision`; rollback is a pointer move.
- The data plane never reads etcd/Postgres/Kubernetes. It receives one
  content-addressed snapshot over gRPC (or a signed file) and swaps it with
  `ArcSwap`.
- `gateway-config` is the single wire contract (`SpecBundle` in,
  `CompiledSnapshot` out). Compilation is deterministic, `hash` is the identity,
  and `verify()` must pass before a snapshot is applied.
- Snapshot order is `sequence`, then `authGeneration`, then the Gateway
  UID/creation time. Credential and grant changes bump `authGeneration`; they do
  not create revisions.
- Credentials are hashed before they reach a snapshot. Plaintext API keys are
  shown once at creation.
- Every mutation emits `tracing::info!(target: "audit", action = ..., actor = ...)`.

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
- Docs diagrams are rendered Mermaid, never ASCII art.
- Portal: all HTTP goes through `portal/src/api.ts`; errors through
  `portal/src/errors.ts`; shared helpers in `util.ts`. Tokens live in
  `sessionStorage`, never `localStorage`.
- Deploy: kustomize and Helm are both supported. Keep their behaviour in sync
  (security contexts, probes, env, ports). Chart tarballs under
  `deploy/helm/pingoway-stack/charts/` are release artifacts — don't commit
  locally rebuilt ones.

## Traps

- **`target/` can be root-owned** (container builds). `cargo` then fails with
  `Permission denied`: `sudo chown -R "$USER" target`, or set
  `CARGO_TARGET_DIR` (the verify script falls back automatically).
- **Portal CSP hash**: the `sha256-…` for the inline theme script in
  `portal/index.html` lives in `crates/portal-server/src/headers.rs`. The
  `csp_hash_matches_the_portal_entry_document` test fails if the two drift, so
  run `cargo test -p portal-server` after editing that script.
- **`cargo audit`**: reproduce with `cargo audit` (install once:
  `cargo install cargo-audit --locked`), fix with `cargo update -p <crate>`.
  Unmaintained/yanked entries are warnings; vulnerabilities fail.
- Kind-cluster, Keycloak-import, and CI-workflow traps are in
  [`AGENT-NOTES.md`](./AGENT-NOTES.md). Read that file only when the task
  touches those areas.

## Working efficiently

- **Locate before reading.** Grep for symbols, use the anchors above, read the
  needed range. Never dump a 5k-line file.
- **Skip generated and vendored paths**: `target/`, `artifact/`, `Cargo.lock`,
  `portal/node_modules/`, chart tarballs, and
  `security_best_practices_report.md` (a one-off audit, not current guidance).
- **Capture, then summarise.** Redirect builds/tests to a log and show
  `tail`/error lines; run `make verify` instead of separate commands.
- **Batch.** `cargo check -p <crate>` while iterating; full verification at
  commit boundaries, not after every edit.
- **Subagents**: give them a bounded area and require ranked findings with
  `file:line`, evidence, and a fixed max length. No full-file dumps.
- **Prefer docs over code** for intended behaviour; the table above names the
  doc to read instead of reverse-engineering source.
- **History**: `git log --oneline`, `git diff --stat`, `git show <path>` before
  re-reading files.

## Branch and commit flow

- One branch per change (`fix/…`, `chore/…`), conventional commit subjects, merge
  with `--no-ff`, run `make verify` before merging, then push `main` when asked.
  Never rewrite pushed history.
