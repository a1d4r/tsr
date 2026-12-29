#!/usr/bin/env python3
"""Checks the package and the scripts that touch the password. Run: dist/synology/test_build.py"""

import io
import json
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

import build

ELF = b"\x7fELF" + bytes(14)


def run(script: str, var: Path, **env: str) -> subprocess.CompletedProcess:
    fixed = {"PATH": "/usr/bin:/bin", "SYNOPKG_PKGNAME": "tsr", "SYNOPKG_PKGVAR": str(var)}
    fixed["SYNOPKG_TEMP_LOGFILE"] = str(var.with_name("message"))
    return subprocess.run(["sh", build.HERE / "scripts" / script], env=fixed | env, capture_output=True)


class Package(unittest.TestCase):
    def test_is_repeatable_and_names_its_architecture(self) -> None:
        for machine, name in ((62, "x86_64"), (183, "armv8"), (40, "armv7")):
            binary = ELF + machine.to_bytes(2, "little")
            arch, data = build.package(binary, "1.2.3")
            self.assertEqual((arch, data), build.package(binary, "1.2.3"))
            self.assertEqual(arch, name)
            with tarfile.open(fileobj=io.BytesIO(data)) as spk:
                info = spk.extractfile("INFO").read().decode()
                self.assertEqual(spk.getmember("scripts/start-stop-status").mode, 0o755)
                with tarfile.open(fileobj=spk.extractfile("package.tgz")) as target:
                    self.assertEqual(target.extractfile("bin/tsr").read(), binary)
                    self.assertEqual(target.getmember("bin/tsr").mode, 0o755)
            self.assertIn(f'arch="{build.ARCHES[machine][1]}"\n', info)
        for binary, version in ((b"MZ", "1"), (ELF + b"\3\0", "1"), (ELF + b"\x3e\0", "1.0-rc1")):
            self.assertRaises(ValueError, build.package, binary, version)

    def test_scripts_keep_the_password_and_the_settings(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            var = Path(folder, "var")
            var.mkdir()
            accounts, config = var / "accounts", var / "config.json"
            install = {"SYNOPKG_PKG_STATUS": "INSTALL", "wizard_username": "me"}
            for password in ("", "x ", "x\ny:z"):
                self.assertEqual(run("preinst", var, **install, wizard_password=password).returncode, 1)
            password = "p'\"$(id)\\n%"
            for script in ("preinst", "postinst"):
                done = run(script, var, **install, wizard_password=password)
                self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b"", b""))
            self.assertEqual(accounts.read_text(), f"me:{password}\n")
            self.assertEqual([file.stat().st_mode & 0o777 for file in (accounts, config)], [0o600] * 2)
            settings = json.loads(config.read_text())
            self.assertEqual(settings["auth"], "@/var/packages/tsr/var/accounts")
            self.assertEqual(settings["downloads"], "/var/packages/tsr/var/downloads")

            changed = '{"cache": 128, "auth": "@/var/packages/tsr/var/accounts"}'
            config.write_text(changed)
            for script in ("preupgrade", "preuninst", "postuninst", "preinst", "postinst", "postupgrade"):
                self.assertEqual(run(script, var, SYNOPKG_PKG_STATUS="UPGRADE").returncode, 0)
            self.assertEqual((config.read_text(), accounts.read_text()), (changed, f"me:{password}\n"))

            config.write_text('{"auth": "me:old"}')
            run("postinst", var, **install, wizard_password="new")
            self.assertIn("accounts", config.read_text())
            run("postuninst", var, SYNOPKG_PKG_STATUS="UNINSTALL", wizard_delete_data="false")
            self.assertTrue(accounts.exists())
            run("postuninst", var, SYNOPKG_PKG_STATUS="UNINSTALL", wizard_delete_data="true")
            self.assertEqual(list(var.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
