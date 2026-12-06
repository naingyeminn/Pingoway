{{- define "pingoway-control-plane.image" -}}
{{- if kindIs "string" .Values.image -}}
{{- .Values.image -}}
{{- else -}}
{{- $registry := .Values.global.imageRegistry | default "ghcr.io/naingyeminn" -}}
{{- $tag := .Values.image.tag | default .Chart.AppVersion -}}
{{- if .Values.image.digest -}}
{{- printf "%s/%s@%s" $registry .Values.image.repository .Values.image.digest -}}
{{- else -}}
{{- printf "%s/%s:%s" $registry .Values.image.repository $tag -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "pingoway-control-plane.portalImage" -}}
{{- if kindIs "string" .Values.portal.image -}}
{{- .Values.portal.image -}}
{{- else -}}
{{- $registry := .Values.global.imageRegistry | default "ghcr.io/naingyeminn" -}}
{{- $tag := .Values.portal.image.tag | default .Chart.AppVersion -}}
{{- if .Values.portal.image.digest -}}
{{- printf "%s/%s@%s" $registry .Values.portal.image.repository .Values.portal.image.digest -}}
{{- else -}}
{{- printf "%s/%s:%s" $registry .Values.portal.image.repository $tag -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "pingoway-control-plane.portalHost" -}}
{{- if .Values.global.portalHost -}}
{{ .Values.global.portalHost }}
{{- else -}}
portal.{{ .Values.global.domain }}
{{- end -}}
{{- end -}}

{{- define "pingoway-control-plane.apiHost" -}}
{{- if .Values.global.apiHost -}}
{{ .Values.global.apiHost }}
{{- else -}}
api.{{ .Values.global.domain }}
{{- end -}}
{{- end -}}

{{- define "pingoway-control-plane.portalUrl" -}}
https://{{ include "pingoway-control-plane.portalHost" . }}
{{- end -}}

{{- define "pingoway-control-plane.apiUrl" -}}
https://{{ include "pingoway-control-plane.apiHost" . }}
{{- end -}}

{{- define "pingoway-control-plane.keycloakPublicUrl" -}}
{{ include "pingoway-control-plane.portalUrl" . }}{{ .Values.keycloak.publicBasePath }}
{{- end -}}

{{- define "pingoway-control-plane.keycloakInternalUrl" -}}
http://{{ .Values.keycloak.serviceName }}:{{ .Values.keycloak.servicePort }}{{ .Values.keycloak.publicBasePath }}
{{- end -}}

{{- define "pingoway-control-plane.controlPlaneName" -}}
{{ .Values.fullnameOverride | default (printf "%s-control-plane" .Release.Name) }}
{{- end -}}

{{- define "pingoway-control-plane.controlPlaneUpstream" -}}
{{- if .Values.serviceAlias.enabled -}}
http://{{ .Values.serviceAlias.name }}:8080
{{- else -}}
http://{{ include "pingoway-control-plane.controlPlaneName" . }}:8080
{{- end -}}
{{- end -}}

{{- define "pingoway-control-plane.portalName" -}}
{{ .Values.portal.fullnameOverride | default (printf "%s-portal" .Release.Name) }}
{{- end -}}

{{- define "pingoway-control-plane.controlPlaneLabels" -}}
app.kubernetes.io/name: pingoway-control-plane
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: control-plane
{{- end -}}

{{- define "pingoway-control-plane.controlPlaneSelectorLabels" -}}
app.kubernetes.io/name: pingoway-control-plane
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: control-plane
{{- end -}}

{{- define "pingoway-control-plane.portalLabels" -}}
app.kubernetes.io/name: pingoway-portal
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: portal
{{- end -}}

{{- define "pingoway-control-plane.portalSelectorLabels" -}}
app.kubernetes.io/name: pingoway-portal
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: portal
{{- end -}}

{{- define "pingoway-control-plane.demoAppName" -}}
{{ .Values.demoApp.fullnameOverride | default (printf "%s-demo-app" .Release.Name) }}
{{- end -}}

{{- define "pingoway-control-plane.demoAppLabels" -}}
app.kubernetes.io/name: pingoway-demo-app
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: demo-app
{{- end -}}

{{- define "pingoway-control-plane.demoAppSelectorLabels" -}}
app.kubernetes.io/name: pingoway-demo-app
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: demo-app
{{- end -}}
