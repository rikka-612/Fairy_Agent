//! Mail in the database (db.rs, schema 5): the messages, their own full-text index,
//! and the people the user writes with.

use super::parse::Parsed;
use super::triage::Triage;
use crate::db::Db;
use rusqlite::{params, OptionalExtension};

/// A stored message as the rest of the app reads it. (`suspicious` and `status` are
/// for the digest.)
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct Stored {
    pub mail: Parsed,
    pub triage: Option<Triage>,
    pub suspicious: bool,
    /// "new", "told" (Fairy brought it up), "seen".
    pub status: String,
}

fn row(json: String, triage: Option<String>, suspicious: i64, status: String) -> Option<Stored> {
    Some(Stored {
        mail: serde_json::from_str(&json).ok()?,
        triage: triage.and_then(|t| serde_json::from_str(&t).ok()),
        suspicious: suspicious != 0,
        status,
    })
}

/// Store a message; false when it was there already.
pub fn insert(db: &Db, p: &Parsed, uid: u32, folder: &str) -> bool {
    let json = serde_json::to_string(p).unwrap_or_default();
    let tokens = crate::memory::terms(&format!("{} {} {} {}", p.from_name, p.from_addr, p.subject, p.body)).join(" ");
    let r = db.with(|c| {
        let tx = c.transaction()?;
        let n = tx.execute(
            "INSERT OR IGNORE INTO mail_messages (id, uid, folder, thread, from_addr, from_name, verified, bulk, subject, date, json, status, fetched)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'new', ?12)",
            params![p.id, uid, folder, p.thread, p.from_addr, p.from_name, p.verified, p.bulk, p.subject, p.date, json, crate::schedule::now()],
        )?;
        if n > 0 {
            tx.execute("INSERT INTO mail_search (mail_id, tokens) VALUES (?1, ?2)", params![p.id, tokens])?;
        }
        tx.commit()?;
        Ok(n > 0)
    });
    r.unwrap_or_else(|e| {
        crate::log!("mail: storing {} failed: {e}", p.id);
        false
    })
}

pub fn set_triage(db: &Db, id: &str, t: &Triage) {
    let json = serde_json::to_string(t).unwrap_or_default();
    let _ = db.with(|c| c.execute("UPDATE mail_messages SET triage = ?2, suspicious = ?3 WHERE id = ?1", params![id, json, t.injection || t.category == "suspicious"]));
}

pub fn set_status(db: &Db, id: &str, status: &str) {
    let _ = db.with(|c| c.execute("UPDATE mail_messages SET status = ?2 WHERE id = ?1", params![id, status]));
}

pub fn get(db: &Db, id: &str) -> Option<Stored> {
    db.with(|c| {
        c.query_row("SELECT json, triage, suspicious, status FROM mail_messages WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()
    })
    .ok()
    .flatten()
    .and_then(|(j, t, s, st)| row(j, t, s, st))
}

/// Messages newest first, optionally only those since `after` (unix secs).
pub fn recent(db: &Db, after: i64, limit: usize) -> Vec<Stored> {
    db.with(|c| {
        let mut st = c.prepare("SELECT json, triage, suspicious, status FROM mail_messages WHERE date >= ?1 ORDER BY date DESC LIMIT ?2")?;
        let rows = st.query_map(params![after, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.filter_map(Result::ok).filter_map(|(j, t, s, st)| row(j, t, s, st)).collect())
    })
    .unwrap_or_default()
}

/// Full-text search (words and CJK bigrams, as `recall` does), best first.
pub fn search(db: &Db, query: &str, limit: usize) -> Vec<Stored> {
    let terms = crate::memory::terms(query);
    if terms.is_empty() {
        return recent(db, 0, limit);
    }
    let q = terms.iter().map(|t| format!("\"{}\"", t.replace('"', ""))).collect::<Vec<_>>().join(" OR ");
    let ids: Vec<String> = db
        .with(|c| {
            let mut st = c.prepare("SELECT mail_id FROM mail_search WHERE mail_search MATCH ?1 ORDER BY rank LIMIT ?2")?;
            let rows = st.query_map(params![q, limit as i64], |r| r.get(0))?;
            Ok(rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();
    ids.iter().filter_map(|id| get(db, id)).collect()
}

pub fn count(db: &Db) -> usize {
    db.with(|c| c.query_row("SELECT count(*) FROM mail_messages", [], |r| r.get::<_, i64>(0))).unwrap_or(0) as usize
}

/// Forget all mail (the user disconnected and asked to delete it).
pub fn clear(db: &Db) {
    let ids: Vec<i64> = db
        .with(|c| {
            let mut st = c.prepare("SELECT id FROM facts WHERE source LIKE 'email:%'")?;
            let rows = st.query_map([], |r| r.get(0))?;
            Ok(rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();
    for id in ids {
        db.delete_fact(id);
    }
    let _ = db.with(|c| c.execute_batch("DELETE FROM mail_messages; DELETE FROM mail_search; DELETE FROM contacts; DELETE FROM mail_rules;"));
}

/// Drop bodies older than `days` (subject, sender and the reader's summary stay).
pub fn expire_bodies(db: &Db, days: i64) {
    let before = crate::schedule::now() - days * 86400;
    let old: Vec<(String, String)> = db
        .with(|c| {
            let mut st = c.prepare("SELECT id, json FROM mail_messages WHERE date < ?1 AND json LIKE '%\"body\":\"_%'")?;
            let rows = st.query_map([before], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();
    for (id, json) in old {
        let Ok(mut p) = serde_json::from_str::<Parsed>(&json) else { continue };
        p.body = String::new();
        p.links.clear();
        let json = serde_json::to_string(&p).unwrap_or_default();
        let _ = db.with(|c| c.execute("UPDATE mail_messages SET json = ?2 WHERE id = ?1", params![id, json]));
    }
}

// ---- contacts ----

/// The user wrote to `addr` (seen in the sent folder).
pub fn wrote_to(db: &Db, addr: &str, name: &str, at: i64) {
    let _ = db.with(|c| {
        c.execute(
            "INSERT INTO contacts (addr, name, sent, last) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(addr) DO UPDATE SET sent = sent + 1, last = max(last, excluded.last),
                 name = CASE WHEN excluded.name != '' THEN excluded.name ELSE name END",
            params![addr, name, at],
        )
    });
}

/// A message came from `addr`.
pub fn heard_from(db: &Db, addr: &str, name: &str, at: i64) {
    let _ = db.with(|c| {
        c.execute(
            "INSERT INTO contacts (addr, name, received, last) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(addr) DO UPDATE SET received = received + 1, last = max(last, excluded.last),
                 name = CASE WHEN name = '' THEN excluded.name ELSE name END",
            params![addr, name, at],
        )
    });
}

/// Someone the user has written to.
pub fn known(db: &Db, addr: &str) -> bool {
    db.with(|c| c.query_row("SELECT sent FROM contacts WHERE addr = ?1", [addr], |r| r.get::<_, i64>(0)).optional())
        .ok()
        .flatten()
        .is_some_and(|n| n > 0)
}

/// A known contact with this display name but another address: the sender may be
/// posing as them. Returns that contact's address.
pub fn impersonates(db: &Db, name: &str, addr: &str) -> Option<String> {
    let name = name.trim();
    if name.chars().count() < 2 || known(db, addr) {
        return None;
    }
    db.with(|c| {
        c.query_row(
            "SELECT addr FROM contacts WHERE sent > 0 AND lower(name) = lower(?1) AND addr != ?2 LIMIT 1",
            params![name, addr],
            |r| r.get::<_, String>(0),
        )
        .optional()
    })
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_and_contacts_round_trip() {
        let db = crate::db::temp("mail-store");
        let p = Parsed { id: "m1".into(), thread: "m1".into(), from_addr: "zs@lab.edu.cn".into(), from_name: "张三".into(), subject: "组会改时间".into(), body: "改到周五".into(), date: 100, ..Default::default() };
        assert!(insert(&db, &p, 7, "INBOX"));
        assert!(!insert(&db, &p, 7, "INBOX"));
        assert_eq!(search(&db, "组会", 5).len(), 1);
        assert_eq!(get(&db, "m1").unwrap().mail.subject, "组会改时间");

        assert!(!known(&db, "zs@lab.edu.cn"));
        wrote_to(&db, "zs@lab.edu.cn", "张三", 50);
        assert!(known(&db, "zs@lab.edu.cn"));
        assert_eq!(impersonates(&db, "张三", "zs.lab@gmail.com").as_deref(), Some("zs@lab.edu.cn"));
        assert_eq!(impersonates(&db, "张三", "zs@lab.edu.cn"), None);
        assert_eq!(impersonates(&db, "李四", "x@y.com"), None);
    }
}
