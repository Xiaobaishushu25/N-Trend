//! Only the disposable copy gets the attachment table. Source databases are
//! opened read-only, one at a time, and no transaction spans multiple stores.
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Deserialize)]
struct Registry {
    instances: BTreeMap<String, Instance>,
    accounts: BTreeMap<String, Account>,
}
#[derive(Deserialize)]
struct Instance {
    id: String,
    account_id: String,
}
#[derive(Deserialize)]
struct Account {
    kind: String,
    credential_ref: Option<String>,
}

fn valid_id(id: &str) -> bool {
    (1..=80).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn check_path(path: &Path, directory: bool) -> Result<()> {
    let t = fs::symlink_metadata(path)
        .context("备份所需的实例文件、凭据或目录缺失")?
        .file_type();
    ensure!(
        if directory { t.is_dir() } else { t.is_file() },
        "备份源类型异常或为符号链接"
    );
    Ok(())
}

fn check_db(db: &Connection) -> Result<()> {
    let result: String = db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    ensure!(result == "ok", "SQLite 快照完整性校验未通过");
    Ok(())
}

fn add_file(db: &Connection, name: &str, mut source: impl Read) -> Result<()> {
    let mut insert =
        db.prepare_cached("INSERT INTO ntrend_backup_v1(path,part,data) VALUES (?,?,?)")?;
    let mut buffer = vec![0u8; 256 * 1024];
    let mut part = 0i64;
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        insert.execute(params![name, part, &buffer[..n]])?;
        part += 1;
    }
    ensure!(part > 0, "备份文件为空");
    Ok(())
}

fn add_instance(db: &Connection, raw: &Path, root: &Path, id: &str) -> Result<()> {
    let prefix = format!("trader_instances/{id}");
    let dir = root.join(&prefix);
    check_path(&dir, true)?;
    for name in [
        "trader_config.json",
        "trader_execution.json",
        "migration_complete.json",
        "paper_account.json",
    ] {
        let path = dir.join(name);
        if (matches!(name, "migration_complete.json" | "paper_account.json")
            || (id == "default" && name == "trader_config.json"))
            && !path.try_exists()?
        {
            continue;
        }
        check_path(&path, false)?;
        let bytes = fs::read(&path)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).context("实例 JSON 无效")?;
        ensure!(value.is_object(), "实例 JSON 格式错误");
        add_file(db, &format!("{prefix}/{name}"), bytes.as_slice())?;
        if name != "trader_execution.json" {
            continue;
        }
        let source = dir.join("trader_execution.sqlite3");
        // Legacy JSON is authoritative only before the store migration.
        if value.get("execution_storage_version").is_none() && !source.try_exists()? {
            continue;
        }
        check_path(&source, false)?;
        let copy = raw.with_extension("instance.tmp");
        let result = (|| -> Result<()> {
            let live = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            live.execute("VACUUM INTO ?1", [copy.to_str().context("无效的快照路径")?])?;
            drop(live);
            let snapshot = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            check_db(&snapshot)?;
            let (version, store): (u32, String) = snapshot.query_row(
                "SELECT version,store_id FROM execution_meta WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            ensure!(
                value["execution_storage_version"] == version && value["store_id"] == store,
                "交易执行状态标记与实例库不一致"
            );
            drop(snapshot);
            add_file(
                db,
                &format!("{prefix}/trader_execution.sqlite3"),
                File::open(&copy)?,
            )
        })();
        super::cleanup_raw_sqlite_artifacts(&copy);
        result?;
    }
    Ok(())
}

fn seal(path: &Path, cert: &Path) -> Result<Vec<u8>> {
    check_path(path, false)?;
    ensure!(
        (1..=65536).contains(&fs::metadata(path)?.len()),
        "CTP 凭据大小异常"
    );
    // OpenSSL reads the credential directly. Only encrypted DER reaches our
    // process. Never log child diagnostics or forward raw credential data.
    let out = Command::new("openssl")
        .args([
            "cms",
            "-encrypt",
            "-binary",
            "-aes-256-gcm",
            "-outform",
            "DER",
            "-in",
        ])
        .arg(path)
        .arg("-recip")
        .arg(cert)
        .args([
            "-keyopt",
            "rsa_padding_mode:oaep",
            "-keyopt",
            "rsa_oaep_md:sha256",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("无法启动 OpenSSL 3 加密 CTP 凭据")?;
    ensure!(
        out.status.success() && !out.stdout.is_empty(),
        "CTP 凭据加密失败，请检查备份公钥证书及 OpenSSL 3"
    );
    Ok(out.stdout)
}

pub(super) fn append_and_check(raw: &Path, root: &Path) -> Result<()> {
    let mut db = Connection::open_with_flags(raw, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.execute_batch(
        "PRAGMA journal_mode=DELETE; PRAGMA cache_size=-2048; PRAGMA temp_store=FILE;",
    )?;
    let json: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key='trader_instance_registry_v1'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(json) = json else {
        ensure!(
            !root.join("trader_instances").try_exists()?,
            "主库缺少实例登记信息"
        );
        return check_db(&db);
    };
    let registry: Registry = serde_json::from_str(&json)?;
    check_path(&root.join("trader_instances"), true)?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS ntrend_backup_v1;
        CREATE TABLE ntrend_backup_v1(path TEXT NOT NULL,part INTEGER NOT NULL,data BLOB NOT NULL,
        PRIMARY KEY(path,part)) WITHOUT ROWID;",
    )?;
    let mut refs = BTreeSet::new();
    for (id, item) in &registry.instances {
        ensure!(id == &item.id && valid_id(id), "无效交易实例编号");
        let account = registry
            .accounts
            .get(&item.account_id)
            .context("缺少实例账户")?;
        if account.kind == "ctp" {
            if let Some(reference) = &account.credential_ref {
                ensure!(valid_id(reference), "无效凭据引用");
                refs.insert(reference);
            } else {
                tracing::warn!("CTP 账户未引用本地凭据，需单独保管外置配置");
            }
        }
        add_instance(&tx, raw, root, id).with_context(|| format!("备份交易实例 {id} 失败"))?;
    }
    let cert = root.join("backup-recipient.pem");
    let mut sealed = 0;
    if cert.try_exists()? {
        check_path(&cert, false)?;
        for reference in refs {
            check_path(&root.join("ctp_credentials"), true)?;
            let name = format!("ctp_credentials/{reference}.json");
            let encrypted = seal(&root.join(&name), &cert)?;
            add_file(&tx, &format!("{name}.cms"), encrypted.as_slice())?;
            sealed += 1;
        }
    } else if !refs.is_empty() {
        tracing::warn!("未配置 backup-recipient.pem，本次快照未包含 CTP 凭据");
    }
    tx.commit()?;
    check_db(&db)?;
    tracing::info!(
        instances = registry.instances.len(),
        sealed,
        "实例快照与加密凭据校验完成"
    );
    Ok(())
}

#[cfg(test)]
#[path = "bundle_tests.rs"]
mod tests;
