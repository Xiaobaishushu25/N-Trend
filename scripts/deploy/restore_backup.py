"""Extract a trusted N-Trend backup into a NEW offline directory. Never start services."""
import argparse
import contextlib
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import tempfile


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify(archive, expected):
    if not expected:
        sidecar = Path(str(archive) + ".sha256")
        if sidecar.exists():
            expected = sidecar.read_text(encoding="ascii").split()[0]
        else:
            match = re.search(r"-([a-f0-9]{64})\.sqlite\.gz$", archive.name)
            require(match, "缺少 .sha256 校验文件，请指定可信的 --sha256")
            expected = match[1]
    digest = hashlib.sha256()
    with archive.open("rb") as f:
        for chunk in iter(lambda: f.read(262144), b""):
            digest.update(chunk)
    require(digest.hexdigest() == expected.lower(), "备份 SHA-256 校验失败")


def check_db(db):
    db.execute("PRAGMA trusted_schema=OFF")
    require(db.execute("PRAGMA quick_check").fetchone() == ("ok",), "SQLite 完整性校验失败")


def identifier(value):
    require(re.fullmatch(r"[a-zA-Z0-9_-]{1,80}", value), "备份中的编号非法")
    return value


def extract(db, stage, name):
    path = stage / name
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with path.open("xb") as f:
        rows = db.execute("SELECT part,data FROM ntrend_backup_v1 WHERE path=? ORDER BY part", (name,))
        for index, (part, data) in enumerate(rows):
            require(index == part and isinstance(data, bytes), "备份分块不连续或格式错误")
            f.write(data)
        require(f.tell(), "实例文件缺失或为空")
    return path


def unpack(db, stage, key):
    if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='ntrend_backup_v1'").fetchone():
        require(not key, "旧快照没有加密凭据")
        return "旧快照，仅恢复主库，必须另行恢复交易实例与凭据"
    catalog = json.loads(db.execute("SELECT value FROM settings WHERE key='trader_instance_registry_v1'").fetchone()[0])
    files = {row[0] for row in db.execute("SELECT DISTINCT path FROM ntrend_backup_v1")}
    refs = set()
    external = 0
    for name, item in catalog["instances"].items():
        require(name == item["id"], "实例登记不匹配")
        prefix = "trader_instances/" + identifier(name) + "/"
        for filename in ["trader_config.json", "trader_execution.json", "migration_complete.json", "paper_account.json"]:
            path = prefix + filename
            optional = filename in ("migration_complete.json", "paper_account.json") or (
                name == "default" and filename == "trader_config.json")
            if optional and path not in files:
                continue
            files.remove(path)
            data = json.loads(extract(db, stage, path).read_bytes())
            if filename == "trader_execution.json" and "execution_storage_version" in data:
                store = prefix + "trader_execution.sqlite3"
                files.remove(store)
                with contextlib.closing(sqlite3.connect(extract(db, stage, store))) as instance:
                    check_db(instance)
                    meta = instance.execute("SELECT version,store_id FROM execution_meta WHERE id=1").fetchone()
                    require(meta == (data["execution_storage_version"], data["store_id"]), "实例库与标记不匹配")
        account = catalog["accounts"][item["account_id"]]
        if account["kind"] == "ctp":
            if account.get("credential_ref"):
                refs.add(identifier(account["credential_ref"]))
            else:
                external += 1
    sealed = 0
    local = None
    if key == "windows":
        if __package__:
            from .backup_key import unlock
        else:
            from backup_key import unlock
        local = unlock()
    for ref in sorted(refs):
        name = "ctp_credentials/" + ref + ".json.cms"
        if name not in files:
            continue
        files.remove(name)
        cms = extract(db, stage, name)
        if key:
            # The CLI prompts locally for an encrypted private key, never via command arguments.
            exe, filename, password = local or ("openssl", str(key), None)
            result = subprocess.run([exe, "cms", "-decrypt", "-binary", "-inform", "DER",
                                     "-in", str(cms), "-inkey", filename,
                                     *(["-passin", "stdin"] if local else [])],
                                    input=password, stdout=subprocess.PIPE, check=True)
            require(isinstance(json.loads(result.stdout), dict), "凭据内容无效")
            with cms.with_suffix("").open("xb") as f:
                f.write(result.stdout)
            cms.unlink()
        sealed += 1
    require(not files and sealed in (0, len(refs)), "备份附件异常或凭据不完整")
    require(not key or sealed, "快照中没有可解密的 CTP 凭据")
    db.execute("DROP TABLE ntrend_backup_v1")
    db.commit()
    db.execute("VACUUM")
    check_db(db)
    status = "已解密" if key else "仍为密文"
    return (f"已恢复主库和 {len(catalog['instances'])} 个实例，CTP 凭据 {sealed} 份{status}，"
            f"另有 {len(refs) - sealed + external} 份需单独配置")


def restore(archive, output, expected=None, key=None):
    require(not os.path.lexists(output), "目标目录已存在，拒绝覆盖")
    verify(archive, expected)
    with tempfile.TemporaryDirectory(dir=output.parent, prefix=".ntrend-restore-") as temp:
        stage = Path(temp) / "data"
        stage.mkdir(mode=0o700)
        main = stage / "ntrend.db"
        with gzip.open(archive, "rb") as src, main.open("xb") as dst:
            shutil.copyfileobj(src, dst, 262144)
        with contextlib.closing(sqlite3.connect(main)) as db:
            check_db(db)
            message = unpack(db, stage, key)
        require(not os.path.lexists(output), "目标目录已存在")
        stage.rename(output)
    return message


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--sha256")
    keys = parser.add_mutually_exclusive_group()
    keys.add_argument("--windows", action="store_true", help="使用当前 Windows 用户的自动备份密钥")
    keys.add_argument("--key", type=Path, help="离线恢复私钥文件路径，省略则保留 CMS 密文")
    args = parser.parse_args()
    os.umask(0o077)
    print(restore(args.archive, args.output, args.sha256, "windows" if args.windows else args.key))
