//! SQLite schema versioning for ADI databases.

use crate::error::Result;
use rusqlite::Connection;

pub fn user_version(conn: &Connection) -> Result<u32> {
    let version: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok(version)
}

pub fn set_user_version(conn: &Connection, version: u32) -> Result<()> {
    conn.pragma_update(None, "user_version", version)?;
    Ok(())
}

pub fn migrate(
    conn: &Connection,
    target: u32,
    apply: impl Fn(&Connection, u32) -> Result<()>,
) -> Result<()> {
    let mut current = user_version(conn)?;
    while current < target {
        apply(conn, current + 1)?;
        current += 1;
        set_user_version(conn, current)?;
    }
    Ok(())
}
