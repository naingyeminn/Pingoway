.PHONY: fmt check test build portal crds run-control run-data \
	kind-up kind-forward kind-down kind-status metallb oidc-demo keycloak-demo keycloak-config keycloak-prod bff-demo consumer-demo oauth-demo gateway-ingress ingress-smoke subscription-demo consumer-self-service-demo revision-limit-demo openapi-demo mtls-demo path-param-demo versioning-demo \
	poc-up prod-up overlay-diff

fmt:
	cargo fmt --all

check:
	cargo check --workspace --all-targets --locked

test:
	cargo test --workspace --locked

build:
	cargo build --workspace --release --locked

portal:
	cd portal && npm install && npm run build

crds:
	kubectl apply -f deploy/crds/

run-control:
	PINGOWAY_NAMESPACE=default PINGOWAY_PORTAL_TOKEN=dev cargo run -p control-plane

run-data:
	PINGOWAY_CONTROL_PLANE=http://127.0.0.1:50051 \
	PINGOWAY_GATEWAY=edge \
	PINGOWAY_STATE_DIR=$$PWD/data \
	cargo run -p data-plane

portal-dev:
	cd portal && npm install && npm run dev

kind-up:
	./scripts/kind-deploy.sh

metallb:
	./scripts/install-metallb.sh

oidc-demo:
	./scripts/oidc-demo.sh

keycloak-demo:
	./scripts/keycloak-demo.sh

keycloak-config:
	./scripts/keycloak-config.sh $(PROFILE)

keycloak-prod:
	./scripts/keycloak-config.sh operator-prod

bff-demo:
	./scripts/bff-demo.sh

consumer-demo:
	./scripts/consumer-demo.sh

oauth-demo:
	./scripts/oauth-demo.sh

subscription-demo:
	./scripts/subscription-demo.sh

consumer-self-service-demo:
	./scripts/consumer-self-service-demo.sh

revision-limit-demo:
	./scripts/revision-limit-demo.sh

openapi-demo:
	./scripts/openapi-demo.sh

path-param-demo:
	./scripts/path-param-demo.sh

versioning-demo:
	./scripts/versioning-demo.sh

mtls-demo:
	./scripts/mtls-demo.sh

poc-up:
	kubectl apply -k deploy/overlays/poc

prod-up:
	kubectl apply -k deploy/overlays/prod

overlay-diff:
	kubectl diff -k deploy/overlays/prod || true

gateway-ingress:
	./scripts/gateway-ingress.sh

ingress-smoke:
	./scripts/ingress-smoke.sh

kind-forward:
	./scripts/kind-forward.sh

kind-status:
	kubectl -n $${NS:-pingoway} get gw,configrevision,deploy,pods

kind-down:
	kind delete cluster --name $${CLUSTER:-pingoway}

