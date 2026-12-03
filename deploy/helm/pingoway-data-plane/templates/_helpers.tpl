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
