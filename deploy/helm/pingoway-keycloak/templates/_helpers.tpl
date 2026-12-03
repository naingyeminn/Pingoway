{{- define "pingoway-keycloak.portalHost" -}}
{{- if .Values.global.portalHost -}}
{{ .Values.global.portalHost }}
{{- else -}}
portal.{{ .Values.global.domain }}
{{- end -}}
{{- end -}}

{{- define "pingoway-keycloak.portalUrl" -}}
https://{{ include "pingoway-keycloak.portalHost" . }}
{{- end -}}

{{- define "pingoway-keycloak.hostname" -}}
{{ include "pingoway-keycloak.portalUrl" . }}{{ .Values.httpRelativePath }}
{{- end -}}

{{- define "pingoway-keycloak.internalUrl" -}}
http://{{ .Values.serviceName }}:{{ .Values.servicePort }}{{ .Values.httpRelativePath }}
{{- end -}}

{{- define "pingoway-keycloak.name" -}}
{{ .Values.fullnameOverride | default "keycloak" }}
{{- end -}}

{{- define "pingoway-keycloak.labels" -}}
app.kubernetes.io/name: pingoway-keycloak
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/component: keycloak
{{- end -}}

{{- define "pingoway-keycloak.realmConfigMapName" -}}
{{ include "pingoway-keycloak.name" . }}-realm
{{- end -}}
