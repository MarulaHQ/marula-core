#!/usr/bin/env python3
"""Render the shared internal TLS material contract.

Reads the SAN inventory, the public trust roots, the active (and optional
previous) internal root certificate, and one leaf certificate/key pair per
inventory service. Writes the contract staging directory and, when asked, a
Kubernetes Secret whose keys are the contract file names. It never reads or
writes a CA private key and never prints private key material.

--check validates an existing staging directory against the same contract:
bundle order, exact SAN sets, key/cert pairing, chain verification and file
modes. It uses python3 and the openssl CLI only; it opens no socket.
"""

from __future__ import annotations

import argparse
import base64
import os
import re
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

CERT_RE = re.compile(r"-----BEGIN CERTIFICATE-----\r?\n.*?-----END CERTIFICATE-----\r?\n?", re.S)
PRIVATE_RE = re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----")
LABEL_RE = re.compile(r"^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?$")
NAME_RE = re.compile(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$")


class RenderError(Exception):
    pass


def die(message: str) -> None:
    raise RenderError(message)


def run_openssl(args: list[str], *, stdin: str | None = None) -> str:
    result = subprocess.run(
        ["openssl", *args],
        input=stdin,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip().splitlines()
        tail = detail[-1] if detail else "openssl failed"
        die(f"openssl {args[0]} failed: {tail}")
    return result.stdout


def read_text(path: Path, label: str) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except OSError as error:
        die(f"cannot read {label} at {path}: {error.strerror or error}")


def read_bytes(path: Path, label: str) -> bytes:
    try:
        return path.read_bytes()
    except OSError as error:
        die(f"cannot read {label} at {path}: {error.strerror or error}")


def cert_blocks(text: str, label: str) -> list[str]:
    if PRIVATE_RE.search(text):
        die(f"{label} contains a private key where only certificates belong")
    blocks = [match.group(0).strip() + "\n" for match in CERT_RE.finditer(text)]
    if not blocks:
        die(f"{label} holds no CERTIFICATE block")
    return blocks


def normalised(blocks: list[str]) -> list[str]:
    return ["\n".join(line.strip() for line in block.strip().splitlines()) for block in blocks]


def load_inventory(path: Path) -> list[dict]:
    import json

    try:
        raw = json.loads(read_text(path, "SAN inventory"))
    except json.JSONDecodeError as error:
        die(f"invalid JSON in {path}: {error}")
    services = raw.get("services")
    if raw.get("schemaVersion") != 1 or not isinstance(services, list) or not services:
        die(f"{path} must carry schemaVersion 1 and a non-empty services list")
    seen: set[str] = set()
    out: list[dict] = []
    for entry in services:
        if not isinstance(entry, dict):
            die(f"{path} has a service entry that is not an object")
        name = entry.get("name")
        cert = entry.get("cert")
        key = entry.get("key")
        dns = entry.get("dnsNames")
        if not isinstance(name, str) or not NAME_RE.match(name):
            die(f"{path} has an invalid service name: {name!r}")
        if name in seen:
            die(f"{path} lists service {name} twice")
        seen.add(name)
        if cert != f"{name}.crt" or key != f"{name}.key":
            die(f"{path}: service {name} must use {name}.crt and {name}.key")
        if not isinstance(dns, list) or not dns:
            die(f"{path}: service {name} needs a non-empty dnsNames list")
        if len(set(dns)) != len(dns):
            die(f"{path}: service {name} lists a duplicate DNS name")
        for item in dns:
            if not isinstance(item, str) or not LABEL_RE.match(item):
                die(f"{path}: service {name} has an invalid DNS name: {item!r}")
        out.append({"name": name, "cert": cert, "key": key, "dnsNames": dns})
    return out


def openssl_with_file(content: str, args: list[str]) -> str:
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", suffix=".pem", delete=True) as handle:
        handle.write(content)
        handle.flush()
        return run_openssl([*args, "-in", handle.name])


def cert_sans(cert_pem: str, label: str) -> list[str]:
    output = openssl_with_file(cert_pem, ["x509", "-noout", "-ext", "subjectAltName"])
    if "IP Address:" in output or "email:" in output or "URI:" in output:
        die(f"{label} carries a non-DNS subjectAltName; the inventory contract is DNS names only")
    return re.findall(r"DNS:([^,\s]+)", output)


def cert_pubkey(cert_pem: str) -> str:
    return openssl_with_file(cert_pem, ["x509", "-noout", "-pubkey"]).strip()


def key_pubkey(key_pem: str) -> str:
    return openssl_with_file(key_pem, ["pkey", "-pubout"]).strip()


def verify_chain(leaf_pem: str, intermediates: list[str], ca_pem: str, label: str) -> None:
    with tempfile.TemporaryDirectory(prefix="marula-tls-verify-") as tmp:
        tmp_path = Path(tmp)
        ca_path = tmp_path / "ca.crt"
        leaf_path = tmp_path / "leaf.crt"
        ca_path.write_text(ca_pem, encoding="utf-8")
        leaf_path.write_text(leaf_pem, encoding="utf-8")
        command = ["openssl", "verify", "-CAfile", str(ca_path)]
        if intermediates:
            inter_path = tmp_path / "intermediates.crt"
            inter_path.write_text("".join(intermediates), encoding="utf-8")
            command += ["-untrusted", str(inter_path)]
        command.append(str(leaf_path))
        result = subprocess.run(command, capture_output=True, text=True)
        if result.returncode != 0:
            detail = (result.stderr or result.stdout).strip().splitlines()
            tail = detail[-1] if detail else "certificate verify failed"
            die(f"{label} does not verify against ca.crt: {tail}")


def validate_leaf_pair(
    cert_text: str,
    key_text: str,
    expected_sans: list[str],
    ca_pem: str,
    label: str,
) -> tuple[list[str], str]:
    if not PRIVATE_RE.search(key_text):
        die(f"{label} key holds no private key PEM block")
    chain = cert_blocks(cert_text, f"{label} certificate")
    leaf = chain[0]
    actual = cert_sans(leaf, label)
    missing = sorted(set(expected_sans) - set(actual))
    extra = sorted(set(actual) - set(expected_sans))
    if missing or extra:
        parts = []
        if missing:
            parts.append("missing " + ", ".join(missing))
        if extra:
            parts.append("extra " + ", ".join(extra))
        die(f"{label} SAN drift against the inventory: {'; '.join(parts)}")
    if cert_pubkey(leaf) != key_pubkey(key_text):
        die(f"{label} private key does not match its leaf certificate")
    verify_chain(leaf, chain[1:], ca_pem, label)
    return chain, key_text


def key_permissions_ok(path: Path) -> bool:
    mode = stat.S_IMODE(path.stat().st_mode)
    return mode & 0o077 == 0


def write_file(path: Path, data: bytes, mode: int) -> None:
    """Create or replace path atomically with its final mode from creation.

    A new temp file is created in the destination directory with private
    permissions before any bytes are written, then chmodded to the requested
    mode and renamed over the destination. This closes the window where a
    world-readable Secret file could be copied by another local user.
    """
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_name, mode)
        os.replace(tmp_name, path)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except FileNotFoundError:
            pass
        raise


def build_material(args: argparse.Namespace, services: list[dict]) -> None:
    public_text = read_text(Path(args.public_roots), "public roots")
    public_roots = cert_blocks(public_text, "public roots")

    root_path = Path(args.root)
    root_blocks = cert_blocks(read_text(root_path, "root certificate"), "root certificate")
    internal_blocks = list(root_blocks)
    if args.previous_root:
        previous_blocks = cert_blocks(
            read_text(Path(args.previous_root), "previous root certificate"),
            "previous root certificate",
        )
        internal_blocks += previous_blocks
    ca_pem = "".join(internal_blocks)
    bundle_pem = "".join(public_roots) + ca_pem

    leaves_dir = Path(args.leaves_dir)
    validated: dict[str, tuple[bytes, bytes]] = {}
    for service in services:
        name = service["name"]
        cert_path = leaves_dir / service["cert"]
        key_path = leaves_dir / service["key"]
        cert_text = read_text(cert_path, f"{name} certificate")
        key_text = read_text(key_path, f"{name} private key")
        chain, key = validate_leaf_pair(
            cert_text,
            key_text,
            service["dnsNames"],
            ca_pem,
            f"service {name}",
        )
        validated[name] = ("".join(chain).encode("utf-8"), key.encode("utf-8"))

    out_dir = Path(args.out)
    if out_dir.exists() and not out_dir.is_dir():
        die(f"output path {out_dir} exists and is not a directory")
    if out_dir.exists() and any(out_dir.iterdir()):
        die(f"output directory {out_dir} already has files; use a fresh directory")
    out_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    os.chmod(out_dir, 0o700)
    write_file(out_dir / "ca.crt", ca_pem.encode("utf-8"), 0o644)
    write_file(out_dir / "bundle.crt", bundle_pem.encode("utf-8"), 0o644)
    for service in services:
        name = service["name"]
        cert_bytes, key_bytes = validated[name]
        write_file(out_dir / service["cert"], cert_bytes, 0o644)
        write_file(out_dir / service["key"], key_bytes, 0o600)

    if args.secret_out:
        secret_path = Path(args.secret_out)
        if not NAME_RE.match(args.secret_name) or not NAME_RE.match(args.namespace):
            die("--secret-name and --namespace must be DNS labels")
        entries: list[tuple[str, bytes]] = [
            ("ca.crt", ca_pem.encode("utf-8")),
            ("bundle.crt", bundle_pem.encode("utf-8")),
        ]
        for service in services:
            name = service["name"]
            cert_bytes, key_bytes = validated[name]
            entries.append((service["cert"], cert_bytes))
            entries.append((service["key"], key_bytes))
        lines = [
            "# Generated by deploy/fleet/render-tls-material.py.",
            "# Contains private keys in base64: do not commit this file.",
            "apiVersion: v1",
            "kind: Secret",
            "metadata:",
            f"  name: {args.secret_name}",
            f"  namespace: {args.namespace}",
            "  labels:",
            '    marula.dev/tls-contract: "v1"',
            "type: Opaque",
            "data:",
        ]
        for key, value in entries:
            encoded = base64.b64encode(value).decode("ascii")
            lines.append(f"  {key}: {encoded}")
        secret_path.parent.mkdir(parents=True, exist_ok=True)
        write_file(secret_path, ("\n".join(lines) + "\n").encode("utf-8"), 0o600)
    print(
        f"rendered {len(services)} service leaves, {len(public_roots)} public root(s) "
        f"and {len(internal_blocks)} internal root(s) into {out_dir}"
    )


def check_material(args: argparse.Namespace, services: list[dict]) -> None:
    directory = Path(args.check)
    if not directory.is_dir():
        die(f"check directory {directory} does not exist")
    if (directory / "ca.key").exists():
        die(f"{directory} contains ca.key; staged material must never carry the CA private key")

    public_roots = cert_blocks(read_text(Path(args.public_roots), "public roots"), "public roots")
    ca_pem = read_text(directory / "ca.crt", "ca.crt")
    ca_blocks = cert_blocks(ca_pem, "ca.crt")
    bundle_pem = read_text(directory / "bundle.crt", "bundle.crt")
    bundle_blocks = cert_blocks(bundle_pem, "bundle.crt")
    if normalised(bundle_blocks) != normalised(public_roots + ca_blocks):
        die("bundle.crt is not the public roots first followed by ca.crt")

    expected_certs = {"ca.crt", "bundle.crt"} | {service["cert"] for service in services}
    expected_keys = {service["key"] for service in services}
    for entry in directory.iterdir():
        if entry.suffix == ".crt" and entry.name not in expected_certs:
            die(f"unexpected certificate in {directory}: {entry.name}")
        if entry.suffix == ".key" and entry.name not in expected_keys:
            die(f"unexpected private key in {directory}: {entry.name}")

    for service in services:
        name = service["name"]
        cert_path = directory / service["cert"]
        key_path = directory / service["key"]
        if not cert_path.is_file() or not key_path.is_file():
            die(f"service {name} is missing {service['cert']} or {service['key']}")
        if not key_permissions_ok(key_path):
            die(f"service {name} key {key_path.name} is readable by group or others")
        cert_text = read_text(cert_path, f"{name} certificate")
        key_text = read_text(key_path, f"{name} private key")
        validate_leaf_pair(cert_text, key_text, service["dnsNames"], ca_pem, f"service {name}")
    print(
        f"checked {len(services)} service leaves, {len(public_roots)} public root(s) "
        f"and {len(ca_blocks)} internal root(s) in {directory}"
    )


def parse_args(argv: list[str]) -> argparse.Namespace:
    script_dir = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--inventory",
        default=str(script_dir / "san-inventory.json"),
        help="SAN inventory JSON (default: deploy/fleet/san-inventory.json)",
    )
    parser.add_argument("--public-roots", required=True, help="PEM file of public roots")
    parser.add_argument("--root", help="active or new internal root certificate PEM")
    parser.add_argument("--previous-root", help="previous internal root certificate PEM")
    parser.add_argument("--leaves-dir", help="directory with <service>.crt and <service>.key")
    parser.add_argument("--out", help="fresh output directory for the contract layout")
    parser.add_argument("--secret-out", help="optional Kubernetes Secret YAML output path")
    parser.add_argument("--secret-name", default="marula-tls")
    parser.add_argument("--namespace", default="marula")
    parser.add_argument("--check", metavar="DIR", help="validate an existing contract layout")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    services = load_inventory(Path(args.inventory))
    if args.check:
        if args.out or args.secret_out or args.root or args.previous_root or args.leaves_dir:
            die("--check cannot be combined with --out, --secret-out, --root, --previous-root or --leaves-dir")
        check_material(args, services)
        return 0
    if not args.root or not args.leaves_dir or not args.out:
        die("--root, --leaves-dir and --out are required unless --check is used")
    build_material(args, services)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except RenderError as error:
        print(f"render-tls-material: {error}", file=sys.stderr)
        sys.exit(1)
