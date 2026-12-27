//! Daily database backup, following Notebook-Flask's `modules/backup.py`
//! and the same `ENABLE_SCHEDULER` and `DB_BACKUP_PATH` settings.

use std::{env, path::{Path, PathBuf}, time::Duration};

use crate::database;

const RUN_AT: i32 = 2 * 60 * 60;
const DAY: i32 = 24 * 60 * 60;

fn enabled() -> bool {
    env::var("ENABLE_SCHEDULER").map_or(true, |v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn target() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = env::var("DB_BACKUP_PATH").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "backups/NotebookRust.bak".to_owned());
    root.join(path.trim().replace('/', "\\"))
}

fn seconds_until_run(since_midnight: i32) -> i32 {
    let wait = RUN_AT - since_midnight;
    if wait > 0 { wait } else { wait + DAY }
}

/// The database must be on this computer, so its clock is the local time.
async fn next_run() -> Result<i32, String> {
    let mut db = database::connect_test_database().await?;
    let row = db.simple_query("SELECT DATEDIFF(second,CAST(CAST(SYSDATETIME() AS date) AS datetime2),SYSDATETIME())").await.map_err(|e| e.to_string())?
        .into_row().await.map_err(|e| e.to_string())?;
    row.and_then(|r| r.get::<i32, _>(0)).map(seconds_until_run).ok_or_else(|| "no time from SQL Server".to_owned())
}

/// Replaces the last backup only after the new one is complete.
pub async fn run_once() -> Result<PathBuf, String> {
    let path = target();
    let fresh = path.with_extension("new.bak");
    if let Some(folder) = path.parent() { tokio::fs::create_dir_all(folder).await.map_err(|e| format!("{}: {e}", folder.display()))?; }
    let file = fresh.to_string_lossy().into_owned();
    let mut db = database::connect_test_database().await?;
    // CHECKSUM makes a damaged page fail the backup. RESTORE VERIFYONLY would need CREATE DATABASE permission.
    db.execute("DECLARE @name sysname=DB_NAME(); BACKUP DATABASE @name TO DISK=@P1 WITH INIT,FORMAT,CHECKSUM", &[&file]).await.map_err(|e| e.to_string())?;
    tokio::fs::rename(&fresh, &path).await.map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

pub async fn run_and_report() -> bool {
    match run_once().await {
        Ok(path) => { println!("Database backup finished: {}", path.display()); true }
        Err(error) => { eprintln!("Database backup FAILED: {error}"); false }
    }
}

pub async fn run_daily() {
    if !enabled() { println!("Daily database backup: off (ENABLE_SCHEDULER)"); return; }
    println!("Daily database backup: 02:00 to {}", target().display());
    loop {
        // Checked again at least every ten minutes, so sleep mode or a changed clock does not shift it.
        match next_run().await {
            Ok(wait) if wait <= 600 => {
                tokio::time::sleep(Duration::from_secs(wait as u64 + 1)).await;
                run_and_report().await;
            }
            Ok(_) => tokio::time::sleep(Duration::from_secs(590)).await,
            Err(error) => { eprintln!("backup schedule: {error}"); tokio::time::sleep(Duration::from_secs(60)).await; }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_run_is_always_two_in_the_morning() {
        assert_eq!(seconds_until_run(0), 7200);
        assert_eq!(seconds_until_run(7199), 1);
        assert_eq!(seconds_until_run(7200), DAY);
        assert_eq!(seconds_until_run(7201), DAY - 1);
        assert_eq!(seconds_until_run(DAY - 1), 7201);
    }
}
