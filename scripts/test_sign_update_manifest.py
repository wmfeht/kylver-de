#!/usr/bin/env python3
# SPDX-License-Identifier: MIT

import hashlib
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import sign_update_manifest as signer

REPO_ROOT = Path(__file__).resolve().parent.parent
FIXTURE_DIR = REPO_ROOT / "tests" / "fixtures" / "signed-update"
TRUST_STORE_PATH = REPO_ROOT / "data" / "update-keys.json"
INSTALL_SH_PATH = REPO_ROOT / "install.sh"


def generate_ephemeral_keypair(tmpdir: Path, name: str) -> tuple[str, str, str]:
    pem = subprocess.run(
        ["openssl", "genpkey", "-algorithm", "ED25519"],
        check=True,
        capture_output=True,
    ).stdout.decode("utf-8")
    pem_path = tmpdir / f"{name}.pem"
    pem_path.write_text(pem, encoding="utf-8")
    raw_pub = signer.extract_raw_ed25519_pubkey(pem_path, {})
    return pem, raw_pub.hex(), hashlib.sha256(raw_pub).hexdigest()


def parse_install_sh_public_keys(content: str) -> list[str]:
    match = re.search(
        r"^RELEASE_PUBLIC_KEYS=\(([^)]*)\)", content, flags=re.MULTILINE
    )
    if not match:
        raise AssertionError("install.sh is missing RELEASE_PUBLIC_KEYS=(...)")
    body = match.group(1)
    return re.findall(r'["\']([0-9a-fA-F]{64})["\']', body)


class SignUpdateManifestTests(unittest.TestCase):
    def test_sign_and_dual_key_rotation(self) -> None:
        with tempfile.TemporaryDirectory() as raw_tmp:
            tmp = Path(raw_tmp)
            pem1, pub1, kid1 = generate_ephemeral_keypair(tmp, "k1")
            pem2, pub2, kid2 = generate_ephemeral_keypair(tmp, "k2")
            pkg = tmp / "kylver-de-0.2.0-1-x86_64.pkg.tar.zst"
            pkg.write_bytes(b"package-payload")

            manifest = signer.build_manifest(
                repository="wmfeht/kylver-de",
                tag="v0.2.0",
                source_commit="a" * 40,
                artifact_specs=[("x86_64-unknown-linux-gnu", "arch-pkg", pkg)],
            )
            sigs_raw = signer.sign_manifest(manifest, [pem1, pem2], {pub1, pub2})
            sigs = json.loads(sigs_raw.decode("utf-8"))
            self.assertEqual(sigs["schema"], 1)
            self.assertEqual(
                [entry["key_id"] for entry in sigs["signatures"]], [kid1, kid2]
            )
            for entry in sigs["signatures"]:
                self.assertEqual(len(entry["signature"]), 128)

    def test_rejects_untrusted_signing_key(self) -> None:
        with tempfile.TemporaryDirectory() as raw_tmp:
            tmp = Path(raw_tmp)
            pem1, _, _ = generate_ephemeral_keypair(tmp, "k1")
            _, pub2, _ = generate_ephemeral_keypair(tmp, "k2")
            pkg = tmp / "kylver-de-0.2.0-1-x86_64.pkg.tar.zst"
            pkg.write_bytes(b"package-payload")
            manifest = signer.build_manifest(
                repository="wmfeht/kylver-de",
                tag="v0.2.0",
                source_commit="b" * 40,
                artifact_specs=[("x86_64-unknown-linux-gnu", "arch-pkg", pkg)],
            )
            with self.assertRaisesRegex(ValueError, "not present in the trust store"):
                signer.sign_manifest(manifest, [pem1], {pub2})

    def test_requires_x86_64_target(self) -> None:
        with tempfile.TemporaryDirectory() as raw_tmp:
            tmp = Path(raw_tmp)
            pkg = tmp / "kylver-de-0.2.0-1-aarch64.pkg.tar.zst"
            pkg.write_bytes(b"arm64-payload")
            with self.assertRaisesRegex(ValueError, "missing required release targets"):
                signer.build_manifest(
                    repository="wmfeht/kylver-de",
                    tag="v0.2.0",
                    source_commit="c" * 40,
                    artifact_specs=[("aarch64-unknown-linux-gnu", "arch-pkg", pkg)],
                )

    def test_fixture_keys_are_absent_from_production_trust_store(self) -> None:
        prod_keys = signer.load_trust_store(TRUST_STORE_PATH)
        fixture_keys = signer.load_trust_store(FIXTURE_DIR / "test-keys.json")
        self.assertTrue(fixture_keys)
        self.assertTrue(prod_keys.isdisjoint(fixture_keys))

    def test_install_sh_pinned_keys_match_trust_store(self) -> None:
        prod_keys = json.loads(TRUST_STORE_PATH.read_text(encoding="utf-8"))
        pinned_keys = parse_install_sh_public_keys(
            INSTALL_SH_PATH.read_text(encoding="utf-8")
        )
        self.assertEqual(pinned_keys, prod_keys)


if __name__ == "__main__":
    unittest.main()
