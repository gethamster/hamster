{{- define "clickstack.validate" -}}
{{- if .Values.enabled -}}
{{- range $name := list "envSecret" "configSecret" "mongoSecret" -}}
{{- $value := index $.Values $name -}}
{{- if not (and $value (regexMatch "^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$" $value)) -}}
{{- fail (printf "%s must name an existing Kubernetes Secret" $name) -}}
{{- end -}}
{{- end -}}
{{- range $name := list "appImage" "mongoImage" -}}
{{- if not (regexMatch "^[a-zA-Z0-9][a-zA-Z0-9._/:+-]*@sha256:[a-f0-9]{64}$" (index $.Values $name)) -}}
{{- fail (printf "%s must be pinned by a sha256 image digest" $name) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- end -}}
