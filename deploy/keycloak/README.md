# Keycloak profiles

| Profile | Database | Keycloak | Realm |
| --- | --- | --- | --- |
| `demo` | CNPG, 1 instance | 2 replicas | base realm + demo users; self-registration on |
| `operator-prod` | CNPG, 1 instance | 1 replica | base realm only; self-registration off |

Both profiles are currently **non-HA** and have **no automated database backup**.
Losing the database pod or its node causes downtime. Realm configuration is in
Git, but users, credentials, sessions, and audit data are not.

## Demo

```bash
./scripts/keycloak-demo.sh
```

The demo profile includes `alice` / `alice`, `bob` / `bob`, `carol` / `carol`,
the throwaway `keycloak-admin` Secret, and fixed demo client secrets. It sets
`registrationAllowed=true` and imports
`realms/demo/20-demo-users.json` and `realms/demo/30-demo-token-client.json` in
addition to the base realm.

The demo overlay sets `IMPORT_MANAGED_CLIENT=no-delete` because the demo token
client lives in its own import file. keycloak-config-cli treats `clients` as a
fully managed resource: without that setting, importing a file with a `clients`
array deletes every client that file does not list. The base realm is imported
first, so the result would otherwise be a realm with only the demo client.

## Production

Create the required Secrets first:

```bash
kubectl -n pingoway create secret generic keycloak-admin \
  --from-literal=username=admin \
  --from-literal=password='REPLACE_WITH_A_STRONG_PASSWORD'

kubectl -n pingoway create secret generic keycloak-client-secrets \
  --from-literal=BFF_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=CONTROL_PLANE_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=USER_ADMIN_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=CONSUMER_BFF_CLIENT_SECRET='REPLACE_ME'
```

Then apply:

```bash
./scripts/keycloak-config.sh operator-prod
```

Before applying, replace `proxy-trusted-addresses` in
`overlays/operator-prod/kustomization.yaml` with the actual Gateway/Envoy pod
CIDR. The production overlay does not include demo users or self-registration.

Applying `operator-prod` over an existing demo realm does not delete existing
demo users; keycloak-config-cli does not purge users. Start with a fresh realm or
remove the demo accounts through the admin console. Changing the bootstrap
`keycloak-admin` Secret after the first start does not reset an already-created
admin password; rotate it through Keycloak if you are migrating an existing
installation.

## Realm provisioning

`keycloak-config-cli` runs as the `keycloak-config` Job. It imports:

- `realms/base/10-pingoway-realm.json`
- `realms/demo/20-demo-users.json` (demo only)
- `realms/demo/30-demo-token-client.json` (demo only)

Client secrets are injected through `keycloak-client-secrets` using
`$(env:...)` substitution. The same Secret values must be configured on the
control-plane Deployment.

The Helm chart also mounts a `pingoway` login theme that matches the portal.
The Kustomize profiles below set the realm display name but use Keycloak's
default login styling.

Kubernetes Jobs are immutable, so `scripts/keycloak-config.sh` deletes and
recreates the Job whenever the profile is applied.

## Future HA

The first production profile deliberately uses one CNPG instance and one
Keycloak replica. A future HA profile can add a CNPG HA component and raise the
Keycloak replica count without changing the realm files or `/iam` routing.
