{{/* Chart helpers — naming and image resolution (digest-pinned per U10b). */}}

{{- define "marula.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "marula.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s" (default .Chart.Name .Values.nameOverride) | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "marula.labels" -}}
app.kubernetes.io/name: {{ include "marula.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- /* Bare-string third-party image slot. When nonMarulaDigestPinningEnforced
is on, the value must carry an @sha256:... digest itself or have a
companion imageDigest value — the final reference is tag@digest. */ -}}
{{- define "marula.pinnedImage" -}}
{{- $image := toString .image -}}
{{- $digest := .digest -}}
{{- if and .ctx.Values.nonMarulaDigestPinningEnforced (not (contains "@sha256:" $image)) (not $digest) -}}
{{- fail (printf "image %s has no digest (nonMarulaDigestPinningEnforced=true): set the companion imageDigest value" $image) -}}
{{- end -}}
{{- if $digest -}}
{{- $base := $image | splitList "@" | first -}}
{{- printf "%s@%s" $base $digest -}}
{{- else -}}
{{- $image -}}
{{- end -}}
{{- end -}}

{{- /* Container-level least privilege (p38-container-hardening): no
privilege escalation, all capabilities dropped, seccomp RuntimeDefault.
readOnlyRootFilesystem is opt-in per workload via `readOnly` since only
some components tolerate it.

`addCapabilities` is the narrow exception, for a container whose documented
entrypoint needs one capability (the postgres image chowns its data dir as
root before re-execing as postgres). Kubernetes evaluates `add` and `drop`
independently, so `drop: ["ALL"]` still applies and the container keeps
nothing but the named capabilities. */ -}}
{{- define "marula.containerSecurityContext" -}}
{{- $readOnly := default false .readOnly -}}
allowPrivilegeEscalation: false
capabilities:
  drop: ["ALL"]
{{- with .addCapabilities }}
  add: {{ . | toJson }}
{{- end }}
seccompProfile:
  type: RuntimeDefault
readOnlyRootFilesystem: {{ $readOnly }}
{{- end -}}

{{- /* One image reference per binary. Enforces digest pinning when
digestPinningEnforced is on — renders an invalid field (fails schema
validation / admission) rather than silently floating. */ -}}
{{- define "marula.image" -}}
{{- $img := .image -}}
{{- if and .ctx.Values.digestPinningEnforced (not $img.digest) -}}
{{- fail (printf "image %s has no digest set (digestPinningEnforced=true): set images.%s.digest from the release's published attestation" $img.repository .key) -}}
{{- end -}}
{{- $ref := printf "%s/%s:%s" .ctx.Values.images.registry $img.repository $img.tag -}}
{{- if $img.digest -}}
{{- printf "%s@%s" $ref $img.digest -}}
{{- else -}}
{{- $ref -}}
{{- end -}}
{{- end -}}

{{- /* In-chart Postgres URLs carry the ROLE NAME and the secret KEY, never the
password (Wave 56 lane p56-staging-handoff). Kubernetes expands $(VAR) in an
env value from a variable defined EARLIER in the same container's list, so each
consumer below declares POSTGRES_OWNER_PASSWORD / POSTGRES_APP_PASSWORD from the
Secret before this URL. One source of truth: the Secret. The values-file
passwords now feed ONLY the chart-generated Secret, so a profile can set
existingSecret and carry no credential at all — before this, an install with
existingSecret still rendered whichever default password sat in values.yaml. */ -}}
{{- define "marula.dbUrl" -}}
{{- if .Values.pooler.enabled -}}
{{- required "pooler.ownerUrl required when pooler.enabled=true" .Values.pooler.ownerUrl -}}
{{- else if .Values.postgresql.deploy -}}
postgres://{{ .Values.postgresql.ownerUser }}:$(POSTGRES_OWNER_PASSWORD)@{{ include "marula.fullname" . }}-postgres:5432/{{ .Values.postgresql.database }}{{ if .Values.tls.enabled }}?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt{{ end }}
{{- else -}}
{{- required "postgresql.externalUrl required when postgresql.deploy=false" (.Values.postgresql.externalUrl) -}}
{{- end -}}
{{- end -}}

{{- define "marula.dbAppUrl" -}}
{{- if .Values.pooler.enabled -}}
{{- required "pooler.appUrl required when pooler.enabled=true" .Values.pooler.appUrl -}}
{{- else if .Values.postgresql.deploy -}}
postgres://{{ .Values.postgresql.appUser }}:$(POSTGRES_APP_PASSWORD)@{{ include "marula.fullname" . }}-postgres:5432/{{ .Values.postgresql.database }}{{ if .Values.tls.enabled }}?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt{{ end }}
{{- else -}}
{{- required "postgresql.externalAppUrl required when postgresql.deploy=false" (.Values.postgresql.externalAppUrl) -}}
{{- end -}}
{{- end -}}

{{- /* Those two DIRECT. Lane P9: a LISTEN subscription cannot survive a
connection a transaction pooler hands to the next client, and the migration
job's DDL wants a session nobody else takes. Both take the direct URL when a
pooler is enabled and fall through to the normal one when it is not. */ -}}
{{- define "marula.directAppUrl" -}}
{{- if .Values.pooler.enabled -}}
{{- required "pooler.directAppUrl required when pooler.enabled=true" .Values.pooler.directAppUrl -}}
{{- else -}}
{{- include "marula.dbAppUrl" . -}}
{{- end -}}
{{- end -}}

{{- define "marula.directOwnerUrl" -}}
{{- if .Values.pooler.enabled -}}
{{- required "pooler.directOwnerUrl required when pooler.enabled=true" .Values.pooler.directOwnerUrl -}}
{{- else -}}
{{- include "marula.dbUrl" . -}}
{{- end -}}
{{- end -}}

{{- define "marula.redisUrl" -}}
{{- if .Values.redis.deploy -}}
{{- if .Values.tls.enabled -}}
rediss://{{ include "marula.fullname" . }}-redis:6380/0
{{- else -}}
redis://{{ include "marula.fullname" . }}-redis:6379/0
{{- end -}}
{{- else -}}
{{- required "redis.externalUrl required when redis.deploy=false" .Values.redis.externalUrl -}}
{{- end -}}
{{- end -}}

{{- /* Refuse an internal TLS configuration before any manifest renders. The
Secret lives outside the chart, so offline `helm template` cannot inspect its
keys; when the cluster is reachable, lookup checks them too. A missing name,
invalid DNS name, empty key mapping or missing cluster key all fail with the
value to fix. */ -}}
{{- define "marula.validateTls" -}}
{{- if .Values.tls.enabled -}}
{{- $name := trim (toString (default "" .Values.tls.secretName)) -}}
{{- if not $name -}}
{{- fail "tls.enabled=true requires tls.secretName naming an existing Kubernetes Secret that carries ca.crt, bundle.crt and the in-chart service leaves" -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$" $name) -}}
{{- fail (printf "tls.secretName %q is not a valid Kubernetes Secret name (lowercase DNS subdomain)" $name) -}}
{{- end -}}
{{- if not (trim (toString (default "" .Values.tls.revision))) -}}
{{- fail "tls.revision is required when tls.enabled=true: give the certificate material a revision so renewal can roll the workloads" -}}
{{- end -}}
{{- $keys := .Values.tls.secretKeys | default dict -}}
{{- range $field := (list "ca" "bundle" "postgresCert" "postgresKey" "redisCert" "redisKey") -}}
{{- if not (trim (toString (default "" (get $keys $field)))) -}}
{{- fail (printf "tls.secretKeys.%s is required when tls.enabled=true: name the key in Secret %s that carries this file" $field $name) -}}
{{- end -}}
{{- end -}}
{{- $smtpTlsMode := trim (toString (default "" .Values.email.smtpTlsMode)) -}}
{{- if and $smtpTlsMode (not (has $smtpTlsMode (list "none" "starttls" "implicit"))) -}}
{{- fail (printf "email.smtpTlsMode %q is not recognised (use none, starttls or implicit)" $smtpTlsMode) -}}
{{- end -}}
{{- if and (eq (trim (toString (default "smtp" .Values.email.transport))) "smtp") (not (has $smtpTlsMode (list "starttls" "implicit"))) -}}
{{- fail "tls.enabled=true sets MARULA_REQUIRE_TRANSPORT_TLS=1, so email.transport=smtp needs email.smtpTlsMode=starttls or implicit (and email.smtpTlsCa when the relay uses a private CA); set email.transport=none if email is not used" -}}
{{- end -}}
{{- $secret := lookup "v1" "Secret" .Release.Namespace $name -}}
{{- if $secret -}}
{{- $data := default dict $secret.data -}}
{{- $required := list $keys.ca $keys.bundle -}}
{{- if .Values.postgresql.deploy -}}
{{- $required = append $required $keys.postgresCert -}}
{{- $required = append $required $keys.postgresKey -}}
{{- end -}}
{{- if .Values.redis.deploy -}}
{{- $required = append $required $keys.redisCert -}}
{{- $required = append $required $keys.redisKey -}}
{{- end -}}
{{- range $key := (uniq $required) -}}
{{- if not (get $data $key) -}}
{{- fail (printf "Secret %s named by tls.secretName is missing required key %q (or it is empty)" $name $key) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- /* Public trust material only: ca.crt and bundle.crt are projected into
app pods and never the server private keys. */ -}}
{{- define "marula.tlsCaVolume" -}}
- name: tls-ca
  secret:
    secretName: {{ .Values.tls.secretName | quote }}
    defaultMode: 420
    items:
      - key: {{ .Values.tls.secretKeys.ca | quote }}
        path: ca.crt
      - key: {{ .Values.tls.secretKeys.bundle | quote }}
        path: bundle.crt
{{- end -}}

{{- define "marula.tlsCaVolumeMount" -}}
- name: tls-ca
  mountPath: /etc/marula/tls
  readOnly: true
{{- end -}}

{{- /* One HTTP probe (lane R5). `.spec` is the values block for that probe
(path + timings); `.port` is the container port derived from the component's
own bind address, so a probe can never point at a port the process does not
listen on. Omitted timings are left to the API server. */ -}}
{{- define "marula.probe" -}}
httpGet:
  path: {{ .spec.path | quote }}
  port: {{ .port }}
{{- with omit .spec "path" }}
{{ toYaml . | indent 0 }}
{{- end }}
{{- end -}}

{{- /* Container port from a bind address: "0.0.0.0:8080" -> 8080. */ -}}
{{- define "marula.portFromBind" -}}
{{- . | regexFind ":\\d+$" | trimPrefix ":" -}}
{{- end -}}
