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

/// Insert the message, its search row and contact update together. A duplicate is a
/// successful checkpoint, while a database error must leave the IMAP cursor in place.
pub fn insert(db: &Db, account: &str, p: &Parsed, uid: u32, folder: &str) -> rusqlite::Result<bool> {
    let json = serde_json::to_string(p).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let tokens = crate::memory::terms(&format!("{} {} {} {}", p.from_name, p.from_addr, p.subject, p.body)).join(" ");
    db.with(|c| {
        let tx = c.transaction()?;
        // Recognize older messages that predate account-prefixed IDs.
        let legacy = p.id.rsplit(':').next().unwrap_or(&p.id);
        let n = tx.execute(
            "INSERT OR IGNORE INTO mail_messages (id, uid, folder, thread, from_addr, from_name, verified, bulk, subject, date, json, status, fetched, account)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'new', ?12, ?13
             WHERE NOT EXISTS (SELECT 1 FROM mail_messages WHERE account = ?13 AND id = ?14)",
            params![p.id, uid, folder, p.thread, p.from_addr, p.from_name, p.verified, p.bulk,
                p.subject, p.date, json, crate::schedule::now(), account, legacy],
        )?;
        if n > 0 {
            tx.execute("INSERT INTO mail_search (mail_id, tokens) VALUES (?1, ?2)", params![p.id, tokens])?;
            tx.execute(
                "INSERT INTO contacts (account, addr, name, received, last) VALUES (?1, ?2, ?3, 1, ?4)
                 ON CONFLICT(account, addr) DO UPDATE SET received = received + 1, last = max(last, excluded.last),
                     name = CASE WHEN name = '' THEN excluded.name ELSE name END",
                params![account, p.from_addr, p.from_name, p.date],
            )?;
        } else if let (Some(validity), Some(digest)) = (p.uid_validity, &p.attachment_source) {
            // A resync after UIDVALIDITY changes may find the exact same attachment
            // message under a new UID. Update its location without repeating triage.
            tx.execute(
                "UPDATE mail_messages SET uid = ?1, folder = ?2, json = json_set(json, '$.uidValidity', ?3)
                 WHERE account = ?4 AND id = ?5 AND json_extract(json, '$.attachmentSource') = ?6",
                params![uid, folder, validity, account, p.id, digest],
            )?;
        }
        tx.commit()?;
        Ok(n > 0)
    })
}

pub fn set_triage(db: &Db, account: &str, id: &str, t: &Triage) -> rusqlite::Result<()> {
    let json = serde_json::to_string(t).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    db.with(|c| c.execute(
        "UPDATE mail_messages SET triage = ?3, suspicious = ?4 WHERE account = ?1 AND id = ?2",
        params![account, id, json, t.injection || t.category == "suspicious"],
    )).map(|_| ())
}

pub fn finish(db: &Db, account: &str, id: &str) -> rusqlite::Result<()> {
    db.with(|c| c.execute("UPDATE mail_messages SET processed = 1 WHERE account = ?1 AND id = ?2", params![account, id]))
        .map(|_| ())
}

pub fn set_status(db: &Db, account: &str, id: &str, status: &str) {
    let _ = db.with(|c| c.execute("UPDATE mail_messages SET status = ?3 WHERE account = ?1 AND id = ?2", params![account, id, status]));
}

pub fn get(db: &Db, account: &str, id: &str) -> Option<Stored> {
    db.with(|c| {
        c.query_row("SELECT json, triage, suspicious, status FROM mail_messages WHERE account = ?1 AND id = ?2",
            params![account, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()
    }).ok().flatten().and_then(|(j, t, s, st)| row(j, t, s, st))
}

pub(super) fn location(db: &Db, account: &str, id: &str) -> Option<(String, u32)> {
    db.with(|c| {
        c.query_row("SELECT folder, uid FROM mail_messages WHERE account = ?1 AND id = ?2",
            params![account, id], |r| Ok((r.get(0)?, r.get(1)?))).optional()
    }).ok().flatten()
}

/// Messages newest first, optionally only those since `after` (Unix seconds).
pub fn recent(db: &Db, account: &str, after: i64, limit: usize) -> Vec<Stored> {
    db.with(|c| {
        let mut st = c.prepare("SELECT json, triage, suspicious, status FROM mail_messages
                                WHERE account = ?1 AND date >= ?2 ORDER BY date DESC LIMIT ?3")?;
        let rows = st.query_map(params![account, after, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.filter_map(Result::ok).filter_map(|(j, t, s, st)| row(j, t, s, st)).collect())
    }).unwrap_or_default()
}

/// Tracker checks scan headers only; bodies are loaded separately for changed results.
pub(crate) fn reply_candidates(
    db: &Db,
    account: &str,
    after: i64,
    sender: Option<&str>,
    thread: Option<&str>,
) -> rusqlite::Result<Vec<(String, String)>> {
    db.with(|c| {
        let mut q = c.prepare(
            "SELECT id, subject FROM mail_messages
             WHERE account = ?1 AND date > ?2 AND from_addr != ?1 COLLATE NOCASE
               AND (?3 IS NULL OR from_addr = ?3 COLLATE NOCASE)
               AND (?4 IS NULL OR thread = ?4 OR substr(thread, -65) = ':' || ?4)
             ORDER BY date DESC, id",
        )?;
        q.query_map(params![account, after, sender, thread], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    })
}

pub fn pending(db: &Db, account: &str, limit: usize) -> rusqlite::Result<Vec<Stored>> {
    db.with(|c| {
        let mut st = c.prepare("SELECT json, triage, suspicious, status FROM mail_messages
                                WHERE account = ?1 AND processed = 0 ORDER BY uid LIMIT ?2")?;
        let rows = st.query_map(params![account, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.filter_map(Result::ok).filter_map(|(j, t, s, st)| row(j, t, s, st)).collect())
    })
}

/// Full-text search (words and CJK bigrams, as `recall` does), best first.
pub fn search(db: &Db, account: &str, query: &str, limit: usize) -> Vec<Stored> {
    let terms = crate::memory::terms(query);
    if terms.is_empty() {
        return recent(db, account, 0, limit);
    }
    let q = terms.iter().map(|t| format!("\"{}\"", t.replace('"', ""))).collect::<Vec<_>>().join(" OR ");
    let ids: Vec<String> = db.with(|c| {
        let mut st = c.prepare("SELECT mail_id FROM mail_search JOIN mail_messages ON mail_messages.id = mail_id
                                WHERE mail_search MATCH ?1 AND account = ?2 ORDER BY rank LIMIT ?3")?;
        let rows = st.query_map(params![q, account, limit as i64], |r| r.get(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }).unwrap_or_default();
    ids.iter().filter_map(|id| get(db, account, id)).collect()
}

pub fn contains(db: &Db, account: &str, id: &str) -> bool {
    db.with(|c| c.query_row(
        "SELECT EXISTS(SELECT 1 FROM mail_messages WHERE account = ?1 AND id = ?2)",
        params![account, id], |r| r.get(0),
    )).unwrap_or(false)
}

pub fn message_ids(db: &Db, account: &str) -> rusqlite::Result<Vec<String>> {
    db.with(|c| {
        let mut st = c.prepare("SELECT id FROM mail_messages WHERE account = ?1")?;
        st.query_map([account], |r| r.get(0))?.collect()
    })
}

pub fn count(db: &Db, account: &str) -> usize {
    db.with(|c| c.query_row("SELECT count(*) FROM mail_messages WHERE account = ?1", [account], |r| r.get::<_, i64>(0)))
        .unwrap_or(0) as usize
}

/// Clear this account's cache, including the search index and derived facts.
pub fn clear(db: &Db, account: &str) -> rusqlite::Result<()> {
    db.with(|c| {
        let tx = c.transaction()?;
        let fact_ids: Vec<i64> = {
            let mut st = tx.prepare("SELECT facts.id FROM facts
                JOIN mail_messages ON facts.source = 'email:' || mail_messages.id WHERE account = ?1")?;
            st.query_map([account], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for id in fact_ids {
            let key = format!("fact:{id}");
            tx.execute("DELETE FROM search WHERE conv_id = ?1", [&key])?;
            tx.execute("DELETE FROM chunks WHERE conv_id = ?1", [&key])?;
            tx.execute("DELETE FROM facts WHERE id = ?1", [id])?;
        }
        tx.execute("DELETE FROM mail_search WHERE mail_id IN (SELECT id FROM mail_messages WHERE account = ?1)", [account])?;
        tx.execute("DELETE FROM mail_messages WHERE account = ?1", [account])?;
        tx.execute("DELETE FROM contacts WHERE account = ?1", [account])?;
        tx.execute("DELETE FROM mail_rules WHERE account = ?1", [account])?;
        tx.commit()
    })
}

/// Drop bodies older than `days` (subject, sender and the reader's summary stay).
pub fn expire_bodies(db: &Db, account: &str, days: i64) {
    let before = crate::schedule::now() - days * 86400;
    let old: Vec<(String, String)> = db
        .with(|c| {
            let mut st = c.prepare("SELECT id, json FROM mail_messages WHERE account = ?2 AND processed = 1 AND date < ?1 AND json LIKE '%\"body\":\"_%'")?;
            let rows = st.query_map(params![before, account], |r| Ok((r.get(0)?, r.get(1)?)))?;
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
pub fn wrote_to(db: &Db, account: &str, recipients: &[(String, String, i64)]) -> rusqlite::Result<()> {
    db.with(|c| {
        let tx = c.transaction()?;
        for (addr, name, at) in recipients.iter().filter(|(addr, _, _)| addr != account) {
            tx.execute(
                "INSERT INTO contacts (account, addr, name, sent, last) VALUES (?1, ?2, ?3, 1, ?4)
                 ON CONFLICT(account, addr) DO UPDATE SET sent = 1, last = max(last, excluded.last),
                     name = CASE WHEN name = '' THEN excluded.name ELSE name END",
                params![account, addr, name, at],
            )?;
        }
        tx.commit()
    })
}

/// Someone the user has written to.
pub fn known(db: &Db, account: &str, addr: &str) -> bool {
    db.with(|c| c.query_row("SELECT sent FROM contacts WHERE account = ?1 AND addr = ?2", params![account, addr], |r| r.get::<_, i64>(0)).optional())
        .ok()
        .flatten()
        .is_some_and(|n| n > 0)
}

/// A known contact with this display name but another address: the sender may be
/// posing as them. Returns that contact's address.
pub fn impersonates(db: &Db, account: &str, name: &str, addr: &str) -> Option<String> {
    let name = name.trim();
    if name.chars().count() < 2 || known(db, account, addr) {
        return None;
    }
    db.with(|c| {
        c.query_row(
            "SELECT addr FROM contacts WHERE account = ?1 AND sent > 0 AND lower(name) = lower(?2) AND addr != ?3 LIMIT 1",
            params![account, name, addr],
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
    fn messages_and_contacts_are_scoped_and_pending_work_survives_retries() {
        let db = crate::db::temp("mail-store");
        let alice = "alice@example.com";
        let bob = "bob@example.com";
        let p = Parsed { id: "alice:same-message".into(), subject: "Project deadline".into(), ..Default::default() };
        assert!(insert(&db, alice, &p, 1, "INBOX").unwrap());
        assert!(!insert(&db, alice, &p, 1, "INBOX").unwrap());
        assert!(search(&db, bob, "deadline", 10).is_empty());
        assert_eq!(search(&db, alice, "deadline", 10).len(), 1);
        assert_eq!(pending(&db, alice, 10).unwrap().len(), 1);

        set_triage(&db, alice, &p.id, &Triage::default()).unwrap();
        assert!(pending(&db, alice, 10).unwrap()[0].triage.is_some());
        finish(&db, alice, &p.id).unwrap();
        assert!(pending(&db, alice, 10).unwrap().is_empty());

        wrote_to(&db, alice, &[("sender@example.com".into(), "Sender".into(), 1)]).unwrap();
        assert!(known(&db, alice, "sender@example.com"));
        assert!(!known(&db, bob, "sender@example.com"));
        clear(&db, bob).unwrap();
        assert_eq!(count(&db, alice), 1);
        clear(&db, alice).unwrap();
        assert_eq!(count(&db, alice), 0);
    }
}
