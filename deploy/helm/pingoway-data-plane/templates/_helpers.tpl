{{- define "pingoway-data-plane.image" -}}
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

{{- define "pingoway-data-plane.controlPlaneAddress" -}}
{{- if .Values.controlPlane.address -}}
{{ .Values.controlPlane.address }}
{{- else if .Values.tls.enabled -}}
https://control-plane:50051
{{- else -}}
http://control-plane:50051
{{- end -}}
{{- end -}}

{{- define "pingoway-data-plane.name" -}}
{{ .Values.fullnameOverride | default (printf "%s-data-plane" .Release.Name) }}
{{- end -}}

{{- define "pingoway-data-plane.labels" -}}
app.kubernetes.io/name: pingoway-data-plane
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: data-plane
gateway.pingoway.dev/gateway: {{ .Values.gateway | quote }}
{{- end -}}

{{- define "pingoway-data-plane.selectorLabels" -}}
app.kubernetes.io/name: pingoway-data-plane
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: data-plane
{{- end -}}
