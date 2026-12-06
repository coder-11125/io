//! `sql_query` — read-only SQL against a local SQLite database file.
//!
//! The file is opened read-only, `query_only` is switched on, and a statement
//! SQLite does not report as read-only is refused before it runs, so a query
//! cannot change the database. Only one statement is accepted, `ATTACH` is
//! refused (it would reach other files), and a query is interrupted after
//! [`QUERY_TIMEOUT`].

use super::{Tool, ToolInput, ToolOutput};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::time::Duration;

pub const DEFAULT_ROW_LIMIT: usize = 100;
pub const MAX_ROW_LIMIT: usize = 1000;
const MAX_CELL_CHARS: usize = 200;
const MAX_OUTPUT_BYTES: usize = 100 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

pub struct SqlQueryTool;

fn open(path: &Path) -> Result<Connection, String> {
    if !path.is_file() {
        return Err(format!("no such database file: {}", path.display()));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    conn.pragma_update(None, "query_only", true)
        .map_err(|e| format!("cannot open {} read-only: {e}", path.display()))?;
    Ok(conn)
}

fn cell(v: ValueRef<'_>) -> String {
    let text = match v {
        ValueRef::Null => return "NULL".into(),
        ValueRef::Integer(i) => return i.to_string(),
        ValueRef::Real(f) => return f.to_string(),
        ValueRef::Blob(b) => return format!("<blob {} bytes>", b.len()),
        ValueRef::Text(t) => String::from_utf8_lossy(t).replace(['\n', '\r', '\t'], " "),
    };
    match text.char_indices().nth(MAX_CELL_CHARS) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

/// Whether anything but whitespace and comments follows the first `;` that
/// is outside quotes and comments.
pub(crate) fn has_second_statement(sql: &str) -> bool {
    let b = sql.as_bytes();
    let mut i = 0;
    let mut ended = false;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                if ended {
                    return true;
                }
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
            }
            b'[' if !ended => {
                while i < b.len() && b[i] != b']' {
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b';' => ended = true,
            c if c.is_ascii_whitespace() => {}
            _ if ended => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// Run `sql` and render the rows as a `|`-separated table.
pub(crate) fn run_query(conn: &Connection, sql: &str, limit: usize) -> Result<String, String> {
    let lowered = sql.trim_start().to_ascii_lowercase();
    if lowered.starts_with("attach") || lowered.starts_with("detach") {
        return Err("ATTACH and DETACH are not allowed".into());
    }
    if has_second_statement(sql) {
        return Err("one statement per query".into());
    }
    // A watchdog interrupts the query once the time is up; finishing first
    // (dropping `_stop`) lets it go.
    let handle = conn.get_interrupt_handle();
    let (_stop, stopped) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(QUERY_TIMEOUT)
        {
            handle.interrupt();
        }
    });
    let mut stmt = conn.prepare(sql).map_err(|e| format!("SQL error: {e}"))?;
    if !stmt.readonly() {
        return Err(
            "only read-only statements (SELECT, read-only PRAGMA, EXPLAIN …) are allowed".into(),
        );
    }
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let n = names.len();
    let mut rows = stmt.query([]).map_err(|e| format!("SQL error: {e}"))?;
    let mut out = String::new();
    if n > 0 {
        out.push_str(&names.join(" | "));
        out.push('\n');
        out.push_str(
            &names
                .iter()
                .map(|c| "-".repeat(c.chars().count().max(3)))
                .collect::<Vec<_>>()
                .join("-|-"),
        );
        out.push('\n');
    }
    let mut count = 0;
    let mut more = false;
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::OperationInterrupted =>
            {
                return Err(format!(
                    "query interrupted after {}s",
                    QUERY_TIMEOUT.as_secs()
                ));
            }
            Err(e) => return Err(format!("SQL error: {e}")),
        };
        if count == limit {
            more = true;
            break;
        }
        let cells: Vec<String> = (0..n)
            .map(|i| row.get_ref(i).map(cell).unwrap_or_default())
            .collect();
        out.push_str(&cells.join(" | "));
        out.push('\n');
        count += 1;
        if out.len() > MAX_OUTPUT_BYTES {
            more = true;
            break;
        }
    }
    out.push_str(&format!(
        "({count} row{}{})",
        if count == 1 { "" } else { "s" },
        if more {
            ", more not shown — add LIMIT/WHERE or raise limit"
        } else {
            ""
        }
    ));
    Ok(out)
}

/// Every table and view with its `CREATE` statement.
pub(crate) fn schema(conn: &Connection) -> Result<String, String> {
    let mut stmt = conn
        .prepare(
            "SELECT type, name, sql FROM sqlite_master \
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY type, name",
        )
        .map_err(|e| format!("SQL error: {e}"))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|e| format!("SQL error: {e}"))?;
    let mut out = String::new();
    for row in rows {
        let (kind, name, sql) = row.map_err(|e| format!("SQL error: {e}"))?;
        let count = if kind == "table" {
            conn.query_row(
                &format!("SELECT count(*) FROM \"{}\"", name.replace('"', "\"\"")),
                [],
                |r| r.get::<_, i64>(0),
            )
            .map(|c| format!(" — {c} rows"))
            .unwrap_or_default()
        } else {
            String::new()
        };
        out.push_str(&format!(
            "-- {kind} {name}{count}\n{};\n\n",
            sql.unwrap_or_default()
        ));
    }
    if out.is_empty() {
        out.push_str("(no tables)");
    }
    Ok(out.trim_end().to_string())
}

#[async_trait::async_trait]
impl Tool for SqlQueryTool {
    fn name(&self) -> &str {
        "sql_query"
    }

    fn description(&self) -> &str {
        "Run a read-only SQL query against a local SQLite database file and get the rows as a \
         table. Leave out `query` to see the schema (tables, views, row counts). Only one \
         read-only statement; the database is opened read-only. `limit` caps the rows \
         (default 100, at most 1000)."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the SQLite database file" },
                "query": { "type": "string", "description": "One read-only SQL statement; omit for the schema" },
                "limit": { "type": "integer", "description": "Most rows to return (default 100, max 1000)" }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, input: ToolInput) -> ToolOutput {
        let Some(path) = input.args.get("path").and_then(|v| v.as_str()) else {
            return ToolOutput::err("missing required argument: path");
        };
        let path = match super::resolve_safe_path(path) {
            Ok(p) => p,
            Err(e) => return ToolOutput::err(e),
        };
        let query = input
            .args
            .get("query")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_string);
        let limit = input
            .args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map_or(DEFAULT_ROW_LIMIT, |n| (n as usize).clamp(1, MAX_ROW_LIMIT));
        let result = tokio::task::spawn_blocking(move || {
            let conn = open(&path)?;
            match query {
                Some(q) => run_query(&conn, &q, limit),
                None => schema(&conn),
            }
        })
        .await;
        match result {
            Ok(Ok(text)) => ToolOutput::ok(text),
            Ok(Err(e)) => ToolOutput::err(e),
            Err(e) => ToolOutput::err(format!("query failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("io_sql_{}.db", uuid::Uuid::new_v4()));
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, note TEXT);
             INSERT INTO users (name, note) VALUES ('ada', NULL), ('linus', 'line1\nline2');
             CREATE VIEW names AS SELECT name FROM users;",
        )
        .unwrap();
        path
    }

    fn input(args: serde_json::Value) -> ToolInput {
        ToolInput {
            name: "sql_query".into(),
            args: args
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    #[tokio::test]
    async fn selects_come_back_as_a_table() {
        let path = db();
        let out = SqlQueryTool
            .execute(input(serde_json::json!({
                "path": path.to_str().unwrap(),
                "query": "SELECT id, name, note FROM users ORDER BY id"
            })))
            .await;
        assert!(out.success, "{}", out.data);
        assert!(out.data.starts_with("id | name | note\n"), "{}", out.data);
        assert!(out.data.contains("1 | ada | NULL"));
        assert!(out.data.contains("2 | linus | line1 line2"));
        assert!(out.data.ends_with("(2 rows)"));
    }

    #[tokio::test]
    async fn writes_and_attach_are_refused() {
        let path = db();
        for q in [
            "DELETE FROM users",
            "INSERT INTO users (name) VALUES ('x')",
            "DROP TABLE users",
            "ATTACH DATABASE '/tmp/x.db' AS x",
            "SELECT 1; DELETE FROM users",
        ] {
            let out = SqlQueryTool
                .execute(input(
                    serde_json::json!({"path": path.to_str().unwrap(), "query": q}),
                ))
                .await;
            assert!(!out.success, "{q} should be refused");
        }
        let conn = Connection::open(&path).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM users", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn a_second_statement_is_spotted_outside_quotes_and_comments() {
        assert!(has_second_statement("SELECT 1; DELETE FROM t"));
        assert!(!has_second_statement("SELECT 1;  -- done\n"));
        assert!(!has_second_statement("SELECT 'a;b', \"c;\" FROM t /* ; */"));
        assert!(!has_second_statement("SELECT 1"));
    }

    #[tokio::test]
    async fn the_schema_and_limits() {
        let path = db();
        let out = SqlQueryTool
            .execute(input(serde_json::json!({"path": path.to_str().unwrap()})))
            .await;
        assert!(out.data.contains("-- table users — 2 rows"), "{}", out.data);
        assert!(out.data.contains("-- view names"));
        let out = SqlQueryTool
            .execute(input(serde_json::json!({
                "path": path.to_str().unwrap(), "query": "SELECT * FROM users", "limit": 1
            })))
            .await;
        assert!(out.data.contains("(1 row, more not shown"), "{}", out.data);
        let missing = SqlQueryTool
            .execute(input(serde_json::json!({"path": "/nonexistent/x.db"})))
            .await;
        assert!(!missing.success);
    }
}
