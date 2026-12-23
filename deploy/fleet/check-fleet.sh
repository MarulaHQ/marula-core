#!/usr/bin/env bash
# Offline self-test for the fleet certificate reference.
#
# Proves, with python3 and the openssl CLI only and no cluster or network:
#   1. the SAN inventory matches crates/core-tls's SERVICES table, the contract
#      metadata, the step-ca template and the Kubernetes manifests;
#   2. the renderer produces the contract staging layout and Kubernetes Secret
#      keys with public roots first, internal roots after, exact SANs and
#      private 0600 keys, and rejects SAN drift and a reordered bundle;
#   3. a staged root/intermediate rollover carries both roots during the
#      overlap, verifies old and new leaves, then rejects old leaves after
#      commit retires the old root;
#   4. an encrypted issuer backup restores into a clean directory, re-issues
#      every leaf and renders the same contract shape, while a wrong
#      passphrase and a non-empty target are refused.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
FLEET="$ROOT/deploy/fleet"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/marula-fleet-check.XXXXXX")"
cleanup() {
  rm -rf "$WORK"
}
trap cleanup EXIT
chmod 700 "$WORK"

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

summary() {
  printf '  ok   %s\n' "$*"
}

file_mode() {
  python3 -c 'import os, stat, sys; print(oct(stat.S_IMODE(os.stat(sys.argv[1]).st_mode))[2:])' "$1"
}

for tool in python3 openssl; do
  command -v "$tool" >/dev/null 2>&1 || fail "missing required tool: $tool"
done
[ -x "$FLEET/render-tls-material.py" ] || fail "render-tls-material.py is not executable"
[ -x "$FLEET/backup-issuer.sh" ] || fail "backup-issuer.sh is not executable"
[ -x "$FLEET/restore-issuer.sh" ] || fail "restore-issuer.sh is not executable"

echo "== 1. contract, SAN inventory, step-ca template and Kubernetes manifests"
python3 - "$FLEET" "$ROOT" <<'PY'
import json
import re
import sys
from pathlib import Path

fleet = Path(sys.argv[1])
root = Path(sys.argv[2])
inventory = json.loads((fleet / "san-inventory.json").read_text())
contract = json.loads((fleet / "contract.json").read_text())
services = inventory["services"]

assert inventory["schemaVersion"] == 1
assert contract["schemaVersion"] == 1
assert contract["contract"] == "marula-internal-tls-v1"
assert contract["containerDir"] == "/etc/marula/tls"
layout = contract["layout"]
assert layout["rootCa"] == "ca.crt"
assert layout["rootKey"] == "ca.key"
assert layout["bundle"] == "bundle.crt"
assert layout["leafCert"] == "<service>.crt"
assert layout["leafKey"] == "<service>.key"
assert layout["stagingDir"] == "staging"
assert contract["bundle"]["order"] == ["public-roots", "internal-ca"]
assert contract["bundle"]["rolloverInternalOrder"] == ["new-root", "previous-root"]
assert contract["keyCustody"] == {
    "rootKeyInWorkload": False,
    "issuerKeyInWorkload": False,
    "rootKeyWritableByWorkload": False,
    "globalTenantCa": False,
}
fleet_life = contract["lifetimes"]["fleet"]
assert fleet_life["leafTtlHours"] == 24
assert fleet_life["renewBeforeHours"] == 8
assert fleet_life["onlineIntermediateValidityDays"] == 90
assert fleet_life["offlineRootValidityDays"] == 3650
assert fleet_life["rolloverOverlapHours"] == 168
assert contract["reload"]["smtp"] == "pending"

cert_rs = (root / "crates/core-tls/src/cert.rs").read_text()
match = re.search(r"pub const SERVICES: &\[ServiceIdentity\] = &\[(.*?)\n\];", cert_rs, re.S)
assert match, "could not find SERVICES in crates/core-tls/src/cert.rs"
rust = [
    (name, re.findall(r'"([^"]+)"', dns))
    for name, dns in re.findall(
        r'ServiceIdentity\s*\{\s*name:\s*"([^"]+)",\s*dns_names:\s*&\[(.*?)\],\s*\}',
        match.group(1),
        re.S,
    )
]
json_services = [(service["name"], service["dnsNames"]) for service in services]
assert json_services == rust, f"SAN inventory drift: {json_services} != {rust}"
for service in services:
    assert service["cert"] == f"{service['name']}.crt"
    assert service["key"] == f"{service['name']}.key"
    assert service["dnsNames"]

ca = json.loads((fleet / "step-ca/ca.template.json").read_text())
assert ca["root"] == "/etc/step-ca/certs/root.crt"
assert ca["crt"] == "/etc/step-ca/certs/intermediate.crt"
assert ca["key"] == "/etc/step-ca/secrets/intermediate.key"
assert ca["db"]["type"] == "badgerv2"
claims = ca["authority"]["claims"]
assert claims["maxTLSCertDuration"] == "24h"
assert claims["defaultTLSCertDuration"] == "24h"
provisioners = {item["name"]: item for item in ca["authority"]["provisioners"]}
assert provisioners["marula-leaf"]["type"] == "ACME"
assert provisioners["marula-leaf"]["claims"]["maxTLSCertDuration"] == "24h"
# The operator JWK provisioner is added by `step ca provisioner add`; the
# template must not ship a placeholder entry that lacks key material.
assert "fleet-ops" not in provisioners
assert "REPLACE_WITH" not in (fleet / "step-ca/ca.template.json").read_text()

certs = (fleet / "k8s/certificates.yaml").read_text()
issuer = (fleet / "k8s/issuer.yaml").read_text()
assert certs.count("kind: Certificate") == len(services)
assert "kind: ClusterIssuer" in issuer
assert "name: marula-fleet-step-ca" in issuer
assert "ca:" in issuer and "secretName: marula-fleet-intermediate-ca" in issuer
assert "http01" not in issuer and "acme:" not in issuer
assert "BEGIN PRIVATE KEY" not in certs and "BEGIN PRIVATE KEY" not in issuer
for service in services:
    name = service["name"]
    assert f"name: marula-leaf-{name}" in certs
    assert f"secretName: marula-leaf-{name}" in certs
    block = re.search(
        rf"kind: Certificate\s+metadata:\s+name: marula-leaf-{re.escape(name)}\b.*?(?=\n---|\Z)",
        certs,
        re.S,
    )
    assert block, f"no Certificate block for {name}"
    text = block.group(0)
    assert "duration: 24h" in text and "renewBefore: 8h" in text
    assert "name: marula-fleet-step-ca" in text
    for dns in service["dnsNames"]:
        assert re.search(rf"^\s+- {re.escape(dns)}$", text, re.M), f"{name} missing {dns}"

for rel in [
    "docs/site/explanation/certificate-lifecycle-contract.md",
    "docs/site/reference/fleet-certificate-issuance.md",
    "deploy/helm/README.md",
]:
    assert (root / rel).is_file(), f"missing linked public path {rel}"

print(f"  ok   contract, {len(services)} SAN entries, step-ca template and Kubernetes manifests")
PY

new_root() {
  local out="$1" cn="$2" days="$3"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$out.key" -out "$out.crt" -days "$days" -subj "/CN=$cn" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
  printf '1000\n' >"$out.srl"
  chmod 600 "$out.key"
  chmod 644 "$out.crt"
}

new_intermediate() {
  local out="$1" cn="$2" root="$3" days="$4"
  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$out.key" -out "$out.csr" -subj "/CN=$cn" >/dev/null 2>&1
  cat >"$out.ext" <<EXT
basicConstraints=critical,CA:TRUE,pathlen:0
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid:always
EXT
  openssl x509 -req -in "$out.csr" -CA "$root.crt" -CAkey "$root.key" \
    -CAserial "$root.srl" -out "$out.crt" -days "$days" -extfile "$out.ext" >/dev/null 2>&1
  printf '1000\n' >"$out.srl"
  chmod 600 "$out.key"
  chmod 644 "$out.crt"
  rm -f "$out.csr" "$out.ext"
}

issue_leaves() {
  local inv="$1" inter_cert="$2" inter_key="$3" serial="$4" raw="$5" chain="$6" days="$7"
  mkdir -p "$raw" "$chain"
  python3 - "$inv" >"$WORK/leaf-specs.tsv" <<'PY'
import json
import sys

for service in json.load(open(sys.argv[1]))["services"]:
    sans = ",".join("DNS:" + name for name in service["dnsNames"])
    print(f"{service['name']}\t{sans}")
PY
  while IFS=$'\t' read -r name sans; do
    [ -n "$name" ] || continue
    openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
      -keyout "$raw/$name.key" -out "$WORK/$name.csr" -subj "/CN=$name" >/dev/null 2>&1
    cat >"$WORK/$name.ext" <<EXT
subjectAltName=$sans
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
EXT
    openssl x509 -req -in "$WORK/$name.csr" -CA "$inter_cert" -CAkey "$inter_key" \
      -CAserial "$serial" -out "$raw/$name.crt" -days "$days" \
      -extfile "$WORK/$name.ext" >/dev/null 2>&1
    cat "$raw/$name.crt" "$inter_cert" >"$chain/$name.crt"
    cp "$raw/$name.key" "$chain/$name.key"
    chmod 600 "$raw/$name.key" "$chain/$name.key"
    chmod 644 "$raw/$name.crt" "$chain/$name.crt"
    rm -f "$WORK/$name.csr" "$WORK/$name.ext"
  done <"$WORK/leaf-specs.tsv"
}

PKI="$WORK/pki"
mkdir -p "$PKI/public" "$PKI/a" "$PKI/b"
new_root "$PKI/public/one" "Public Root One" 3650
new_root "$PKI/public/two" "Public Root Two" 3650
cat "$PKI/public/one.crt" "$PKI/public/two.crt" >"$PKI/public-roots.pem"
chmod 644 "$PKI/public-roots.pem"
new_root "$PKI/a/root" "Marula Fleet Root A" 3650
new_intermediate "$PKI/a/int" "Marula Fleet Intermediate A" "$PKI/a/root" 90
issue_leaves "$FLEET/san-inventory.json" "$PKI/a/int.crt" "$PKI/a/int.key" "$PKI/a/int.srl" "$WORK/raw-a" "$WORK/leaves-a" 1

echo "== 2. renderer: staging layout, bundle order, Secret shape and refusals"
python3 - "$FLEET/render-tls-material.py" <<'PY'
import ast
import sys

ast.parse(open(sys.argv[1], encoding="utf-8").read(), filename=sys.argv[1])
PY
"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --root "$PKI/a/root.crt" \
  --leaves-dir "$WORK/leaves-a" \
  --out "$WORK/staging-a" \
  --secret-out "$WORK/secret-a.yaml" \
  --secret-name marula-fleet-tls \
  --namespace marula >/dev/null
"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --check "$WORK/staging-a" >/dev/null

python3 - "$WORK/staging-a" "$WORK/secret-a.yaml" "$PKI/public-roots.pem" "$FLEET/san-inventory.json" <<'PY'
import base64
import json
import re
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

staging = Path(sys.argv[1])
secret_path = Path(sys.argv[2])
public_path = Path(sys.argv[3])
services = json.loads(Path(sys.argv[4]).read_text())["services"]
cert_re = re.compile(r"-----BEGIN CERTIFICATE-----\r?\n.*?-----END CERTIFICATE-----\r?\n?", re.S)


def blocks(path):
    return [m.group(0).strip() + "\n" for m in cert_re.finditer(path.read_text())]


def subject(block):
    with tempfile.NamedTemporaryFile("w", suffix=".pem") as handle:
        handle.write(block)
        handle.flush()
        out = subprocess.run(
            ["openssl", "x509", "-in", handle.name, "-noout", "-subject"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
    return out.strip()


assert not (staging / "ca.key").exists(), "staging must not hold ca.key"
expected_names = {"ca.crt", "bundle.crt"}
for service in services:
    expected_names.add(service["cert"])
    expected_names.add(service["key"])
for path in staging.iterdir():
    assert path.name in expected_names, f"unexpected file {path.name}"
for service in services:
    cert = staging / service["cert"]
    key = staging / service["key"]
    assert cert.is_file() and key.is_file(), f"missing {service['name']} material"
    assert oct(stat.S_IMODE(key.stat().st_mode))[2:] == "600", f"{key.name} must be 0600"
    assert oct(stat.S_IMODE(cert.stat().st_mode))[2:] == "644", f"{cert.name} must be 0644"
assert oct(stat.S_IMODE(staging.stat().st_mode))[2:] == "700"
assert [subject(block) for block in blocks(public_path)] == [
    "subject=CN=Public Root One",
    "subject=CN=Public Root Two",
]
assert [subject(block) for block in blocks(staging / "ca.crt")] == [
    "subject=CN=Marula Fleet Root A"
]
assert [subject(block) for block in blocks(staging / "bundle.crt")] == [
    "subject=CN=Public Root One",
    "subject=CN=Public Root Two",
    "subject=CN=Marula Fleet Root A",
]
assert oct(stat.S_IMODE(secret_path.stat().st_mode))[2:] == "600"
secret_text = secret_path.read_text()
assert "ca.key" not in secret_text
data_section = secret_text.split("\ndata:\n", 1)[1]
entries = dict(re.findall(r"^  ([A-Za-z0-9.-]+): ([A-Za-z0-9+/=]+)$", data_section, re.M))
expected_keys = {"ca.crt", "bundle.crt"}
for service in services:
    expected_keys.add(service["cert"])
    expected_keys.add(service["key"])
assert set(entries) == expected_keys, f"secret keys drift: {sorted(entries)}"
for name, encoded in entries.items():
    assert base64.b64decode(encoded) == (staging / name).read_bytes(), f"secret {name} differs"
print("  ok   staging layout, bundle order and Secret shape")
PY

cp -R "$WORK/leaves-a" "$WORK/leaves-bad"
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout "$WORK/leaves-bad/postgres.key" -out "$WORK/bad.csr" -subj "/CN=postgres" >/dev/null 2>&1
cat >"$WORK/bad.ext" <<'EXT'
subjectAltName=DNS:postgres
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
EXT
openssl x509 -req -in "$WORK/bad.csr" -CA "$PKI/a/int.crt" -CAkey "$PKI/a/int.key" \
  -CAserial "$PKI/a/int.srl" -out "$WORK/bad-postgres.crt" -days 1 \
  -extfile "$WORK/bad.ext" >/dev/null 2>&1
cat "$WORK/bad-postgres.crt" "$PKI/a/int.crt" >"$WORK/leaves-bad/postgres.crt"
chmod 600 "$WORK/leaves-bad/postgres.key"
chmod 644 "$WORK/leaves-bad/postgres.crt"
if "$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --root "$PKI/a/root.crt" \
  --leaves-dir "$WORK/leaves-bad" \
  --out "$WORK/staging-bad" >"$WORK/bad.out" 2>&1; then
  fail "a leaf with a missing SAN must be refused"
fi
grep -q "SAN drift" "$WORK/bad.out" || fail "SAN refusal did not name drift: $(cat "$WORK/bad.out")"
[ ! -e "$WORK/staging-bad" ] || fail "a refused render created its output directory"
cp -R "$WORK/staging-a" "$WORK/staging-tampered"
cat "$WORK/staging-a/ca.crt" "$PKI/public-roots.pem" >"$WORK/staging-tampered/bundle.crt"
if "$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --check "$WORK/staging-tampered" >"$WORK/tampered.out" 2>&1; then
  fail "a bundle with the internal CA first must be refused"
fi
grep -q "bundle.crt" "$WORK/tampered.out" || fail "bundle refusal did not name bundle.crt"
summary "renderer refuses SAN drift, a reordered bundle and leaves no partial output"

echo "== 3. staged root and intermediate rollover with dual-trust overlap"
new_root "$PKI/b/root" "Marula Fleet Root B" 3650
new_intermediate "$PKI/b/int" "Marula Fleet Intermediate B" "$PKI/b/root" 90
issue_leaves "$FLEET/san-inventory.json" "$PKI/b/int.crt" "$PKI/b/int.key" "$PKI/b/int.srl" "$WORK/raw-b" "$WORK/leaves-b" 1
"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --root "$PKI/b/root.crt" \
  --previous-root "$PKI/a/root.crt" \
  --leaves-dir "$WORK/leaves-b" \
  --out "$WORK/staging-dual" \
  --secret-out "$WORK/secret-dual.yaml" \
  --secret-name marula-fleet-tls \
  --namespace marula >/dev/null
"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --check "$WORK/staging-dual" >/dev/null
python3 - "$WORK/staging-dual/ca.crt" "$WORK/staging-dual/bundle.crt" <<'PY'
import re
import subprocess
import sys
import tempfile
from pathlib import Path

cert_re = re.compile(r"-----BEGIN CERTIFICATE-----\r?\n.*?-----END CERTIFICATE-----\r?\n?", re.S)


def subjects(path):
    out = []
    for match in cert_re.finditer(Path(path).read_text()):
        with tempfile.NamedTemporaryFile("w", suffix=".pem") as handle:
            handle.write(match.group(0))
            handle.flush()
            text = subprocess.run(
                ["openssl", "x509", "-in", handle.name, "-noout", "-subject"],
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip()
        out.append(text)
    return out


assert subjects(sys.argv[1]) == [
    "subject=CN=Marula Fleet Root B",
    "subject=CN=Marula Fleet Root A",
]
assert subjects(sys.argv[2]) == [
    "subject=CN=Public Root One",
    "subject=CN=Public Root Two",
    "subject=CN=Marula Fleet Root B",
    "subject=CN=Marula Fleet Root A",
]
PY
openssl verify -CAfile "$WORK/staging-dual/ca.crt" -untrusted "$PKI/a/int.crt" \
  "$WORK/raw-a/postgres.crt" >/dev/null
openssl verify -CAfile "$WORK/staging-dual/ca.crt" -untrusted "$PKI/b/int.crt" \
  "$WORK/raw-b/postgres.crt" >/dev/null
summary "dual-trust bundle carries the new root then the old root and verifies old and new leaves"

"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --root "$PKI/b/root.crt" \
  --leaves-dir "$WORK/leaves-b" \
  --out "$WORK/staging-commit" \
  --secret-out "$WORK/secret-commit.yaml" \
  --secret-name marula-fleet-tls \
  --namespace marula >/dev/null
"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --check "$WORK/staging-commit" >/dev/null
openssl verify -CAfile "$WORK/staging-commit/ca.crt" -untrusted "$PKI/b/int.crt" \
  "$WORK/raw-b/postgres.crt" >/dev/null
if openssl verify -CAfile "$WORK/staging-commit/ca.crt" -untrusted "$PKI/a/int.crt" \
  "$WORK/raw-a/postgres.crt" >/dev/null 2>&1; then
  fail "old-root leaf still verifies after commit retired the old root"
fi
python3 - "$WORK/staging-commit/ca.crt" "$WORK/staging-commit/bundle.crt" <<'PY'
import re
import subprocess
import sys
import tempfile
from pathlib import Path

cert_re = re.compile(r"-----BEGIN CERTIFICATE-----\r?\n.*?-----END CERTIFICATE-----\r?\n?", re.S)


def subjects(path):
    out = []
    for match in cert_re.finditer(Path(path).read_text()):
        with tempfile.NamedTemporaryFile("w", suffix=".pem") as handle:
            handle.write(match.group(0))
            handle.flush()
            text = subprocess.run(
                ["openssl", "x509", "-in", handle.name, "-noout", "-subject"],
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip()
        out.append(text)
    return out


assert subjects(sys.argv[1]) == ["subject=CN=Marula Fleet Root B"]
assert subjects(sys.argv[2]) == [
    "subject=CN=Public Root One",
    "subject=CN=Public Root Two",
    "subject=CN=Marula Fleet Root B",
]
PY
summary "commit retires the old root and rejects leaves issued under it"

echo "== 4. issuer backup, disaster restore and re-issuance"
ISSUER_LIVE="$WORK/issuer-live"
mkdir -p "$ISSUER_LIVE/config" "$ISSUER_LIVE/certs" "$ISSUER_LIVE/secrets"
chmod 700 "$ISSUER_LIVE" "$ISSUER_LIVE/secrets"
cp "$PKI/a/root.crt" "$ISSUER_LIVE/certs/root.crt"
cp "$PKI/a/int.crt" "$ISSUER_LIVE/certs/intermediate.crt"
cp "$PKI/a/int.key" "$ISSUER_LIVE/secrets/intermediate.key"
cp "$FLEET/step-ca/ca.template.json" "$ISSUER_LIVE/config/ca.json"
chmod 644 "$ISSUER_LIVE/certs/root.crt" "$ISSUER_LIVE/certs/intermediate.crt" "$ISSUER_LIVE/config/ca.json"
chmod 600 "$ISSUER_LIVE/secrets/intermediate.key"
export MARULA_FLEET_BACKUP_PASSPHRASE="fleet drill passphrase not for production"
"$FLEET/backup-issuer.sh" --issuer-dir "$ISSUER_LIVE" --out "$WORK/issuer-backup.enc" >/dev/null
[ "$(file_mode "$WORK/issuer-backup.enc")" = "600" ] || fail "issuer backup must be mode 0600"
if grep -aq "BEGIN PRIVATE KEY" "$WORK/issuer-backup.enc"; then
  fail "issuer backup must not contain a plaintext private key"
fi
if "$FLEET/backup-issuer.sh" --issuer-dir "$ISSUER_LIVE" --out "$WORK/issuer-backup.enc" >/dev/null 2>&1; then
  fail "backup must refuse to overwrite an existing archive"
fi
rm -rf "$ISSUER_LIVE"

if MARULA_FLEET_BACKUP_PASSPHRASE="wrong passphrase" \
  "$FLEET/restore-issuer.sh" --input "$WORK/issuer-backup.enc" \
  --issuer-dir "$WORK/issuer-restored-bad" >"$WORK/wrong.out" 2>&1; then
  fail "restore must refuse a wrong passphrase"
fi
[ ! -e "$WORK/issuer-restored-bad" ] || fail "a refused restore created its target directory"
grep -q "cannot decrypt" "$WORK/wrong.out" || fail "wrong-passphrase refusal was unclear"

"$FLEET/restore-issuer.sh" --input "$WORK/issuer-backup.enc" \
  --issuer-dir "$WORK/issuer-restored" >/dev/null
for file in config/ca.json certs/root.crt certs/intermediate.crt secrets/intermediate.key; do
  [ -f "$WORK/issuer-restored/$file" ] || fail "restore did not write $file"
done
[ "$(file_mode "$WORK/issuer-restored/secrets/intermediate.key")" = "600" ] ||
  fail "restored intermediate.key must be mode 0600"
cmp -s "$PKI/a/root.crt" "$WORK/issuer-restored/certs/root.crt" || fail "restored root.crt differs"
cmp -s "$PKI/a/int.crt" "$WORK/issuer-restored/certs/intermediate.crt" || fail "restored intermediate.crt differs"
cmp -s "$PKI/a/int.key" "$WORK/issuer-restored/secrets/intermediate.key" || fail "restored intermediate.key differs"
cmp -s "$FLEET/step-ca/ca.template.json" "$WORK/issuer-restored/config/ca.json" || fail "restored ca.json differs"
openssl verify -CAfile "$WORK/issuer-restored/certs/root.crt" \
  "$WORK/issuer-restored/certs/intermediate.crt" >/dev/null
if "$FLEET/restore-issuer.sh" --input "$WORK/issuer-backup.enc" \
  --issuer-dir "$WORK/issuer-restored" >/dev/null 2>&1; then
  fail "restore must refuse a non-empty target"
fi
summary "encrypted backup restores into a clean directory; wrong passphrase and non-empty target refused"

echo "== 4b. encrypted intermediate key is validated with its passphrase and preserved"
ISSUER_ENC="$WORK/issuer-live-enc"
mkdir -p "$ISSUER_ENC/config" "$ISSUER_ENC/certs" "$ISSUER_ENC/secrets"
chmod 700 "$ISSUER_ENC" "$ISSUER_ENC/secrets"
cp "$PKI/a/root.crt" "$ISSUER_ENC/certs/root.crt"
cp "$PKI/a/int.crt" "$ISSUER_ENC/certs/intermediate.crt"
cp "$FLEET/step-ca/ca.template.json" "$ISSUER_ENC/config/ca.json"
openssl pkey -in "$PKI/a/int.key" -aes-256-cbc \
  -passout pass:fleet-intermediate-pass -out "$ISSUER_ENC/secrets/intermediate.key" >/dev/null 2>&1
chmod 644 "$ISSUER_ENC/certs/root.crt" "$ISSUER_ENC/certs/intermediate.crt" "$ISSUER_ENC/config/ca.json"
chmod 600 "$ISSUER_ENC/secrets/intermediate.key"
if "$FLEET/backup-issuer.sh" --issuer-dir "$ISSUER_ENC" \
  --out "$WORK/enc-backup.enc" >/dev/null 2>&1; then
  fail "backup must refuse an encrypted intermediate key without its passphrase"
fi
if MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE=wrong-pass \
  "$FLEET/backup-issuer.sh" --issuer-dir "$ISSUER_ENC" \
  --out "$WORK/enc-backup.enc" >/dev/null 2>&1; then
  fail "backup must refuse the wrong intermediate key passphrase"
fi
MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE=fleet-intermediate-pass \
  "$FLEET/backup-issuer.sh" --issuer-dir "$ISSUER_ENC" \
  --out "$WORK/enc-backup.enc" >/dev/null
if MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE=wrong-pass \
  "$FLEET/restore-issuer.sh" --input "$WORK/enc-backup.enc" \
  --issuer-dir "$WORK/issuer-restored-enc-bad" >/dev/null 2>&1; then
  fail "restore must refuse an encrypted key with the wrong passphrase"
fi
[ ! -e "$WORK/issuer-restored-enc-bad" ] ||
  fail "a refused encrypted-key restore created its target directory"
MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE=fleet-intermediate-pass \
  "$FLEET/restore-issuer.sh" --input "$WORK/enc-backup.enc" \
  --issuer-dir "$WORK/issuer-restored-enc" >/dev/null
cmp -s "$ISSUER_ENC/secrets/intermediate.key" \
  "$WORK/issuer-restored-enc/secrets/intermediate.key" ||
  fail "restore changed the encrypted intermediate key bytes"
[ "$(file_mode "$WORK/issuer-restored-enc/secrets/intermediate.key")" = "600" ] ||
  fail "restored encrypted intermediate.key must be mode 0600"
summary "encrypted intermediate key validates with its passphrase and keeps encrypted bytes"

printf '2000\n' >"$WORK/restored.srl"
issue_leaves "$FLEET/san-inventory.json" \
  "$WORK/issuer-restored/certs/intermediate.crt" \
  "$WORK/issuer-restored/secrets/intermediate.key" \
  "$WORK/restored.srl" "$WORK/raw-dr" "$WORK/leaves-dr" 1
"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --root "$WORK/issuer-restored/certs/root.crt" \
  --leaves-dir "$WORK/leaves-dr" \
  --out "$WORK/staging-dr" \
  --secret-out "$WORK/secret-dr.yaml" \
  --secret-name marula-fleet-tls \
  --namespace marula >/dev/null
"$FLEET/render-tls-material.py" \
  --inventory "$FLEET/san-inventory.json" \
  --public-roots "$PKI/public-roots.pem" \
  --check "$WORK/staging-dr" >/dev/null
python3 - "$WORK/staging-a" "$WORK/staging-dr" "$WORK/secret-a.yaml" "$WORK/secret-dr.yaml" <<'PY'
import re
import sys
from pathlib import Path

base = Path(sys.argv[1])
restored = Path(sys.argv[2])
assert {path.name for path in base.iterdir()} == {path.name for path in restored.iterdir()}
assert (base / "ca.crt").read_bytes() == (restored / "ca.crt").read_bytes()
assert (base / "bundle.crt").read_bytes() == (restored / "bundle.crt").read_bytes()
secret_re = re.compile(r"^  ([A-Za-z0-9.-]+): [A-Za-z0-9+/=]+$", re.M)
base_keys = secret_re.findall(Path(sys.argv[3]).read_text().split("\ndata:\n", 1)[1])
restored_keys = secret_re.findall(Path(sys.argv[4]).read_text().split("\ndata:\n", 1)[1])
assert base_keys == restored_keys
PY
summary "re-issuance after restore produces the same leaf and bundle contract shape"

echo "fleet reference check: ok"
