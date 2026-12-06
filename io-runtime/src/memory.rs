use crate::types::{Session, SessionId};
use rusqlite::Connection;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

/// SQLite-backed session persistence.
///
/// Each session is stored as a single JSON blob — the one source of truth.
/// A full-text index (`turns_fts`, FTS5) over each turn's prompt and reply
/// backs [`SessionStore::search`]; it is updated on every save (new turns
/// appended, the whole session re-indexed when turns were removed) and
/// filled in once for sessions saved before it existed.
/// The store holds one shared connection behind a mutex; saves run on the
/// blocking thread pool so they never stall the async runtime mid-stream.
#[derive(Clone)]
pub struct SessionStore {
    conn: Arc<Mutex<Connection>>,
}

impl SessionStore {
    pub fn new() -> anyhow::Result<Self> {
        Self::with_path(Self::default_path()?)
    }

    pub fn with_path(path: PathBuf) -> anyhow::Result<Self> {
        let conn = Connection::open(&path)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.initialize_db()?;
        Ok(store)
    }

    fn default_path() -> anyhow::Result<PathBuf> {
        let base = dirs::data_dir()
            .map(|d| d.join("io"))
            .unwrap_or_else(|| PathBuf::from("~/.local/share/io"));
        std::fs::create_dir_all(&base)?;
        Ok(base.join("sessions.db"))
    }

    fn initialize_db(&self) -> anyhow::Result<()> {
        self.conn.lock().unwrap().execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                data TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at);

            -- Legacy table: duplicated every turn as a separate row but was
            -- never read back (sessions.data embeds the turns). Drop it.
            DROP TABLE IF EXISTS turns;

            CREATE VIRTUAL TABLE IF NOT EXISTS turns_fts USING fts5(
                session_id UNINDEXED,
                turn UNINDEXED,
                role UNINDEXED,
                text,
                tokenize = 'unicode61 remove_diacritics 2'
            );
            -- How far each session is indexed: turn count and the last
            -- indexed turn's id (a mismatch means turns were removed).
            CREATE TABLE IF NOT EXISTS fts_state (
                session_id TEXT PRIMARY KEY,
                indexed INTEGER NOT NULL,
                last_turn TEXT
            );",
        )?;
        self.backfill_index()?;
        Ok(())
    }

    /// Index every session the full-text index doesn't know yet.
    fn backfill_index(&self) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let missing: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT data FROM sessions WHERE id NOT IN (SELECT session_id FROM fts_state)",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<_, _>>()?
        };
        if missing.is_empty() {
            return Ok(());
        }
        let tx = conn.transaction()?;
        for data in missing {
            if let Ok(session) = serde_json::from_str::<Session>(&data) {
                index_session(&tx, &session)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub async fn save_session(&self, session: &Session) -> anyhow::Result<()> {
        let id = session.id.to_string();
        let data = serde_json::to_string(session)?;
        let created = session.created_at.to_rfc3339();
        let updated = session.updated_at.to_rfc3339();

        let conn = self.conn.clone();
        let session = session.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let mut conn = conn.lock().unwrap();
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT OR REPLACE INTO sessions (id, data, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![id, data, created, updated],
            )?;
            index_session(&tx, &session)?;
            tx.commit()?;
            Ok(())
        })
        .await??;
        Ok(())
    }

    /// Turns whose prompt or reply contains every word of `query` (the last
    /// word also as a prefix), best matches first, across all sessions.
    pub fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        let Some(expr) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT f.session_id, f.turn, f.role,
                    snippet(turns_fts, 3, char(1), char(2), '…', 16),
                    s.updated_at,
                    json_extract(s.data, '$.metadata.name'),
                    json_extract(s.data, '$.turns[0].user_message')
             FROM turns_fts f JOIN sessions s ON s.id = f.session_id
             WHERE turns_fts MATCH ?1
             ORDER BY bm25(turns_fts)
             LIMIT ?2",
        )?;
        let hits = stmt.query_map(rusqlite::params![expr, limit as i64], |row| {
            let id: String = row.get(0)?;
            let first: Option<String> = row.get(6)?;
            Ok(SearchHit {
                session_id: SessionId::from_str(&id).unwrap_or_default(),
                turn: row.get::<_, i64>(1)?.max(0) as usize,
                role: row.get(2)?,
                snippet: row
                    .get::<_, String>(3)?
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                updated_at: row.get(4)?,
                session_name: row.get(5)?,
                first_message: first.map(|m| m.split_whitespace().collect::<Vec<_>>().join(" ")),
            })
        })?;
        hits.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn load_session(&self, id: SessionId) -> anyhow::Result<Session> {
        let data: String = self.conn.lock().unwrap().query_row(
            "SELECT data FROM sessions WHERE id = ?1",
            rusqlite::params![id.to_string()],
            |row| row.get(0),
        )?;
        let session: Session = serde_json::from_str(&data)?;
        Ok(session)
    }

    pub fn list_sessions(&self) -> anyhow::Result<Vec<SessionSummary>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, created_at, updated_at,
                    json_extract(data, '$.metadata.name'),
                    json_extract(data, '$.turns[0].user_message'),
                    json_array_length(data, '$.turns'),
                    json_extract(data, '$.metadata.model'),
                    json_extract(data, '$.metadata.parent'),
                    json_extract(data, '$.metadata.forked_at')
             FROM sessions ORDER BY updated_at DESC LIMIT 50",
        )?;

        let summaries = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let created: String = row.get(1)?;
            let updated: String = row.get(2)?;
            let first: Option<String> = row.get(4)?;
            let parent: Option<String> = row.get(7)?;
            Ok(SessionSummary {
                id: SessionId::from_str(&id).unwrap_or_default(),
                created_at: created,
                updated_at: updated,
                name: row.get(3)?,
                first_message: first.map(|m| m.split_whitespace().collect::<Vec<_>>().join(" ")),
                turns: row.get::<_, Option<i64>>(5)?.unwrap_or(0).max(0) as usize,
                model: row.get(6)?,
                parent: parent.and_then(|p| SessionId::from_str(&p).ok()),
                forked_at: row.get::<_, Option<i64>>(8)?.map(|n| n.max(0) as usize),
            })
        })?;

        summaries.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn delete_session(&self, id: SessionId) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap();
        let id = id.to_string();
        conn.execute("DELETE FROM sessions WHERE id = ?1", rusqlite::params![id])?;
        conn.execute(
            "DELETE FROM turns_fts WHERE session_id = ?1",
            rusqlite::params![id],
        )?;
        conn.execute(
            "DELETE FROM fts_state WHERE session_id = ?1",
            rusqlite::params![id],
        )?;
        Ok(())
    }
}

/// Bring the full-text index for `session` up to date: append turns added
/// since the last save, or re-index everything if turns were removed or
/// replaced (rewind, undo, compaction).
fn index_session(conn: &Connection, session: &Session) -> rusqlite::Result<()> {
    let id = session.id.to_string();
    let state: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT indexed, last_turn FROM fts_state WHERE session_id = ?1",
            rusqlite::params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    let turns = &session.turns;
    let start = match state {
        Some((n, last)) if n >= 0 && (n as usize) <= turns.len() => {
            let n = n as usize;
            let same = n == 0 || last.as_deref() == Some(turns[n - 1].id.to_string().as_str());
            if same {
                n
            } else {
                0
            }
        }
        _ => 0,
    };
    if start == 0 {
        conn.execute(
            "DELETE FROM turns_fts WHERE session_id = ?1",
            rusqlite::params![id],
        )?;
    }
    for (i, turn) in turns.iter().enumerate().skip(start) {
        let prompt = searchable_prompt(&turn.user_message);
        conn.execute(
            "INSERT INTO turns_fts (session_id, turn, role, text) VALUES (?1, ?2, 'user', ?3)",
            rusqlite::params![id, i as i64, prompt],
        )?;
        if let Some(reply) = turn
            .assistant_message
            .as_deref()
            .filter(|r| !r.trim().is_empty())
        {
            conn.execute(
                "INSERT INTO turns_fts (session_id, turn, role, text) VALUES (?1, ?2, 'assistant', ?3)",
                rusqlite::params![id, i as i64, reply],
            )?;
        }
    }
    conn.execute(
        "INSERT OR REPLACE INTO fts_state (session_id, indexed, last_turn) VALUES (?1, ?2, ?3)",
        rusqlite::params![
            id,
            turns.len() as i64,
            turns.last().map(|t| t.id.to_string())
        ],
    )?;
    Ok(())
}

/// The prompt as typed: inlined `@file` contents are left out of the index
/// (they would make every file's text match).
fn searchable_prompt(user_message: &str) -> &str {
    match user_message.find("\n\n<file path=\"") {
        Some(at) => &user_message[..at],
        None => user_message,
    }
}

/// An FTS5 query for free text: every word must appear, the last one also
/// as a prefix. Words are quoted, so FTS syntax in the input is just text.
fn fts_query(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{w}\""))
        .collect();
    let (last, rest) = words.split_last()?;
    let mut expr = rest.join(" ");
    if !expr.is_empty() {
        expr.push(' ');
    }
    expr.push_str(&format!("{last}*"));
    Some(expr)
}

/// One match from [`SessionStore::search`].
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub session_id: SessionId,
    /// 0-based turn index.
    pub turn: usize,
    /// `user` or `assistant`.
    pub role: String,
    /// Text around the match; matched words are wrapped in `\u{1}` … `\u{2}`.
    pub snippet: String,
    pub updated_at: String,
    pub session_name: Option<String>,
    pub first_message: Option<String>,
}

impl SearchHit {
    pub fn title(&self) -> String {
        let raw = self
            .session_name
            .clone()
            .or_else(|| self.first_message.clone())
            .unwrap_or_else(|| "(empty session)".to_string());
        let mut title: String = raw.chars().take(50).collect();
        if raw.chars().count() > 50 {
            title.push('…');
        }
        title
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionSummary {
    pub id: SessionId,
    pub created_at: String,
    pub updated_at: String,
    /// Set with `/rename`.
    pub name: Option<String>,
    /// The first thing the user said, whitespace-collapsed.
    pub first_message: Option<String>,
    pub turns: usize,
    pub model: Option<String>,
    /// The session this one was forked from.
    pub parent: Option<SessionId>,
    /// How many turns the parent had at the fork.
    pub forked_at: Option<usize>,
}

impl SessionSummary {
    /// What to call this session in a list: its name, else how it started.
    pub fn title(&self) -> String {
        let raw = self
            .name
            .clone()
            .or_else(|| self.first_message.clone())
            .unwrap_or_else(|| "(empty session)".to_string());
        let mut title: String = raw.chars().take(60).collect();
        if raw.chars().count() > 60 {
            title.push('…');
        }
        title
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Session, Turn};

    fn store() -> SessionStore {
        let path = std::env::temp_dir().join(format!("io_mem_{}.db", uuid::Uuid::new_v4()));
        SessionStore::with_path(path).unwrap()
    }

    fn turn(text: &str) -> Turn {
        Turn {
            id: uuid::Uuid::new_v4(),
            timestamp: chrono::Utc::now(),
            user_message: text.to_string(),
            assistant_message: Some("ok".to_string()),
            tool_calls: Vec::new(),
            usage: None,
        }
    }

    #[tokio::test]
    async fn summaries_carry_a_title_turn_count_and_model() {
        let store = store();
        let mut named = Session::new("m1".into(), "p".into());
        named.metadata.name = Some("my refactor".into());
        named.add_turn(turn("first\n  thing"));
        named.add_turn(turn("second"));
        store.save_session(&named).await.unwrap();
        let mut unnamed = Session::new("m2".into(), "p".into());
        unnamed.add_turn(turn(&"long ".repeat(40)));
        store.save_session(&unnamed).await.unwrap();
        let empty = Session::new("m3".into(), "p".into());
        store.save_session(&empty).await.unwrap();

        let list = store.list_sessions().unwrap();
        let find = |id| list.iter().find(|s| s.id == id).unwrap();
        let s = find(named.id);
        assert_eq!((s.title().as_str(), s.turns), ("my refactor", 2));
        assert_eq!(s.first_message.as_deref(), Some("first thing"));
        assert_eq!(s.model.as_deref(), Some("m1"));
        let u = find(unnamed.id);
        assert!(u.title().starts_with("long long") && u.title().ends_with('…'));
        let e = find(empty.id);
        assert_eq!((e.title().as_str(), e.turns), ("(empty session)", 0));
    }

    #[tokio::test]
    async fn summaries_carry_the_fork_parent() {
        let store = store();
        let parent = Session::new("m".into(), "p".into());
        store.save_session(&parent).await.unwrap();
        let mut child = Session::new("m".into(), "p".into());
        child.metadata.parent = Some(parent.id);
        child.metadata.forked_at = Some(3);
        store.save_session(&child).await.unwrap();
        let list = store.list_sessions().unwrap();
        let c = list.iter().find(|s| s.id == child.id).unwrap();
        assert_eq!((c.parent, c.forked_at), (Some(parent.id), Some(3)));
        let p = list.iter().find(|s| s.id == parent.id).unwrap();
        assert_eq!((p.parent, p.forked_at), (None, None));
    }

    #[tokio::test]
    async fn search_finds_turns_across_sessions_and_follows_edits() {
        let store = store();
        let mut a = Session::new("m".into(), "p".into());
        a.metadata.name = Some("parser work".into());
        a.add_turn(turn("fix the tokenizer for unicode identifiers"));
        a.add_turn(turn("now the error messages"));
        store.save_session(&a).await.unwrap();
        let mut b = Session::new("m".into(), "p".into());
        let mut t = turn("deploy notes\n\n<file path=\"x\">tokenizer tokenizer</file>");
        t.assistant_message = Some("The Tokenizer is fine; the deploy failed on DNS.".into());
        b.add_turn(t);
        store.save_session(&b).await.unwrap();

        let hits = store.search("tokenizer", 10).unwrap();
        assert_eq!(hits.len(), 2, "{hits:?}");
        let ha = hits.iter().find(|h| h.session_id == a.id).unwrap();
        assert_eq!((ha.turn, ha.role.as_str()), (0, "user"));
        assert!(ha.snippet.contains("\u{1}tokenizer\u{2}"), "{}", ha.snippet);
        assert_eq!(ha.title(), "parser work");
        // Inlined file contents aren't indexed: b matched on its reply.
        let hb = hits.iter().find(|h| h.session_id == b.id).unwrap();
        assert_eq!(hb.role, "assistant");
        // Every word must match; the last one may be a prefix.
        assert_eq!(store.search("deploy dn", 10).unwrap().len(), 1);
        assert!(store.search("deploy unicode", 10).unwrap().is_empty());
        // FTS syntax is just text.
        assert!(store.search("\"NEAR(\" AND *", 10).is_ok());
        assert!(store.search("  ", 10).unwrap().is_empty());

        // A new turn is indexed; removed turns are forgotten.
        a.add_turn(turn("flaky websocket test"));
        store.save_session(&a).await.unwrap();
        assert_eq!(store.search("websocket", 10).unwrap()[0].turn, 2);
        a.turns.remove(0);
        store.save_session(&a).await.unwrap();
        assert!(store.search("unicode", 10).unwrap().is_empty());
        assert_eq!(store.search("websocket", 10).unwrap()[0].turn, 1);
        store.delete_session(b.id).unwrap();
        assert!(store.search("dns", 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn sessions_saved_before_the_index_existed_are_backfilled() {
        let path = std::env::temp_dir().join(format!("io_mem_{}.db", uuid::Uuid::new_v4()));
        let store = SessionStore::with_path(path.clone()).unwrap();
        let mut s = Session::new("m".into(), "p".into());
        s.add_turn(turn("remember the migration plan"));
        store.save_session(&s).await.unwrap();
        // Forget the index, as a database from an older io would have none.
        {
            let conn = store.conn.lock().unwrap();
            conn.execute_batch("DELETE FROM turns_fts; DELETE FROM fts_state;")
                .unwrap();
        }
        assert!(store.search("migration", 5).unwrap().is_empty());
        let reopened = SessionStore::with_path(path).unwrap();
        assert_eq!(reopened.search("migration", 5).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn old_sessions_without_a_name_still_load() {
        let store = store();
        let s = Session::new("m".into(), "p".into());
        let mut json = serde_json::to_value(&s).unwrap();
        json["metadata"].as_object_mut().unwrap().remove("name");
        let loaded: Session = serde_json::from_value(json).unwrap();
        assert!(loaded.metadata.name.is_none());
        store.save_session(&loaded).await.unwrap();
        assert!(store.load_session(loaded.id).is_ok());
    }
}
