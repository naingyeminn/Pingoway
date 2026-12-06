# Local Keycloak for disconnected mode

This is a lab Keycloak for the Compose example. It is not production hardened:
it uses `start-dev`, HTTP inside the Compose network, and a dev client secret.

- Issuer: `http://localhost:8081/iam/realms/pingoway`
- Admin console: <http://localhost:8081/iam/admin>
- Admin user: `admin` / `admin`
- Client: `pingoway-consumer-acme`
- Client secret: `acme-secret`
- Audience scope: `pingoway-api`

The data plane fetches JWKS and token requests through the internal
`keycloak:8080` service name, so those endpoints do not need to be
host-reachable.

The realm is imported by `--import-realm` only when the Postgres volume is
empty. After editing the realm JSON, reset the database:

```bash
docker compose \
  -f deploy/disconnected/docker-compose.yaml \
  -f deploy/disconnected/docker-compose.keycloak.yaml \
  down -v
```

Then start it again with the command in the parent README.
