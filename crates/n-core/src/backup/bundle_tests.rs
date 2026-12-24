use super::*;
use std::path::PathBuf;
use std::process::Command;

struct Fixture {
    root: PathBuf,
    raw: PathBuf,
    live: Option<Connection>,
}
impl Fixture {
    fn create() -> Self {
        let root = std::env::temp_dir().join(format!("ntrend-bundle-{}", uuid::Uuid::new_v4()));
        let dir = root.join("trader_instances/default");
        fs::create_dir_all(&dir).unwrap();
        let raw = root.join("snapshot.sqlite");
        let db = Connection::open(&raw).unwrap();
        db.execute_batch(r#"CREATE TABLE settings(key TEXT PRIMARY KEY,value TEXT);
            INSERT INTO settings VALUES('trader_instance_registry_v1',
            '{"instances":{"default":{"id":"default","account_id":"a"}},"accounts":{"a":{"kind":"ctp","credential_ref":"test"}}}');"#).unwrap();
        for name in ["migration_complete.json", "trader_config.json"] {
            fs::write(dir.join(name), "{}").unwrap();
        }
        fs::write(
            dir.join("trader_execution.json"),
            r#"{"execution_storage_version":1,"store_id":"wal-test","orders":null}"#,
        )
        .unwrap();
        fs::create_dir(root.join("ctp_credentials")).unwrap();
        fs::write(
            root.join("ctp_credentials/test.json"),
            r#"{"Password":"synthetic-test-only"}"#,
        )
        .unwrap();
        fs::write(root.join("ctp_credentials/stale.json"), "unreferenced").unwrap();
        let live = Connection::open(dir.join("trader_execution.sqlite3")).unwrap();
        live.execute_batch(
            "PRAGMA journal_mode=WAL;PRAGMA wal_autocheckpoint=0;
          CREATE TABLE execution_meta(id INTEGER PRIMARY KEY,version INTEGER,store_id TEXT);
          INSERT INTO execution_meta VALUES(1,1,'wal-test');
          CREATE TABLE orders(payload BLOB); INSERT INTO orders VALUES(zeroblob(600000));",
        )
        .unwrap();
        Self {
            root,
            raw,
            live: Some(live),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.live.take());
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn includes_committed_wal_and_refuses_incomplete_stores() {
    let f = Fixture::create();
    let live = f.live.as_ref().unwrap();
    live.execute_batch("BEGIN; INSERT INTO orders VALUES(zeroblob(3));")
        .unwrap();
    append_and_check(&f.raw, &f.root).unwrap();
    let db = Connection::open(&f.raw).unwrap();
    let mut stmt = db
        .prepare("SELECT data FROM ntrend_backup_v1 WHERE path LIKE '%.sqlite3' ORDER BY part")
        .unwrap();
    let blocks: Vec<Vec<u8>> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(blocks.len() >= 3);
    let copy = f.root.join("verify.db");
    fs::write(&copy, blocks.concat()).unwrap();
    assert_eq!(
        Connection::open(copy)
            .unwrap()
            .query_row("SELECT count(*) FROM orders", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM ntrend_backup_v1 WHERE path LIKE 'ctp_credentials/%'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert!(!String::from_utf8_lossy(&fs::read(&f.raw).unwrap()).contains("synthetic-test-only"));
    live.execute_batch("ROLLBACK; UPDATE execution_meta SET store_id='other';")
        .unwrap();
    assert!(append_and_check(&f.raw, &f.root).is_err());
    live.execute_batch("UPDATE execution_meta SET store_id='wal-test';")
        .unwrap();
    fs::write(f.root.join("backup-recipient.pem"), "invalid").unwrap();
    assert!(append_and_check(&f.raw, &f.root).is_err());
    assert!(!f.raw.with_extension("instance.tmp").exists());
    assert!(!valid_id("../invalid"));
}

#[test]
#[ignore = "requires OpenSSL 3 and Python 3 on PATH"]
fn encrypted_snapshot_round_trip() {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let f = Fixture::create();
    let key = f.root.join("offline-key.pem");
    let cert = f.root.join("backup-recipient.pem");
    let conf = f.root.join("openssl.cnf");
    fs::write(&conf, "[req]\ndistinguished_name=dn\n[dn]\n").unwrap();
    let output = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=test",
            "-config",
        ])
        .arg(conf)
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(cert)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    append_and_check(&f.raw, &f.root).unwrap();
    let raw = fs::read(&f.raw).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("synthetic-test-only"));
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&raw).unwrap();
    let bytes = gzip.finish().unwrap();
    let archive = f
        .root
        .join(format!("test-{:x}.sqlite.gz", Sha256::digest(&bytes)));
    fs::write(&archive, bytes).unwrap();
    let target = f.root.join("out");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/deploy/restore_backup.py");
    let restore = |key: &Path| {
        Command::new("python")
            .arg(&script)
            .arg(&archive)
            .arg(&target)
            .arg("--key")
            .arg(key)
            .output()
            .unwrap()
    };
    assert!(!restore(&f.root.join("missing.key")).status.success());
    assert!(!target.exists());
    let result = restore(&key);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read(target.join("ctp_credentials/test.json")).unwrap(),
        fs::read(f.root.join("ctp_credentials/test.json")).unwrap()
    );
    assert!(!target.join("ctp_credentials/stale.json").exists());
    assert!(target
        .join("trader_instances/default/trader_execution.sqlite3")
        .exists());
    assert!(!restore(&key).status.success());
    assert_eq!(
        Connection::open(target.join("ntrend.db"))
            .unwrap()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name='ntrend_backup_v1'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}
