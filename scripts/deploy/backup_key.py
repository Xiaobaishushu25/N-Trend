"""One-time Windows backup enrollment. Only the public certificate goes over SSH."""
import argparse
import base64
import getpass
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile


def default_file():
    return Path(os.environ["LOCALAPPDATA"]) / "NTrend" / "recovery.dpapi"


def dpapi(data, decrypt=False):
    # Keep key material off the command line and the filesystem.
    if os.name != "nt":
        raise RuntimeError("需要 Windows 当前用户的 DPAPI")
    method = "Unprotect" if decrypt else "Protect"
    code = """$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Security
$raw=[Convert]::FromBase64String([Console]::In.ReadToEnd())
$result=[Security.Cryptography.ProtectedData]::METHOD($raw,$null,[Security.Cryptography.DataProtectionScope]::CurrentUser)
[Console]::Out.Write([Convert]::ToBase64String($result))""".replace("METHOD", method)
    exe = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    p = subprocess.run([str(exe), "-NoProfile", "-NonInteractive", "-Command", code],
                       input=base64.b64encode(data), capture_output=True, timeout=20)
    if p.returncode or not p.stdout:
        raise RuntimeError("Windows 密钥保护失败，请使用创建备份密钥的 Windows 用户")
    return base64.b64decode(p.stdout, validate=True)


def openssl3(exe):
    path = shutil.which(exe)
    if not path or not subprocess.check_output([path, "version"]).startswith(b"OpenSSL 3."):
        raise RuntimeError("请用 --openssl 指定 OpenSSL 3 程序")
    return str(Path(path).resolve())


def run(exe, args, payload=None):
    return subprocess.run([exe, *args], input=payload, capture_output=True,
                          check=True, timeout=30).stdout


def create_or_load(path, exe=None):
    key = path.with_suffix(".pem")
    if not path.exists():
        if key.exists():
            raise FileExistsError("本机已存在私钥，拒绝覆盖")
        exe = openssl3(exe or "openssl")
        path.parent.mkdir(parents=True, exist_ok=True)
        password = secrets.token_hex(32)
        with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
            config = Path(tmp) / "openssl.cnf"
            config.write_text("[req]\ndistinguished_name=dn\n[dn]\n", encoding="ascii")
            tempkey = Path(tmp) / "encrypted.pem"
            cert = run(exe, ["req", "-newkey", "rsa:3072", "-x509", "-keyout", str(tempkey),
                             "-passout", "stdin", "-days", "3650", "-sha256",
                             "-subj", "/CN=NTrend-Backup", "-config", str(config)], (password+"\n").encode())
            if not tempkey.read_bytes().startswith(b"-----BEGIN ENCRYPTED PRIVATE KEY-----"):
                raise RuntimeError("未能生成受保护的备份私钥")
            blob = dpapi(json.dumps({"openssl": exe, "password": password,
                                     "cert": cert.decode("ascii")}).encode())
            with path.open("xb") as out:
                out.write(blob)
            tempkey.rename(key)
    info = json.loads(dpapi(path.read_bytes(), decrypt=True))
    exe = openssl3(exe or info["openssl"])
    password = info["password"].encode("ascii") + b"\n"
    cert = info["cert"].encode("ascii")
    if not re.fullmatch(rb"-----BEGIN CERTIFICATE-----\s+[A-Za-z0-9+/=\s]+-----END CERTIFICATE-----\s*", cert):
        raise ValueError("备份公钥格式错误")
    pub = run(exe, ["pkey", "-in", str(key), "-passin", "stdin", "-pubout"], password)
    if pub != run(exe, ["x509", "-noout", "-pubkey"], cert):
        raise ValueError("备份密钥不匹配")
    return exe, password, cert


def unlock():
    path = default_file()
    if not path.exists():
        raise FileNotFoundError("本机缺少原备份密钥，不能使用新密钥解密旧快照")
    exe, password, _ = create_or_load(path)
    return exe, str(path.with_suffix(".pem")), password


def export_key(target):
    exe, key, password = unlock()
    new = getpass.getpass("为异机恢复私钥设置独立口令: ")
    if not new or new != getpass.getpass("请再次输入: "):
        raise ValueError("口令缺失或两次输入不一致")
    encrypted = run(exe, ["pkey", "-in", key, "-passin", "stdin", "-aes-256-cbc",
                          "-passout", "stdin"], password + new.encode() + b"\n")
    if not encrypted.startswith(b"-----BEGIN ENCRYPTED PRIVATE KEY-----"):
        raise RuntimeError("导出失败，原密钥未变更")
    with target.open("xb") as out:
        out.write(encrypted)


def install(cert):
    # A different certificate must never overwrite or silently rotate an existing key.
    remote = r"""
import os, sys, hashlib, pathlib, tempfile
p = pathlib.Path('/home/ubuntu/pjf/N-Trend/data/backup-recipient.pem')
data = sys.stdin.buffer.read()
if not data.startswith(b'-----BEGIN CERTIFICATE-----') or b'PRIVATE' in data:
    raise SystemExit('invalid public certificate')
if not p.exists():
    with tempfile.NamedTemporaryFile(dir=p.parent) as tmp:
        tmp.write(data)
        tmp.flush()
        os.fsync(tmp.fileno())
        os.link(tmp.name, p)
if p.is_symlink() or p.read_bytes() != data:
    raise SystemExit('existing certificate differs, refusing to rotate')
print(hashlib.sha256(data).hexdigest())
"""
    import shlex
    result = subprocess.run(["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
                             "wlyserver", "python3 -c " + shlex.quote(remote)],
                            input=cert, stdout=subprocess.PIPE, check=True, timeout=35)
    if result.stdout.strip().decode() != hashlib.sha256(cert).hexdigest():
        raise ValueError("服务器公钥指纹不匹配")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--openssl")
    parser.add_argument("--install", action="store_true", help="仅将公钥证书安装到 wlyserver")
    parser.add_argument("--export", type=Path, help="导出供离线保管的加密私钥")
    args = parser.parse_args()
    if args.export:
        export_key(args.export)
        raise SystemExit(0)
    _, _, public = create_or_load(default_file(), args.openssl)
    if args.install:
        install(public)
    print("Enrollment checked. Public certificate SHA256", hashlib.sha256(public).hexdigest())
