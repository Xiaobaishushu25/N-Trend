use chrono::{NaiveDateTime, Utc};
use n_protocol::{BACKUP_KEEP, BACKUP_STAMP};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock};

use super::remote_api::RemoteApiClient;

fn parse_stamp(value: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value, BACKUP_STAMP)
        .ok()
        .filter(|t| t.format(BACKUP_STAMP).to_string() == value)
}

fn file_stamp(path: &Path) -> Option<NaiveDateTime> {
    let name = path.file_name()?.to_str()?;
    parse_stamp(name.strip_prefix("ntrend-")?.strip_suffix(".sqlite.gz")?)
}

fn known_stamps(files: &[PathBuf]) -> String {
    files
        .iter()
        .rev()
        .filter_map(|p| file_stamp(p))
        .take(BACKUP_KEEP)
        .map(|t| t.format(BACKUP_STAMP).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupStatus {
    pub last_backup_date: Option<String>,
    pub backup_count: usize,
    pub last_error: Option<String>,
    pub running: bool,
    pub backup_dir: String,
}

pub struct BackupScheduler {
    app: AppHandle,
    api: Arc<RemoteApiClient>,
    backup_dir: PathBuf,
    last_error: RwLock<Option<String>>,
    is_running: Mutex<()>,
}

impl BackupScheduler {
    pub fn new(app: AppHandle, api: Arc<RemoteApiClient>, data_dir: &Path) -> Arc<Self> {
        let backup_dir = data_dir.join("backups");
        let _ = std::fs::create_dir_all(&backup_dir);

        let scheduler = Arc::new(Self {
            app,
            api,
            backup_dir,
            last_error: RwLock::new(None),
            is_running: Mutex::new(()),
        });

        // Spawn background check loop
        let bg = scheduler.clone();
        tauri::async_runtime::spawn(async move {
            bg.run_loop().await;
        });

        scheduler
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.backup_dir.clone()
    }

    pub async fn get_status(&self) -> BackupStatus {
        let files = list_backup_files(&self.backup_dir);
        BackupStatus {
            last_backup_date: files
                .last()
                .and_then(|p| file_stamp(p))
                .map(|t| t.date().to_string()),
            backup_count: files.len(),
            backup_dir: self.backup_dir.to_string_lossy().to_string(),
            last_error: self.last_error.read().await.clone(),
            running: self.is_running.try_lock().is_err(),
        }
    }

    pub async fn trigger_backup_now(&self) -> Result<String, String> {
        self.run_backup(false)
            .await?
            .ok_or_else(|| "服务端未返回手动快照".to_owned())
    }

    async fn run_backup(&self, automatic: bool) -> Result<Option<String>, String> {
        let _guard = match self.is_running.try_lock() {
            Ok(g) => g,
            Err(_) => {
                tracing::warn!("⚠️ 数据库备份任务已在执行中，忽略重复触发");
                return Err("数据库备份任务已在执行中，请勿重复触发".to_string());
            }
        };

        let result = self.do_backup_now(automatic).await;
        *self.last_error.write().await = result.as_ref().err().cloned();
        match &result {
            Ok(Some(filename)) => {
                tracing::info!(automatic, "备份成功已保存: {}", filename);
                let _ = self.app.emit("backup-completed", filename);
            }
            Ok(None) => {}
            Err(e) => tracing::error!(automatic, "数据库备份失败: {e}"),
        }
        result
    }

    async fn do_backup_now(&self, automatic: bool) -> Result<Option<String>, String> {
        let known = automatic.then(|| known_stamps(&list_backup_files(&self.backup_dir)));
        let Some((response, expected_sha)) = self
            .api
            .download_database_backup(known.as_deref())
            .await
            .map_err(|e| e.message)?
        else {
            return Ok(None);
        };

        save_backup(&self.backup_dir, response, &expected_sha, automatic)
            .await
            .map(Some)
    }

    async fn run_loop(&self) {
        // Avoid competing with authentication, chart initialization and review.
        tokio::time::sleep(Duration::from_secs(180)).await;
        let mut retry = 0;
        loop {
            let now = Utc::now();
            let delay = if n_protocol::backup_transfer_window(now, true) {
                match self.run_backup(true).await {
                    Ok(downloaded) => {
                        retry = 0;
                        // Give a freshly published daily backup priority and fetch
                        // older missing days one at a time while the PC stays open.
                        if downloaded.is_some() {
                            60
                        } else {
                            300
                        }
                    }
                    Err(_) => {
                        let delay = [60, 300, 900][retry];
                        retry = (retry + 1).min(2);
                        delay
                    }
                }
            } else {
                retry = 0;
                60
            };
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    }
}

fn list_backup_files(backup_dir: &Path) -> Vec<PathBuf> {
    let mut list = Vec::new();
    if let Ok(entries) = std::fs::read_dir(backup_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if file_stamp(&path).is_some()
                && entry.file_type().is_ok_and(|t| t.is_file())
                && entry.metadata().is_ok_and(|m| m.len() > 0)
            {
                list.push(path);
            }
        }
    }
    list.sort();
    list
}

async fn save_backup(
    backup_dir: &Path,
    response: reqwest::Response,
    expected_sha: &str,
    automatic: bool,
) -> Result<String, String> {
    // A delayed copy keeps its original Shanghai timestamp. Never use a
    // response header directly as a file name.
    let stamp = if automatic {
        response
            .headers()
            .get("X-Backup-Stamp")
            .and_then(|h| h.to_str().ok())
            .and_then(parse_stamp)
            .ok_or("服务端未提供有效的快照生成时间，请检查服务端版本")?
    } else {
        (Utc::now() + chrono::Duration::hours(8)).naive_utc()
    };
    let filename = format!("ntrend-{}.sqlite.gz", stamp.format(BACKUP_STAMP));
    tokio::fs::create_dir_all(backup_dir)
        .await
        .map_err(|e| e.to_string())?;
    let part_path = backup_dir.join(format!("{filename}.part"));
    let target_path = backup_dir.join(&filename);
    let sha_path = backup_dir.join(format!("{filename}.sha256"));

    if target_path.exists() {
        return Err("同一时间的备份文件已存在，已保留原文件".to_owned());
    }
    if let Err(error) = write_backup(response, expected_sha, &part_path).await {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(error);
    }
    if let Err(error) = tokio::fs::write(&sha_path, format!("{expected_sha}  {filename}\n")).await {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(format!("写入校验文件失败: {error}"));
    }
    if let Err(error) = tokio::fs::rename(&part_path, &target_path).await {
        let _ = tokio::fs::remove_file(&part_path).await;
        let _ = tokio::fs::remove_file(&sha_path).await;
        return Err(format!("保存备份文件失败: {error}"));
    }

    // Prune older backups
    prune_old_backups(backup_dir);

    tracing::info!(
        "📁 备份文件已持久化: {} (SHA256: {})",
        target_path.display(),
        expected_sha
    );
    Ok(filename)
}

fn prune_old_backups(backup_dir: &Path) {
    let files = list_backup_files(backup_dir);
    if files.len() > BACKUP_KEEP {
        let to_remove = files.len() - BACKUP_KEEP;
        for file in &files[0..to_remove] {
            if let Err(error) = std::fs::remove_file(file) {
                tracing::warn!(%error, "清理旧备份失败");
                continue;
            }
            let _ = std::fs::remove_file(file.with_extension("gz.sha256"));
            tracing::info!("🗑️ 清理旧备份文件: {}", file.display());
        }
    }
}

async fn write_backup(
    mut response: reqwest::Response,
    expected_sha: &str,
    path: &Path,
) -> Result<(), String> {
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|e| format!("创建临时备份失败: {e}"))?;
    let mut hasher = Sha256::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("读取备份流失败: {e}"))?
    {
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入临时备份失败: {e}"))?;
    }
    file.flush()
        .await
        .map_err(|e| format!("写入备份尾部失败: {e}"))?;
    let actual_sha = format!("{:x}", hasher.finalize());
    if !actual_sha.eq_ignore_ascii_case(expected_sha) {
        return Err(format!(
            "备份 SHA-256 校验失败，预期 {expected_sha}，实际 {actual_sha}"
        ));
    }
    file.sync_all()
        .await
        .map_err(|e| format!("同步备份文件失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delayed_download_keeps_snapshot_date_and_prunes_only_after_verification() {
        let root = std::env::temp_dir().join(format!(
            "ntrend-pc-backup-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir(&root).unwrap();
        let response = |stamp: &str| -> reqwest::Response {
            tauri::http::Response::builder()
                .header("X-Backup-Stamp", stamp)
                .body(reqwest::Body::from("backup bytes"))
                .unwrap()
                .into()
        };
        let sha = format!("{:x}", Sha256::digest(b"backup bytes"));
        for stamp in [
            "2026-12-21-163000",
            "2026-12-23-163000",
            "2026-12-22-122604",
        ] {
            save_backup(&root, response(stamp), &sha, true)
                .await
                .unwrap();
        }
        let known = || known_stamps(&list_backup_files(&root));
        let before = known();
        assert_eq!(before, "2026-12-23-163000,2026-12-22-122604");
        let stamp = "2026-12-24-163000";
        assert!(save_backup(&root, response(stamp), "wrong", true)
            .await
            .is_err());
        assert!(save_backup(&root, response("../invalid"), &sha, true)
            .await
            .is_err());
        assert_eq!(known(), before);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 4);
        let filename = save_backup(&root, response(stamp), &sha, true)
            .await
            .unwrap();
        assert_eq!(filename, "ntrend-2026-12-24-163000.sqlite.gz");
        assert!(save_backup(&root, response(stamp), &sha, true)
            .await
            .is_err());
        assert_eq!(std::fs::read(root.join(filename)).unwrap(), b"backup bytes");
        assert_eq!(known(), "2026-12-24-163000,2026-12-23-163000");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 4);
        let root = root.canonicalize().unwrap();
        assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        std::fs::remove_dir_all(root).unwrap();
    }
}
