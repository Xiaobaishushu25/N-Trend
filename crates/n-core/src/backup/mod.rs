//! Consistent SQLite database snapshot and backup generator.

use anyhow::{anyhow, Context, Result};
use flate2::write::GzEncoder;
use flate2::Compression;
use sea_orm::{ConnectionTrait, DatabaseConnection};

mod bundle;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;

pub static BACKUP_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Debug, Clone)]
pub struct SnapshotResult {
    pub file_path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
}

fn cleanup_raw_sqlite_artifacts(path: &Path) {
    let _ = std::fs::remove_file(path);
    let path_str = path.to_string_lossy();
    let _ = std::fs::remove_file(format!("{path_str}-journal"));
    let _ = std::fs::remove_file(format!("{path_str}-shm"));
    let _ = std::fs::remove_file(format!("{path_str}-wal"));
}

fn cleanup_stale_temp_snapshots(temp_dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(temp_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with("ntrend-snapshot-") {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
}

pub async fn generate_database_snapshot(
    db: &DatabaseConnection,
    data_dir: &Path,
    temp_dir: &Path,
) -> Result<SnapshotResult> {
    let _guard = match BACKUP_LOCK.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            return Err(anyhow!(
                "服务端当前已有数据库快照生成任务正在执行，请勿重复请求"
            ));
        }
    };
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(temp_dir)
        .context("创建快照临时目录失败")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(temp_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    cleanup_stale_temp_snapshots(temp_dir);

    let unique_id = uuid::Uuid::new_v4().to_string();
    let raw_temp_path = temp_dir.join(format!("ntrend-snapshot-{unique_id}.sqlite"));
    let gz_temp_path = temp_dir.join(format!("ntrend-snapshot-{unique_id}.sqlite.gz"));

    let raw_path_str = raw_temp_path.to_string_lossy().replace('\\', "/");
    let quoted = raw_path_str.replace('\'', "''");
    let vacuum_sql = format!("VACUUM INTO '{quoted}'");

    tracing::info!(
        "📦 开始执行 SQLite VACUUM INTO 生成数据库快照: {}",
        raw_path_str
    );
    if let Err(e) = db.execute_unprepared(&vacuum_sql).await {
        cleanup_raw_sqlite_artifacts(&raw_temp_path);
        return Err(anyhow!("VACUUM INTO 执行失败: {e}"));
    }

    let root = data_dir.to_owned();
    // 压缩为 gzip 并单趟同步计算 SHA-256，放入 spawn_blocking 避免阻塞 Tokio 异步工作线程
    tracing::info!("🗜️ 正在压缩快照为 gzip 格式: {}", gz_temp_path.display());
    let raw_path_clone = raw_temp_path.clone();
    let gz_path_clone = gz_temp_path.clone();

    let (total_size, sha256_hex) = tokio::task::spawn_blocking(move || -> Result<(u64, String)> {
        struct HashingWriter<W: Write> {
            inner: W,
            hasher: Sha256,
            bytes_written: u64,
        }

        impl<W: Write> Write for HashingWriter<W> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let n = self.inner.write(buf)?;
                self.hasher.update(&buf[..n]);
                self.bytes_written += n as u64;
                Ok(n)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                self.inner.flush()
            }
        }

        bundle::append_and_check(&raw_path_clone, &root)?;
        let mut raw_file = File::open(&raw_path_clone).context("读取未压缩快照失败")?;
        let gz_file = File::create(&gz_path_clone).context("创建 gzip 文件失败")?;

        let hashing_writer = HashingWriter {
            inner: gz_file,
            hasher: Sha256::new(),
            bytes_written: 0,
        };

        // 使用 Compression::fast() 提高压缩吞吐量，将 CPU 耗时降低 3~5 倍
        let mut encoder = GzEncoder::new(hashing_writer, Compression::fast());
        let mut buffer = [0u8; 128 * 1024];

        loop {
            let bytes_read = raw_file.read(&mut buffer)?;
            if bytes_read == 0 {
                break;
            }
            encoder.write_all(&buffer[..bytes_read])?;
        }
        let hashing_writer = encoder.finish().context("gzip 压缩完成写入失败")?;
        hashing_writer
            .inner
            .sync_all()
            .context("同步压缩快照失败")?;
        let sha256_hex = format!("{:x}", hashing_writer.hasher.finalize());
        let total_size = hashing_writer.bytes_written;

        // 成功压缩后删除未压缩的原始 sqlite 文件及其关联 shm/wal 副本
        cleanup_raw_sqlite_artifacts(&raw_path_clone);

        Ok((total_size, sha256_hex))
    })
    .await
    .map_err(|e| {
        cleanup_raw_sqlite_artifacts(&raw_temp_path);
        let _ = std::fs::remove_file(&gz_temp_path);
        anyhow!("快照压缩任务执行失败: {e}")
    })?
    .map_err(|e| {
        cleanup_raw_sqlite_artifacts(&raw_temp_path);
        let _ = std::fs::remove_file(&gz_temp_path);
        e
    })?;

    tracing::info!(
        "✅ 数据库一致性备份快照就绪 | 大小: {} 字节 | SHA-256: {}",
        total_size,
        sha256_hex
    );

    Ok(SnapshotResult {
        file_path: gz_temp_path,
        sha256: sha256_hex,
        size_bytes: total_size,
    })
}
