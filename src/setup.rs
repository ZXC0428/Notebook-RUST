//! `--init-database`: tables and the first administrator for a new computer.

use rand::{distr::Alphanumeric, Rng};

use crate::database;

const SCHEMA: &str = include_str!("../deploy/database/schema.sql");

pub enum Outcome { Created { account: String, password: String }, AlreadyThere }

async fn init(account: &str) -> Result<Outcome, String> {
    let account = account.trim();
    if account.is_empty() || account.chars().count() > 100 { return Err("管理員帳號不可空白，且最多 100 個字".to_owned()); }
    let mut db = database::connect_test_database().await?;
    let row = db.simple_query("SELECT (SELECT COUNT(*) FROM sys.tables WHERE is_ms_shipped=0),CONVERT(nvarchar(128),DATABASEPROPERTYEX(DB_NAME(),'Collation'))").await.map_err(|e| e.to_string())?
        .into_row().await.map_err(|e| e.to_string())?.ok_or("SQL Server 沒有回應")?;
    if row.get::<i32, _>(0) != Some(0) { return Ok(Outcome::AlreadyThere); }
    // Operation logs are stored as varchar, which loses Chinese under other collations.
    let collation = row.get::<&str, _>(1).unwrap_or("");
    if !collation.starts_with("Chinese_Taiwan") {
        return Err(format!("資料庫的定序是 {collation}，會讓日誌的中文變成問號。請刪除這個空的資料庫，照架設步驟用 COLLATE Chinese_Taiwan_Stroke_CI_AS 重新建立。"));
    }
    let password: String = rand::rng().sample_iter(Alphanumeric).take(16).map(char::from).collect();
    let hash = notebook_rust::password::generate_password_hash(&password);
    // One batch: either the whole database is ready or it stays empty.
    let batch = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;\n{SCHEMA}\n\
         INSERT INTO dbo.Users (UserID,Name,[Password],Position) VALUES (N'{}',N'系統管理者',N'{}',N'Admin');\nCOMMIT TRANSACTION;",
        account.replace('\'', "''"), hash.replace('\'', "''"));
    db.simple_query(batch).await.map_err(|e| e.to_string())?.into_results().await.map_err(|e| e.to_string())?;
    Ok(Outcome::Created { account: account.to_owned(), password })
}

/// Exit codes: 0 created, 3 already has tables, 1 failed.
pub async fn run(account: &str) -> i32 {
    match init(account).await {
        Ok(Outcome::Created { account, password }) => {
            println!("資料庫已建立完成。\n第一個管理員帳號：{account}\n初始密碼：{password}\n這組密碼只會顯示這一次，請先記下來，登入後立刻到「個人資訊」修改。");
            0
        }
        Ok(Outcome::AlreadyThere) => { println!("資料庫已經有資料表，沒有做任何變更。"); 3 }
        Err(error) => { eprintln!("建立資料庫失敗：{error}"); 1 }
    }
}
