# Agent notes

Deep notes referenced by [`AGENTS.md`](./AGENTS.md). Not user documentation.
Read only when the task touches the areas below.

## Fresh kind clusters are slow

CNPG's PostgreSQL and Keycloak images take minutes to pull. If
`keycloak-demo.sh` times out at `keycloak-config`, wait for Keycloak and re-run:

```bash
kubectl -n pingoway wait --for=condition=Ready pod/keycloak-0 --timeout=420s
./scripts/keycloak-demo.sh
```

## keycloak-config-cli treats `clients` as fully managed

An import file with a `clients` array replaces the whole client set. The demo
overlay imports an extra client file, so it sets
`IMPORT_MANAGED_CLIENT=no-delete` (see
`deploy/keycloak/overlays/demo/job-registration.yaml`). Do not add another
`clients`-bearing realm file without the same guard.

Re-running an unchanged file on an existing realm is also a no-op (stored
checksum); to force a fresh import of the demo realm, delete the realm first.

## Portal CSP hash

`portal/index.html` carries an inline theme script that the portal server
allows by a `sha256-…` in `crates/portal-server/src/headers.rs`. If you edit
that script, update the constant; the
`csp_hash_matches_the_portal_entry_document` test recomputes the hash and fails
until it matches. To print the value, run this from the repository root:

```bash
python3 -c 'import hashlib,base64;raw=open("portal/index.html").read();s=raw.index("<script>")+8;print("sha256-"+base64.b64encode(hashlib.sha256(raw[s:raw.index("</script>",s)].encode()).digest()).decode())'
```

## CI `manifests` workflow

It renders every overlay/chart and runs actionlint. Reusable-workflow
permission caps fail at dispatch time — grant the nested job's permissions
(including `security-events: write` / `actions: read`) in the caller job.
