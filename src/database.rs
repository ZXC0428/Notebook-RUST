use std::{env, net::ToSocketAddrs};
use tiberius::{Client, Config};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub type SqlClient = Client<Compat<TcpStream>>;

/// Only this program's own database, never Notebook-Flask's `Hospital`.
/// `NotebookRustTest` is its name before the test phase ended.
fn is_allowed(database: &str) -> bool { matches!(database, "NotebookRust" | "NotebookRustTest") }

pub async fn connect_test_database() -> Result<SqlClient, String> {
    let ado = env::var("NOTEBOOK_RUST_DATABASE_URL")
        .map_err(|_| "NOTEBOOK_RUST_DATABASE_URL is not configured".to_owned())?;
    let config = Config::from_ado_string(&ado).map_err(|e| format!("Invalid SQL Server connection settings: {e}"))?;
    let addr = config.get_addr();
    let local = addr.starts_with("localhost:")
        || addr.starts_with("127.0.0.1:")
        || addr.starts_with("[::1]:")
        || addr.starts_with(".:" );
    // Another computer must be chosen on purpose, not by a mistyped address.
    if !local && !crate::setting_on("NOTEBOOK_RUST_ALLOW_REMOTE_DATABASE") {
        return Err("SQL Server is on another computer; set NOTEBOOK_RUST_ALLOW_REMOTE_DATABASE=true to allow it".to_owned());
    }
    let socket_addr = addr
        .to_socket_addrs()
        .map_err(|e| format!("Cannot resolve local SQL Server: {e}"))?
        .next()
        .ok_or_else(|| "Local SQL Server address did not resolve".to_owned())?;
    let tcp = TcpStream::connect(socket_addr)
        .await
        .map_err(|e| format!("Cannot connect to local SQL Server: {e}"))?;
    tcp.set_nodelay(true)
        .map_err(|e| format!("Cannot configure SQL Server socket: {e}"))?;
    let mut client = Client::connect(config, tcp.compat_write())
        .await
        .map_err(|e| format!("SQL Server authentication failed: {e}"))?;
    let result = client
        .simple_query("SELECT DB_NAME() AS database_name")
        .await
        .map_err(|e| format!("SQL Server query failed: {e}"))?
        .into_first_result()
        .await
        .map_err(|e| format!("Cannot read SQL Server database name: {e}"))?;
    let database = result
        .first()
        .and_then(|row| row.get::<&str, _>("database_name"))
        .ok_or_else(|| "SQL Server did not return a database name".to_owned())?;
    if !is_allowed(database) {
        return Err("Notebook-RUST only uses a database named NotebookRust".to_owned());
    }
    Ok(client)
}

pub async fn check_notebook_rust_test_db() -> Result<(), String> {
    let _client = connect_test_database().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_flask_database_is_refused() {
        assert!(super::is_allowed("NotebookRust") && super::is_allowed("NotebookRustTest"));
        assert!(!super::is_allowed("Hospital") && !super::is_allowed("Hospital_data") && !super::is_allowed("master"));
    }
}
