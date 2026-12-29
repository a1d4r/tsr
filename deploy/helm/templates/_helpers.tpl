{{- define "tsr.selectorLabels" -}}
app.kubernetes.io/name: tsr
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "tsr.labels" -}}
{{ include "tsr.selectorLabels" . }}
app.kubernetes.io/version: {{ .Values.image.tag | default .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}
