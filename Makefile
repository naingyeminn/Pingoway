.PHONY: fmt check test build portal crds run-control run-data \
	verify verify-fast verify-portal verify-manifests verify-audit \
	kind-up kind-forward kind-down kind-status metallb oidc-demo keycloak-demo keycloak-config keycloak-prod bff-demo consumer-demo oauth-demo gateway-ingress ingress-smoke subscription-demo consumer-self-service-demo revision-limit-demo openapi-demo mtls-demo path-param-demo versioning-demo \
	helm-crds helm-deps helm-lint helm-template helm-install \
	poc-up prod-up overlay-diff

verify:
	./scripts/verify.sh

verify-fast:
	./scripts/verify.sh fast

verify-portal:
	./scripts/verify.sh portal

verify-manifests:
	./scripts/verify.sh manifests

verify-audit:
	./scripts/verify.sh audit

fmt:
	cargo fmt --all

check:
	cargo check --workspace --all-targets --locked

test:
	cargo test --workspace --locked

build:
	cargo build --workspace --release --locked

portal:
	cd portal && npm ci && npm run build

crds:
	kubectl apply -f deploy/crds/

helm-crds:
	cp deploy/crds/*.yaml deploy/helm/pingoway-control-plane/crds/
	cp deploy/crds/*.yaml deploy/helm/pingoway-stack/crds/

helm-deps:
	helm dependency update deploy/helm/pingoway-operators
	helm dependency update deploy/helm/pingoway-stack

helm-lint:
	for chart in control-plane data-plane keycloak ingress operators stack; do \
		helm lint deploy/helm/pingoway-$$chart; \
	done

helm-template:
	helm template pingoway-operators deploy/helm/pingoway-operators \
		-n pingoway-operators >/dev/null
	helm template pingoway deploy/helm/pingoway-stack -n pingoway \
		-f deploy/helm/pingoway-stack/values-kind.yaml >/dev/null

helm-install:
	./scripts/install-helm-stack.sh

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

