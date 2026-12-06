# syntax=docker/dockerfile:1.7
# Build the SPA, then serve it with nginx which also proxies /v1 to the
# control-plane service.
#
#   docker build -f portal/Dockerfile --build-arg VITE_NAMESPACE=pingoway -t ghcr.io/naingyeminn/pingoway-portal:1.0.4 portal/
FROM node:26-alpine AS build
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY . .
ARG VITE_API_BASE=""
ARG VITE_NAMESPACE="pingoway"
ARG VITE_TITLE="Pingoway"
ENV VITE_API_BASE=$VITE_API_BASE
ENV VITE_NAMESPACE=$VITE_NAMESPACE
ENV VITE_TITLE=$VITE_TITLE
RUN npm run build

# Unprivileged nginx runs as uid 101 and listens on 8080. Pin both the
# supported Alpine 3.24 tag and its manifest digest for reproducible builds.
FROM nginxinc/nginx-unprivileged:1.31-alpine3.24@sha256:b5047b9b76845eac124358373c6852377c52e4b05834a47647e955dd91cb8f1e
# The published tag predates the current Alpine 3.24 package set; apply the
# available security updates for that supported release at build time.
USER root
RUN apk upgrade --no-cache
USER 101
# The nginx entrypoint expands this template into
# /etc/nginx/conf.d/default.conf before starting the server.
ENV CONTROL_PLANE_UPSTREAM=http://control-plane:8080
COPY default.conf.template /etc/nginx/templates/default.conf.template
COPY --from=build /app/dist /usr/share/nginx/html
EXPOSE 8080
