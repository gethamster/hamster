{{- define "tenant.labels" -}}
app.kubernetes.io/part-of: hamster-system
system.horde.sh/tenant: {{ required "tenantId is required" .Values.tenantId | quote }}
{{- end -}}
{{- define "tenant.validate" -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$" .Values.tenantId) }}{{ fail "invalid tenantId" }}{{ end -}}
{{- if not (hasPrefix "https://" .Values.publicOrigin) }}{{ fail "HTTPS publicOrigin is required" }}{{ end -}}
{{- range $name := list "studio" "agent" "nginx" }}
{{- if not (regexMatch "^[^@]+@sha256:[a-f0-9]{64}$" (index $.Values.images $name)) }}{{ fail (printf "%s image must be pinned by digest" $name) }}{{ end -}}
{{- end -}}
{{- if not (regexMatch "^[^@]+@sha256:[a-f0-9]{64}$" .Values.native.guestImage) }}{{ fail "guestImage must be pinned by digest" }}{{ end -}}
{{- if not (regexMatch "^source:[a-f0-9]{64}$" .Values.native.applicationRevision) }}{{ fail "verified native applicationRevision is required" }}{{ end -}}
{{- if not (regexMatch "^build:[a-f0-9]{32}$" .Values.native.deploymentId) }}{{ fail "verified native deploymentId is required" }}{{ end -}}
{{- if not (hasPrefix "https://" .Values.native.sandboxEndpoint) }}{{ fail "HTTPS native.sandboxEndpoint is required" }}{{ end -}}
{{- if not .Values.native.workloadTemplateVersion }}{{ fail "workloadTemplateVersion is required" }}{{ end -}}
{{- if or .Values.native.dockerGuestImage .Values.native.dockerWorkloadTemplate .Values.native.dockerWorkloadTemplateVersion }}
{{- if not (and .Values.native.dockerGuestImage .Values.native.dockerWorkloadTemplate .Values.native.dockerWorkloadTemplateVersion) }}{{ fail "Docker guest image, template and version must be supplied together" }}{{ end -}}
{{- if not (regexMatch "^[^@]+@sha256:[a-f0-9]{64}$" .Values.native.dockerGuestImage) }}{{ fail "dockerGuestImage must be pinned by digest" }}{{ end -}}
{{- if not (regexMatch "^[1-9][0-9]*$" (toString .Values.native.dockerWorkloadTemplateVersion)) }}{{ fail "dockerWorkloadTemplateVersion must be positive" }}{{ end -}}
{{- end -}}
{{- end -}}
