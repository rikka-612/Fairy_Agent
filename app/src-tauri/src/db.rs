//! Storage: one SQLite database, `<app data>/rikka.db` (WAL, versioned schema).
//!
//! - `conversations`: every short conversation with its full turns, kept until the
//!   user deletes it (the panel keeps only the latest 30 in memory).
//! - `cards`: the memory card of each finished conversation.
//! - `main_messages`: the main conversation with Fairy.
//! - `docs`: small state saved whole (tasks, schedule, timeline, reflection, Fairy's
//!   summary): one row each, written in a transaction, so a crash never leaves a
//!   half-written file.
//! - `search` (FTS5) and `chunks` (text + embedding): what `recall` searches. Text is
//!   tokenized by us (words and CJK bigrams, `memory::terms`) since SQLite's own
//!   tokenizers do not split Chinese; embeddings are filled in the background
//!   (embed.rs) and can be computed for old text at any time.
//!
//! The JSON files of earlier versions are imported once and renamed `*.imported`.
//! Deleting a conversation deletes its text, index rows and vectors.

use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

/// Schema migrations, in order; `PRAGMA user_version` is how many have run.
const MIGRATIONS: &[&str] = &[
    // 1: initial schema.
    "CREATE TABLE docs (name TEXT PRIMARY KEY, json TEXT NOT NULL, updated INTEGER NOT NULL);
     CREATE TABLE conversations (id TEXT PRIMARY KEY, updated_at INTEGER NOT NULL, json TEXT NOT NULL);
     CREATE INDEX conversations_updated ON conversations(updated_at);
     CREATE TABLE cards (id TEXT PRIMARY KEY, updated_at INTEGER NOT NULL, json TEXT NOT NULL);
     CREATE TABLE main_messages (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, json TEXT NOT NULL);
     CREATE VIRTUAL TABLE search USING fts5(conv_id UNINDEXED, part UNINDEXED, tokens);
     CREATE TABLE chunks (id INTEGER PRIMARY KEY, conv_id TEXT NOT NULL, part TEXT NOT NULL, text TEXT NOT NULL,
                          model TEXT, vec BLOB, UNIQUE(conv_id, part));
     CREATE INDEX chunks_pending ON chunks(model);",
    // 2: profile facts that stopped being true (changed or ended), kept as history.
    "CREATE TABLE fact_history (id INTEGER PRIMARY KEY, section TEXT NOT NULL, text TEXT NOT NULL,
                                since INTEGER NOT NULL, until INTEGER NOT NULL, replaced_by TEXT);",
    // 3: the second memory layer (facts.rs): specific facts, with time. Searched through
    // `search` and `chunks` under the id "fact:<id>".
    "CREATE TABLE facts (id INTEGER PRIMARY KEY, text TEXT NOT NULL, kind TEXT NOT NULL, entities TEXT NOT NULL,
                         happened TEXT NOT NULL, learned INTEGER NOT NULL, last_seen INTEGER NOT NULL,
                         until INTEGER, replaced_by INTEGER, source TEXT NOT NULL);
     CREATE INDEX facts_source ON facts(source);",
    // 4: facts about the same thing form a group (facts.rs): later tellings point at the first.
    "ALTER TABLE facts ADD COLUMN same_as INTEGER;
     CREATE INDEX facts_same_as ON facts(same_as);",
    // 5: mail (mail/): the messages read from the user's mailbox, their own full-text
    // index (kept apart from `search`, so mail never shows up in `recall` as if it were
    // the user's own conversation), the people the user writes with, and the rules the
    // user gave about mail ("bank mail: don't tell me").
    "CREATE TABLE mail_messages (id TEXT PRIMARY KEY, uid INTEGER NOT NULL, folder TEXT NOT NULL, thread TEXT NOT NULL,
                                 from_addr TEXT NOT NULL, from_name TEXT NOT NULL, verified INTEGER NOT NULL,
                                 bulk INTEGER NOT NULL, subject TEXT NOT NULL, date INTEGER NOT NULL, json TEXT NOT NULL,
                                 triage TEXT, suspicious INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, fetched INTEGER NOT NULL);
     CREATE INDEX mail_date ON mail_messages(date);
     CREATE INDEX mail_thread ON mail_messages(thread);
     CREATE INDEX mail_from ON mail_messages(from_addr);
     CREATE VIRTUAL TABLE mail_search USING fts5(mail_id UNINDEXED, tokens);
     CREATE TABLE contacts (addr TEXT PRIMARY KEY, name TEXT NOT NULL, sent INTEGER NOT NULL DEFAULT 0,
                            received INTEGER NOT NULL DEFAULT 0, last INTEGER NOT NULL DEFAULT 0);
     CREATE TABLE mail_rules (id INTEGER PRIMARY KEY, target TEXT NOT NULL, action TEXT NOT NULL,
                              note TEXT NOT NULL, created INTEGER NOT NULL);",
    // 6: scope cached mailbox data and track downstream work independently of IMAP.
    "ALTER TABLE mail_messages ADD COLUMN account TEXT NOT NULL DEFAULT '';
     ALTER TABLE mail_messages ADD COLUMN processed INTEGER NOT NULL DEFAULT 0;
     UPDATE mail_messages SET processed = 1 WHERE triage IS NOT NULL;
     UPDATE mail_messages SET account = COALESCE(
        (SELECT lower(json_extract(json, '$.address')) FROM docs WHERE name = 'mail_account' AND json_valid(json)), '');
     UPDATE docs SET json = (
        SELECT json_group_array(json(CASE
            WHEN m.id IS NOT NULL AND m.account != '' AND json_extract(item.value, '$.source') LIKE 'ics:%'
            THEN json_set(item.value, '$.source', 'ics:' || m.account || ':' || substr(json_extract(item.value, '$.source'), 5))
            ELSE item.value END))
        FROM json_each(docs.json) AS item
        LEFT JOIN mail_messages AS m ON m.id = json_extract(item.value, '$.mail')
     ) WHERE name = 'schedule' AND json_valid(json) AND json_type(json) = 'array';
     UPDATE main_messages SET json = json_set(json, '$.sourceMailbox', COALESCE(
         (SELECT lower(json_extract(json, '$.address')) FROM docs WHERE name = 'mail_account' AND json_valid(json)), ''))
       WHERE json_valid(json) AND json_extract(json, '$.taint') LIKE 'mail:%';
     CREATE INDEX mail_account_pending ON mail_messages(account, processed, uid);
     ALTER TABLE contacts RENAME TO legacy_contacts;
     CREATE TABLE contacts (account TEXT NOT NULL, addr TEXT NOT NULL, name TEXT NOT NULL,
                            sent INTEGER NOT NULL DEFAULT 0, received INTEGER NOT NULL DEFAULT 0,
                            last INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (account, addr));
     INSERT INTO contacts SELECT COALESCE(
        (SELECT lower(json_extract(json, '$.address')) FROM docs WHERE name = 'mail_account' AND json_valid(json)), ''),
        addr, name, sent, received, last FROM legacy_contacts;
     DROP TABLE legacy_contacts;
     ALTER TABLE mail_rules ADD COLUMN account TEXT NOT NULL DEFAULT '';
     UPDATE mail_rules SET account = COALESCE(
        (SELECT lower(json_extract(json, '$.address')) FROM docs WHERE name = 'mail_account' AND json_valid(json)), '');",
    // 7: token usage tracking for /usage view.
    "CREATE TABLE usage_logs (
       id INTEGER PRIMARY KEY AUTOINCREMENT,
       ts INTEGER NOT NULL,
       slot TEXT NOT NULL,
       provider TEXT NOT NULL,
       model TEXT NOT NULL,
       prompt_tokens INTEGER NOT NULL,
       completion_tokens INTEGER NOT NULL,
       total_tokens INTEGER NOT NULL
     );
     CREATE INDEX usage_logs_ts ON usage_logs(ts);",
    // 8: record prompt cache hit tokens for accurate /usage cost & hit-rate display.
    "ALTER TABLE usage_logs ADD COLUMN cached_tokens INTEGER NOT NULL DEFAULT 0;",

];

pub struct Db {
    conn: Mutex<Connection>,
}

/// One searchable piece of a conversation: a turn ("t3") or its card ("card").
pub struct Piece {
    pub part: String,
    pub text: String,
}

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        let version: usize = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            conn.execute_batch(&format!("BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;", i + 1))?;
            crate::log!("db: migrated to schema {}", i + 1);
        }
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Run `f` on the connection (modules with their own tables, such as mail/).
    pub fn with<R>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<R>) -> rusqlite::Result<R> {
        let mut c = self.conn.lock().unwrap();
        f(&mut c)
    }

    // ---- small state documents ----

    pub fn get_doc(&self, name: &str) -> Option<String> {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT json FROM docs WHERE name = ?1", [name], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn put_doc(&self, name: &str, json: &str) {
        if let Err(e) = self.with(|c| write_doc(c, name, json)) {
            crate::log!("db: saving {name} failed: {e}");
        }
    }

    /// A document, imported once from the JSON file earlier versions kept.
    pub fn doc_or_import(&self, name: &str, legacy: &Path) -> Option<String> {
        if let Some(j) = self.get_doc(name) {
            return Some(j);
        }
        let text = std::fs::read_to_string(legacy).ok()?;
        self.put_doc(name, &text);
        retire(legacy);
        crate::log!("db: imported {}", legacy.display());
        Some(text)
    }

    // ---- conversations ----

    /// Save conversations (JSON with all turns) in one transaction.
    pub fn put_conversations(&self, convs: &[(String, u64, String)]) {
        let mut c = self.conn.lock().unwrap();
        let r = (|| -> rusqlite::Result<()> {
            let tx = c.transaction()?;
            {
                let mut st = tx.prepare(
                    "INSERT INTO conversations (id, updated_at, json) VALUES (?1, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at, json = excluded.json
                     WHERE conversations.json != excluded.json",
                )?;
                for (id, at, json) in convs {
                    st.execute(params![id, *at as i64, json])?;
                }
            }
            tx.commit()
        })();
        if let Err(e) = r {
            crate::log!("db: saving conversations failed: {e}");
        }
    }

    /// The newest `n` conversations' JSON, newest first.
    pub fn latest_conversations(&self, n: usize) -> Vec<String> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT json FROM conversations ORDER BY updated_at DESC LIMIT ?1") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map([n as i64], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    pub fn conversation(&self, id: &str) -> Option<String> {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT json FROM conversations WHERE id = ?1", [id], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn conversation_count(&self) -> usize {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT count(*) FROM conversations", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as usize
    }

    /// Forget a conversation everywhere: its text, card, index rows and vectors.
    pub fn delete_conversation(&self, id: &str) {
        let c = self.conn.lock().unwrap();
        for sql in [
            "DELETE FROM conversations WHERE id = ?1",
            "DELETE FROM cards WHERE id = ?1",
            "DELETE FROM search WHERE conv_id = ?1",
            "DELETE FROM chunks WHERE conv_id = ?1",
            // Facts learned from it, and their index rows.
            "DELETE FROM search WHERE conv_id IN (SELECT 'fact:' || id FROM facts WHERE source = ?1)",
            "DELETE FROM chunks WHERE conv_id IN (SELECT 'fact:' || id FROM facts WHERE source = ?1)",
            "DELETE FROM facts WHERE source = ?1",
        ] {
            if let Err(e) = c.execute(sql, [id]) {
                crate::log!("db: forgetting {id} failed: {e}");
            }
        }
    }

    // ---- facts ----

    /// Store a new fact and index it; its id.
    pub fn add_fact(&self, f: &crate::facts::Fact) -> Option<i64> {
        let id = {
            let c = self.conn.lock().unwrap();
            let r = c.execute(
                "INSERT INTO facts (text, kind, entities, happened, learned, last_seen, until, replaced_by, source, same_as)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![f.text, f.kind, f.entities, f.happened, f.learned as i64, f.last_seen as i64, f.until.map(|u| u as i64), f.replaced_by, f.source, f.same_as],
            );
            match r {
                Ok(_) => c.last_insert_rowid(),
                Err(e) => {
                    crate::log!("db: saving a fact failed: {e}");
                    return None;
                }
            }
        };
        self.index(&format!("fact:{id}"), &[Piece { part: "f".into(), text: f.search_text() }]);
        Some(id)
    }

    pub fn facts(&self, ids: &[i64]) -> Vec<crate::facts::Fact> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare(
            "SELECT id, text, kind, entities, happened, learned, last_seen, until, replaced_by, source, same_as FROM facts WHERE id = ?1",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        ids.iter()
            .filter_map(|id| {
                st.query_row([id], |r| {
                    Ok(crate::facts::Fact {
                        id: r.get(0)?,
                        text: r.get(1)?,
                        kind: r.get(2)?,
                        entities: r.get(3)?,
                        happened: r.get(4)?,
                        learned: r.get::<_, i64>(5)? as u64,
                        last_seen: r.get::<_, i64>(6)? as u64,
                        until: r.get::<_, Option<i64>>(7)?.map(|u| u as u64),
                        replaced_by: r.get(8)?,
                        source: r.get(9)?,
                        same_as: r.get(10)?,
                    })
                })
                .ok()
            })
            .collect()
    }

    /// Mail-derived facts follow the selected account, including its read-only archive.
    pub(crate) fn fact_visible_in_mailbox(&self, fact: &crate::facts::Fact) -> bool {
        let Some(mail_id) = fact.source.strip_prefix("email:") else { return true };
        self.with(|c| c.query_row(
            "SELECT EXISTS(SELECT 1 FROM mail_messages WHERE id = ?1 AND account = COALESCE(
                (SELECT lower(json_extract(json, '$.address')) FROM docs WHERE name = 'mail_account' AND json_valid(json)), ''))",
            [mail_id], |r| r.get(0),
        )).unwrap_or(false)
    }

    /// Facts learned from a conversation, in order.
    pub fn facts_from(&self, source: &str) -> Vec<crate::facts::Fact> {
        let ids: Vec<i64> = {
            let c = self.conn.lock().unwrap();
            let mut st = match c.prepare("SELECT id FROM facts WHERE source = ?1 ORDER BY id") {
                Ok(s) => s,
                Err(_) => return Vec::new(),
            };
            st.query_map([source], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
        };
        self.facts(&ids)
    }

    /// Facts whose text matches `text` exactly or contains it (current first).
    pub fn find_facts(&self, text: &str) -> Vec<i64> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT id FROM facts WHERE text = ?1 OR instr(text, ?1) > 0 ORDER BY until IS NOT NULL, id DESC LIMIT 5") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map([text], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    /// A fact stopped holding at `until` (replaced by another, or just ended).
    pub fn end_fact(&self, id: i64, until: u64, replaced_by: Option<i64>) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("UPDATE facts SET until = ?2, replaced_by = ?3 WHERE id = ?1", params![id, until as i64, replaced_by]);
    }

    /// Every telling of a thing stopped holding at `until` (those not ended already).
    pub fn end_group(&self, root: i64, until: u64, replaced_by: Option<i64>) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "UPDATE facts SET until = ?2, replaced_by = ?3 WHERE (id = ?1 OR same_as = ?1) AND until IS NULL",
            params![root, until as i64, replaced_by],
        );
    }

    /// The facts of a group (the first telling and the later ones), oldest first.
    pub fn group(&self, root: i64) -> Vec<crate::facts::Fact> {
        let ids: Vec<i64> = {
            let c = self.conn.lock().unwrap();
            let mut st = match c.prepare("SELECT id FROM facts WHERE id = ?1 OR same_as = ?1 ORDER BY learned, id") {
                Ok(s) => s,
                Err(_) => return Vec::new(),
            };
            st.query_map([root], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
        };
        self.facts(&ids)
    }

    pub fn touch_fact(&self, id: i64, at: u64) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("UPDATE facts SET last_seen = max(last_seen, ?2) WHERE id = ?1", params![id, at as i64]);
    }

    /// Delete a fact outright (it was wrong, or is to be forgotten).
    pub fn delete_fact(&self, id: i64) {
        let c = self.conn.lock().unwrap();
        let key = format!("fact:{id}");
        let _ = c.execute("DELETE FROM search WHERE conv_id = ?1", [&key]);
        let _ = c.execute("DELETE FROM chunks WHERE conv_id = ?1", [&key]);
        let _ = c.execute("DELETE FROM facts WHERE id = ?1", [id]);
    }

    /// Facts learned after `after` (unix secs), oldest first.
    pub fn facts_since(&self, after: u64, limit: usize) -> Vec<crate::facts::Fact> {
        let ids: Vec<i64> = {
            let c = self.conn.lock().unwrap();
            let mut st = match c.prepare("SELECT id FROM facts WHERE learned > ?1 ORDER BY learned LIMIT ?2") {
                Ok(s) => s,
                Err(_) => return Vec::new(),
            };
            st.query_map(params![after as i64, limit as i64], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
        };
        self.facts(&ids)
    }

    // ---- profile history ----

    /// A fact that was true from `since` until now and no longer is.
    pub fn put_history(&self, section: &str, text: &str, since: u64, replaced_by: Option<&str>) {
        let c = self.conn.lock().unwrap();
        let r = c.execute(
            "INSERT INTO fact_history (section, text, since, until, replaced_by) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![section, text, since as i64, crate::session::now_secs() as i64, replaced_by],
        );
        if let Err(e) = r {
            crate::log!("db: saving fact history failed: {e}");
        }
    }

    /// Past facts, latest first: (section, text, since, until, replaced_by).
    pub fn history(&self, limit: usize) -> Vec<(String, String, u64, u64, Option<String>)> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT section, text, since, until, replaced_by FROM fact_history ORDER BY until DESC, id DESC LIMIT ?1") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64, r.get::<_, i64>(3)? as u64, r.get(4)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Drop a past fact (the user said it was wrong, or to forget it).
    pub fn delete_history(&self, text: &str) -> usize {
        let c = self.conn.lock().unwrap();
        c.execute("DELETE FROM fact_history WHERE text = ?1", [text]).unwrap_or(0)
    }

    // ---- cards ----

    pub fn put_card(&self, id: &str, updated_at: u64, json: &str) {
        let c = self.conn.lock().unwrap();
        let r = c.execute(
            "INSERT INTO cards (id, updated_at, json) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at, json = excluded.json",
            params![id, updated_at as i64, json],
        );
        if let Err(e) = r {
            crate::log!("db: saving card {id} failed: {e}");
        }
    }

    pub fn cards(&self) -> Vec<String> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT json FROM cards ORDER BY updated_at") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map([], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    pub fn card(&self, id: &str) -> Option<String> {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT json FROM cards WHERE id = ?1", [id], |r| r.get(0)).optional().ok().flatten()
    }

    // ---- main conversation ----

    pub fn main_messages(&self) -> Vec<String> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT json FROM main_messages ORDER BY seq") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map([], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    /// Add or update one message (by id).
    pub fn put_main_message(&self, id: &str, json: &str) {
        let c = self.conn.lock().unwrap();
        let r = c.execute(
            "INSERT INTO main_messages (id, json) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET json = excluded.json",
            params![id, json],
        );
        if let Err(e) = r {
            crate::log!("db: saving a main message failed: {e}");
        }
    }

    // ---- search index ----

    /// (Re)index a conversation's pieces: full-text tokens now, embeddings later
    /// (a changed text gets a fresh, pending vector).
    pub fn index(&self, conv_id: &str, pieces: &[Piece]) {
        let mut c = self.conn.lock().unwrap();
        let r = (|| -> rusqlite::Result<()> {
            let tx = c.transaction()?;
            for p in pieces {
                tx.execute("DELETE FROM search WHERE conv_id = ?1 AND part = ?2", params![conv_id, p.part])?;
                tx.execute(
                    "INSERT INTO search (conv_id, part, tokens) VALUES (?1, ?2, ?3)",
                    params![conv_id, p.part, crate::memory::terms(&p.text).join(" ")],
                )?;
                tx.execute(
                    "INSERT INTO chunks (conv_id, part, text) VALUES (?1, ?2, ?3)
                     ON CONFLICT(conv_id, part) DO UPDATE SET text = excluded.text, model = NULL, vec = NULL
                     WHERE chunks.text != excluded.text",
                    params![conv_id, p.part, p.text],
                )?;
            }
            tx.commit()
        })();
        if let Err(e) = r {
            crate::log!("db: indexing {conv_id} failed: {e}");
        }
    }

    /// Which parts of a conversation are indexed already.
    pub fn indexed_parts(&self, conv_id: &str) -> Vec<String> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT part FROM chunks WHERE conv_id = ?1") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map([conv_id], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    /// Full-text search: (conversation, best bm25 score; lower is better), best first.
    /// Facts ("fact:<id>") are left out; `search_facts` finds them.
    pub fn search_text(&self, terms: &[String], limit: usize) -> Vec<(String, f64)> {
        self.search_where(terms, limit, false)
    }

    /// Full-text search over facts: ("fact:<id>", score), best first.
    pub fn search_facts(&self, terms: &[String], limit: usize) -> Vec<(String, f64)> {
        self.search_where(terms, limit, true)
    }

    fn search_where(&self, terms: &[String], limit: usize, facts: bool) -> Vec<(String, f64)> {
        if terms.is_empty() {
            return Vec::new();
        }
        let q = terms.iter().map(|t| format!("\"{}\"", t.replace('"', ""))).collect::<Vec<_>>().join(" OR ");
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare(
            // bm25() cannot be used in an aggregate; FTS5's `rank` (= bm25) can. The best
            // 200 matching pieces are grouped by conversation.
            "SELECT conv_id, min(s) AS best FROM (SELECT conv_id, rank AS s FROM search
                 WHERE search MATCH ?1 AND (conv_id LIKE 'fact:%') = ?3 ORDER BY rank LIMIT 200)
             GROUP BY conv_id ORDER BY best LIMIT ?2",
        ) {
            Ok(s) => s,
            Err(e) => {
                crate::log!("db: search failed: {e}");
                return Vec::new();
            }
        };
        st.query_map(params![q, limit as i64, facts], |r| Ok((r.get(0)?, r.get(1)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Chunks still waiting for an embedding by `model` (id, text).
    pub fn pending_chunks(&self, model: &str, limit: usize) -> Vec<(i64, String)> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT id, text FROM chunks WHERE model IS NULL OR model != ?1 LIMIT ?2") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map(params![model, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn put_vectors(&self, model: &str, rows: &[(i64, Vec<f32>)]) {
        let mut c = self.conn.lock().unwrap();
        let r = (|| -> rusqlite::Result<()> {
            let tx = c.transaction()?;
            for (id, v) in rows {
                let blob: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
                tx.execute("UPDATE chunks SET model = ?1, vec = ?2 WHERE id = ?3", params![model, blob, id])?;
            }
            tx.commit()
        })();
        if let Err(e) = r {
            crate::log!("db: saving vectors failed: {e}");
        }
    }

    /// All vectors by `model`: (conversation, vector).
    pub fn vectors(&self, model: &str) -> Vec<(String, Vec<f32>)> {
        let c = self.conn.lock().unwrap();
        let mut st = match c.prepare("SELECT conv_id, vec FROM chunks WHERE model = ?1 AND vec IS NOT NULL") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        st.query_map([model], |r| {
            let blob: Vec<u8> = r.get(1)?;
            Ok((r.get(0)?, blob.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()))
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }
}

pub(crate) fn write_doc(c: &Connection, name: &str, json: &str) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO docs (name, json, updated) VALUES (?1, ?2, ?3)
         ON CONFLICT(name) DO UPDATE SET json = excluded.json, updated = excluded.updated",
        params![name, json, crate::session::now_secs() as i64],
    )?;
    Ok(())
}

/// One small state document (a row in `docs`), loaded and saved whole.
pub struct DocStore {
    db: std::sync::Arc<Db>,
    name: &'static str,
}

impl DocStore {
    pub fn new(db: std::sync::Arc<Db>, name: &'static str) -> Self {
        Self { db, name }
    }

    /// The saved value, imported once from `legacy` (the JSON file earlier versions
    /// kept) when the database has none yet.
    pub fn load<T: serde::de::DeserializeOwned>(&self, legacy: Option<&Path>) -> Option<T> {
        let json = match legacy {
            Some(p) => self.db.doc_or_import(self.name, p),
            None => self.db.get_doc(self.name),
        }?;
        serde_json::from_str(&json).ok()
    }

    pub fn save<T: serde::Serialize + ?Sized>(&self, value: &T) {
        if let Err(e) = self.try_save(value) {
            crate::log!("db: saving {} failed: {e}", self.name);
        }
    }

    pub fn try_save<T: serde::Serialize + ?Sized>(&self, value: &T) -> Result<(), String> {
        let json = serde_json::to_string(value).map_err(|e| e.to_string())?;
        self.db.with(|c| write_doc(c, self.name, &json)).map_err(|e| e.to_string())
    }
}

/// A throwaway database for tests.
#[cfg(test)]
pub fn temp(name: &str) -> std::sync::Arc<Db> {
    let path = std::env::temp_dir().join(format!("rikka-test-{name}-{}.db", std::process::id()));
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
    }
    std::sync::Arc::new(Db::open(&path).expect("test db"))
}

/// Keep an imported legacy file as `<name>.imported` (a backup, never read again).
pub fn retire(path: &Path) {
    let mut to = path.as_os_str().to_owned();
    to.push(".imported");
    let _ = std::fs::rename(path, to);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_mail_and_invitation_sources_follow_the_documented_account() {
        let path = std::env::temp_dir().join(format!("rikka-mail-migrate-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            for migration in &MIGRATIONS[..5] {
                conn.execute_batch(migration).unwrap();
            }
            conn.execute_batch("PRAGMA user_version = 5").unwrap();
            write_doc(&conn, "mail_account", r#"{"address":"Reader@example.com"}"#).unwrap();
            write_doc(&conn, "schedule", r#"[{"mail":"original","source":"ics:meeting"},{"title":"unrelated"}]"#).unwrap();
            conn.execute(
                "INSERT INTO mail_messages (id, uid, folder, thread, from_addr, from_name, verified, bulk, subject, date, json, status, fetched)
                 VALUES ('original', 1, 'INBOX', '', 'sender@example.com', '', 1, 0, '', 0, '{}', 'new', 0)", [],
            ).unwrap();
            conn.execute("INSERT INTO contacts (addr, name, sent) VALUES ('sender@example.com', '', 1)", []).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert!(crate::mail::store::contains(&db, "reader@example.com", "original"));
        assert!(!crate::mail::store::contains(&db, "other@example.com", "original"));
        assert!(crate::mail::store::known(&db, "reader@example.com", "sender@example.com"));
        let list: serde_json::Value = serde_json::from_str(&db.get_doc("schedule").unwrap()).unwrap();
        assert_eq!(list[0]["source"], "ics:reader@example.com:meeting");
        assert_eq!(list[1]["title"], "unrelated");
    }

    #[test]
    fn mail_fact_matches_a_legacy_mixed_case_account() {
        let db = temp("mail-fact-account");
        db.put_doc("mail_account", r#"{"address":"Reader@Example.com"}"#);
        let message = crate::mail::parse::Parsed { id: "m-1".into(), ..Default::default() };
        assert!(crate::mail::store::insert(&db, "reader@example.com", &message, 1, "INBOX").unwrap());
        let fact = crate::facts::Fact { source: "email:m-1".into(), ..Default::default() };
        assert!(db.fact_visible_in_mailbox(&fact));
        db.put_doc("mail_account", r#"{"address":"Other@Example.com"}"#);
        assert!(!db.fact_visible_in_mailbox(&fact));
    }

    #[test]
    fn index_search_and_forget() {
        let path = std::env::temp_dir().join(format!("rikka-db-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        db.index("c1", &[Piece { part: "t0".into(), text: "怎么用 Python 画 ARPES 能带图".into() }]);
        db.index("c2", &[Piece { part: "t0".into(), text: "帮我订去上海的高铁票".into() }]);
        let hits = db.search_text(&crate::memory::terms("上次画能带图那个"), 5);
        assert_eq!(hits.first().map(|h| h.0.as_str()), Some("c1"));
        assert_eq!(db.pending_chunks("m", 10).len(), 2);
        db.put_vectors("m", &[(1, vec![1.0, 0.0])]);
        assert_eq!(db.vectors("m"), vec![("c1".to_string(), vec![1.0, 0.0])]);
        // Same text: the vector stays; changed text: pending again.
        db.index("c1", &[Piece { part: "t0".into(), text: "怎么用 Python 画 ARPES 能带图".into() }]);
        assert_eq!(db.vectors("m").len(), 1);
        db.delete_conversation("c1");
        assert!(db.search_text(&crate::memory::terms("能带图"), 5).is_empty());
        assert!(db.vectors("m").is_empty());
        db.put_doc("x", "{\"a\":1}");
        assert_eq!(db.get_doc("x").as_deref(), Some("{\"a\":1}"));
        let _ = std::fs::remove_file(&path);
    }
}
