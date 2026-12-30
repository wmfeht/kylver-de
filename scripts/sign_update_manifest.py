#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

MANIFEST_SCHEMA = 1
SIGNATURE_SCHEMA = 1
MANIFEST_DOMAIN = b"kylver-update-manifest-v1\0"
MANIFEST_FILENAME = "kylver-update-manifest.json"
SIGNATURES_FILENAME = "kylver-update-manifest.signatures.json"
MAX_MANIFEST_BYTES = 32 * 1024
MAX_SIGNATURES_BYTES = 8 * 1024
MAX_ARCHIVE_BYTES = 256 * 1024 * 1024
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")
SUPPORTED_TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
REQUIRED_TARGETS = ("x86_64-unknown-linux-gnu",)
HEX_40_RE = re.compile(r"^[0-9a-f]{40}$")
HEX_64_RE = re.compile(r"^[0-9a-f]{64}$")
TAG_RE = re.compile(
    r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(-(alpha|beta|rc)\.[1-9][0-9]*|-nightly\.[0-9]{8}(\.[1-9][0-9]*)?)?$"
)


def clean_subprocess_env() -> dict[str, str]:
    env = dict(os.environ)
    env.pop("UPDATE_SIGNING_KEY", None)
    env.pop("UPDATE_SIGNING_KEY_NEXT", None)
    return env


def sha256_file(path: Path) -> tuple[int, str]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as handle:
        while chunk := handle.read(65536):
            size += len(chunk)
            digest.update(chunk)
    return size, digest.hexdigest()


def parse_artifact_arg(raw: str) -> tuple[str, str, Path]:
    parts = raw.split(":", 2)
    if len(parts) != 3:
        raise ValueError(
            f"invalid --artifact `{raw}`: expected <target>:<format>:<path>"
        )
    target, fmt, path_str = parts
    if target not in SUPPORTED_TARGETS:
        raise ValueError(f"unsupported target `{target}`")
    if fmt not in ("arch-pkg", "tarball"):
        raise ValueError(f"unsupported format `{fmt}`")
    path = Path(path_str)
    if not path.is_file():
        raise ValueError(f"artifact file does not exist: {path}")
    return target, fmt, path


def build_manifest(
    repository: str,
    tag: str,
    source_commit: str,
    artifact_specs: list[tuple[str, str, Path]],
) -> bytes:
    if not repository or "/" not in repository:
        raise ValueError(f"invalid repository `{repository}`")
    if not TAG_RE.match(tag):
        raise ValueError(f"invalid release tag `{tag}`")
    if not HEX_40_RE.match(source_commit):
        raise ValueError(f"invalid source_commit `{source_commit}`")
    if not artifact_specs or len(artifact_specs) > 8:
        raise ValueError("artifact count must be between 1 and 8")

    artifacts = []
    seen_targets: set[tuple[str, str]] = set()
    seen_names: set[str] = set()
    present_targets: set[str] = set()

    for target, fmt, path in artifact_specs:
        size, sha256_hex = sha256_file(path)
        if size <= 0 or size > MAX_ARCHIVE_BYTES:
            raise ValueError(f"artifact `{path.name}` size {size} out of bounds")
        if (target, fmt) in seen_targets or path.name in seen_names:
            raise ValueError(f"duplicate artifact `{path.name}` for {target}/{fmt}")
        seen_targets.add((target, fmt))
        seen_names.add(path.name)
        present_targets.add(target)
        artifacts.append(
            {
                "name": path.name,
                "target": target,
                "format": fmt,
                "size": size,
                "sha256": sha256_hex,
            }
        )

    missing = [t for t in REQUIRED_TARGETS if t not in present_targets]
    if missing:
        raise ValueError(f"missing required release targets: {', '.join(missing)}")

    payload = {
        "schema": MANIFEST_SCHEMA,
        "repository": repository,
        "tag": tag,
        "source_commit": source_commit,
        "artifacts": artifacts,
    }
    encoded = (json.dumps(payload, indent=2) + "\n").encode("utf-8")
    if len(encoded) > MAX_MANIFEST_BYTES:
        raise ValueError(f"manifest exceeds {MAX_MANIFEST_BYTES} bytes")
    return encoded


def load_trust_store(path: Path) -> set[str]:
    raw = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, list):
        raise ValueError("trust store must be a JSON array of hex public keys")
    keys: set[str] = set()
    for item in raw:
        if not isinstance(item, str) or not HEX_64_RE.match(item.strip()):
            raise ValueError(f"invalid public key in trust store: {item!r}")
        keys.add(item.strip())
    return keys


def extract_raw_ed25519_pubkey(key_path: Path, env: dict[str, str]) -> bytes:
    proc = subprocess.run(
        ["openssl", "pkey", "-in", str(key_path), "-pubout", "-outform", "DER"],
        check=True,
        capture_output=True,
        env=env,
    )
    der = proc.stdout
    if len(der) != 44 or not der.startswith(ED25519_SPKI_PREFIX):
        raise ValueError("signing key is not a valid Ed25519 private key")
    return der[len(ED25519_SPKI_PREFIX) :]


def sign_with_key(
    key_pem: str,
    message: bytes,
    trusted_keys: set[str],
    tmpdir: Path,
    index: int,
    env: dict[str, str],
) -> dict[str, str]:
    key_path = tmpdir / f"key-{index}.pem"
    pub_path = tmpdir / f"key-{index}.pub.der"
    msg_path = tmpdir / f"msg-{index}.bin"
    sig_path = tmpdir / f"sig-{index}.bin"

    fd = os.open(key_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        handle.write(key_pem)
    msg_path.write_bytes(message)

    raw_pub = extract_raw_ed25519_pubkey(key_path, env)
    pub_hex = raw_pub.hex()
    if pub_hex not in trusted_keys:
        raise ValueError(
            f"signing key public key {pub_hex[:12]}... is not present in the trust store"
        )

    subprocess.run(
        [
            "openssl",
            "pkeyutl",
            "-sign",
            "-rawin",
            "-inkey",
            str(key_path),
            "-in",
            str(msg_path),
            "-out",
            str(sig_path),
        ],
        check=True,
        capture_output=True,
        env=env,
    )

    pub_path.write_bytes(ED25519_SPKI_PREFIX + raw_pub)
    subprocess.run(
        [
            "openssl",
            "pkeyutl",
            "-verify",
            "-rawin",
            "-pubin",
            "-keyform",
            "DER",
            "-inkey",
            str(pub_path),
            "-in",
            str(msg_path),
            "-sigfile",
            str(sig_path),
        ],
        check=True,
        capture_output=True,
        env=env,
    )

    sig_bytes = sig_path.read_bytes()
    if len(sig_bytes) != 64:
        raise ValueError(f"unexpected Ed25519 signature length: {len(sig_bytes)}")
    key_id = hashlib.sha256(raw_pub).hexdigest()
    return {"key_id": key_id, "signature": sig_bytes.hex()}


def sign_manifest(
    manifest_bytes: bytes,
    private_keys_pem: list[str],
    trusted_keys: set[str],
) -> bytes:
    if not private_keys_pem:
        raise ValueError("at least one signing key is required")
    if not trusted_keys:
        raise ValueError("trust store contains no trusted public keys")
    message = MANIFEST_DOMAIN + manifest_bytes
    env = clean_subprocess_env()
    signatures = []
    seen_key_ids: set[str] = set()

    with tempfile.TemporaryDirectory(prefix="kylver-sign-") as raw_tmp:
        tmpdir = Path(raw_tmp)
        os.chmod(tmpdir, 0o700)
        for idx, pem in enumerate(private_keys_pem):
            entry = sign_with_key(pem, message, trusted_keys, tmpdir, idx, env)
            if entry["key_id"] in seen_key_ids:
                raise ValueError(f"duplicate signing key_id {entry['key_id']}")
            seen_key_ids.add(entry["key_id"])
            signatures.append(entry)

    envelope = {
        "schema": SIGNATURE_SCHEMA,
        "signatures": signatures,
    }
    encoded = (json.dumps(envelope, indent=2) + "\n").encode("utf-8")
    if len(encoded) > MAX_SIGNATURES_BYTES:
        raise ValueError(f"signatures file exceeds {MAX_SIGNATURES_BYTES} bytes")
    return encoded


def collect_env_keys() -> list[str]:
    keys: list[str] = []
    for var in ("UPDATE_SIGNING_KEY", "UPDATE_SIGNING_KEY_NEXT"):
        val = os.environ.get(var, "").strip()
        if val:
            keys.append(val + "\n")
    return keys


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate and Ed25519-sign kylver-de release update metadata."
    )
    parser.add_argument("--repository", default="wmfeht/kylver-de")
    parser.add_argument("--tag", required=True)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument(
        "--artifact",
        action="append",
        required=True,
        help="Release artifact formatted as <target>:<format>:<path>",
    )
    parser.add_argument(
        "--trust-store",
        type=Path,
        default=Path("data/update-keys.json"),
    )
    parser.add_argument("--out-dir", type=Path, required=True)
    args = parser.parse_args(argv)

    specs = [parse_artifact_arg(raw) for raw in args.artifact]
    trusted_keys = load_trust_store(args.trust_store)
    private_keys = collect_env_keys()

    manifest_bytes = build_manifest(
        repository=args.repository,
        tag=args.tag,
        source_commit=args.source_commit,
        artifact_specs=specs,
    )
    signatures_bytes = sign_manifest(manifest_bytes, private_keys, trusted_keys)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    (args.out_dir / MANIFEST_FILENAME).write_bytes(manifest_bytes)
    (args.out_dir / SIGNATURES_FILENAME).write_bytes(signatures_bytes)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
