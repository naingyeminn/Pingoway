# syntax=docker/dockerfile:1.7
# Build the SPA, then serve it with nginx which also proxies /v1 to the
# control-plane service.
#
#   docker build -f portal/Dockerfile --build-arg VITE_NAMESPACE=pingoway -t pingoway/portal:0.1.0 portal/
FROM node:22-alpine AS build
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY . .
ARG VITE_API_BASE=""
ARG VITE_NAMESPACE="pingoway"
ENV VITE_API_BASE=$VITE_API_BASE
ENV VITE_NAMESPACE=$VITE_NAMESPACE
RUN npm run build

# Unprivileged nginx runs as uid 101 and listens on 8080.
FROM nginxinc/nginx-unprivileged:1.27-alpine
# The nginx entrypoint expands this template into
# /etc/nginx/conf.d/default.conf before starting the server.
ENV CONTROL_PLANE_UPSTREAM=http://control-plane:8080
COPY default.conf.template /etc/nginx/templates/default.conf.template
COPY --from=build /app/dist /usr/share/nginx/html
EXPOSE 8080
