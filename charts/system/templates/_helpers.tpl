{{- define "system.labels" -}}
app.kubernetes.io/part-of: hamster-system
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}
