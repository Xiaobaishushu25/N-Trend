"""Windows integration test. Uses only temporary keys and simulated records."""
import gzip
import hashlib
import json
import os
from pathlib import Path
import secrets
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

from scripts.deploy import backup_key, restore_backup


@unittest.skipUnless(os.name == "nt", "Windows DPAPI")
class Recovery(unittest.TestCase):
    def test_enrollment_backup_restore_and_offline_export(self):
        with tempfile.TemporaryDirectory() as work, patch.dict(os.environ, {"LOCALAPPDATA": work}):
            root = Path(work)
            path = backup_key.default_file()
            with self.assertRaises(FileNotFoundError):
                backup_key.unlock()
            exe, password, cert = backup_key.create_or_load(path, os.getenv("NTREND_TEST_OPENSSL"))
            self.assertEqual(backup_key.create_or_load(path)[2], cert)
            self.assertNotIn(password.strip(), path.read_bytes())
            self.assertTrue(path.with_suffix(".pem").read_bytes().startswith(b"-----BEGIN ENCRYPTED PRIVATE KEY-----"))
            public = root / "test.pem"
            public.write_bytes(cert)
            sample = b'{"Password":"synthetic-only"}'
            cms = backup_key.run(exe, ["cms", "-encrypt", "-binary", "-aes-256-gcm", "-outform", "DER",
                                        "-recip", str(public), "-keyopt", "rsa_padding_mode:oaep",
                                        "-keyopt", "rsa_oaep_md:sha256"], sample)
            self.assertNotIn(sample, cms)
            registry = {"instances": {"default": {"id": "default", "account_id": "a"}},
                        "accounts": {"a": {"kind": "ctp", "credential_ref": "probe"}}}
            db = sqlite3.connect(root / "main")
            db.execute("CREATE TABLE settings(key TEXT, value TEXT)")
            db.execute("INSERT INTO settings VALUES ('trader_instance_registry_v1', ?)", (json.dumps(registry),))
            db.execute("CREATE TABLE ntrend_backup_v1(path TEXT, part INTEGER, data BLOB)")
            db.execute("INSERT INTO ntrend_backup_v1 VALUES('trader_instances/default/trader_execution.json',0,?)", (b'{}',))
            db.execute("INSERT INTO ntrend_backup_v1 VALUES('ctp_credentials/probe.json.cms',0,?)", (cms,))
            db.commit()
            db.close()
            data = gzip.compress((root / "main").read_bytes())
            archive = root / ("test-" + hashlib.sha256(data).hexdigest() + ".sqlite.gz")
            archive.write_bytes(data)
            restore_backup.restore(archive, root / "out", key="windows")
            self.assertEqual((root / "out/ctp_credentials/probe.json").read_bytes(), sample)
            restore_backup.restore(archive, root / "sealed")
            self.assertEqual((root / "sealed/ctp_credentials/probe.json.cms").read_bytes(), cms)
            self.assertFalse((root / "sealed/ctp_credentials/probe.json").exists())

            alternate = secrets.token_hex(20)
            exported = root / "offline.pem"
            with patch.object(backup_key.getpass, "getpass", return_value=alternate):
                backup_key.export_key(exported)
                with self.assertRaises(FileExistsError):
                    backup_key.export_key(exported)
            actual = backup_key.run(exe, ["cms", "-decrypt", "-binary", "-inform", "DER", "-in",
                                          str(root / "sealed/ctp_credentials/probe.json.cms"),
                                          "-inkey", str(exported), "-passin", "stdin"], (alternate + "\n").encode())
            self.assertEqual(sample, actual)
            path.write_bytes(b"malformed")
            with self.assertRaises(RuntimeError):
                restore_backup.restore(archive, root / "failed", key="windows")
            self.assertFalse((root / "failed").exists())
