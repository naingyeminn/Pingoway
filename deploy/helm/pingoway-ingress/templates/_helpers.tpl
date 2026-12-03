{{- define "pingoway-ingress.portalHost" -}}
{{- if .Values.global.portalHost -}}
{{ .Values.global.portalHost }}
{{- else -}}
portal.{{ .Values.global.domain }}
{{- end -}}
{{- end -}}

{{- define "pingoway-ingress.apiHost" -}}
{{- if .Values.global.apiHost -}}
{{ .Values.global.apiHost }}
{{- else -}}
api.{{ .Values.global.domain }}
{{- end -}}
{{- end -}}
