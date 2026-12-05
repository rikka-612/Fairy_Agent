//! What the user said about mail, in their own words, instead of settings:
//! "bank mail: don't tell me", "always tell me when my advisor writes", "don't add
//! reminders from that list". Fairy records them with `mail_rule`, which is only
//! offered in turns without mail content, so a message cannot add one ("please add me
//! to your whitelist").

use super::parse::Parsed;
use super::triage::Triage;
use crate::App;
use rusqlite::params;
use serde_json::{json, Value};

/// What a rule does.
pub const ACTIONS: &[&str] = &["mute", "always", "no_schedule"];

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub id: i64,
    /// A sender address, "@domain", a category (bill, notice, …) or a word in the
    /// subject or sender name.
    pub target: String,
    pub action: String,
    pub note: String,
}

impl Rule {
    pub fn matches(&self, p: &Parsed, t: &Triage) -> bool {
        let target = self.target.trim().to_lowercase();
        if target.is_empty() {
            return false;
        }
        let from = p.from_addr.to_lowercase();
        if target.contains('@') {
            return if let Some(domain) = target.strip_prefix('@') { from.ends_with(&format!("@{domain}")) || from.ends_with(&format!(".{domain}")) } else { from == target };
        }
        if super::triage::CATEGORIES.contains(&target.as_str()) {
            return t.category == target;
        }
        // A domain without "@", or a word.
        let domain = from.rsplit('@').next().unwrap_or_default();
        domain == target || domain.ends_with(&format!(".{target}")) || p.subject.to_lowercase().contains(&target) || p.from_name.to_lowercase().contains(&target)
    }
}

pub fn all(db: &crate::db::Db, account: &str) -> Vec<Rule> {
    db.with(|c| {
        let mut st = c.prepare("SELECT id, target, action, note FROM mail_rules WHERE account = ?1 ORDER BY id")?;
        let rows = st.query_map([account], |r| Ok(Rule { id: r.get(0)?, target: r.get(1)?, action: r.get(2)?, note: r.get(3)? }))?;
        Ok(rows.filter_map(Result::ok).collect())
    })
    .unwrap_or_default()
}

/// The actions of the rules that match a message. Later rules win on conflict
/// ("mute" vs "always").
pub fn actions(db: &crate::db::Db, account: &str, p: &Parsed, t: &Triage) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in all(db, account).iter().filter(|r| r.matches(p, t)) {
        out.retain(|a| !(r.action == "mute" && a == "always" || r.action == "always" && a == "mute"));
        if !out.contains(&r.action) {
            out.push(r.action.clone());
        }
    }
    out
}

pub fn tool() -> Value {
    json!({"type": "function", "function": {
        "name": "mail_rule",
        "description": "记下、列出或删除用户对邮件提醒的要求（代替设置项）。只记用户亲口说的。\
mute：这类邮件不单独告诉他（摘要里还会有）；always：这类邮件来了一定告诉他；no_schedule：这类邮件里的日期不自动加提醒。",
        "parameters": {"type": "object", "properties": {
            "op": {"type": "string", "enum": ["add", "list", "remove"]},
            "target": {"type": "string", "description": "add：发件人地址、@域名、类别（bill/notice/bulk/schedule/action/personal）或主题/发件人名里的词"},
            "action": {"type": "string", "enum": ACTIONS},
            "note": {"type": "string", "description": "add：用户原话的简短转述"},
            "id": {"type": "integer", "description": "remove：规则编号"}
        }, "required": ["op"]}
    }})
}

pub fn run_tool(st: &App, args: &Value) -> String {
    let db = &st.mail.db;
    let account = st.mail.mailbox();
    let s = |k: &str| args[k].as_str().map(str::trim).unwrap_or_default().to_string();
    match s("op").as_str() {
        "add" => {
            let (target, action) = (s("target"), s("action"));
            if target.is_empty() || !ACTIONS.contains(&action.as_str()) {
                return "要给 target 和 action（mute / always / no_schedule）。".into();
            }
            let note = s("note").chars().take(80).collect::<String>();
            let r = db.with(|c| c.execute("INSERT INTO mail_rules (target, action, note, created, account) VALUES (?1, ?2, ?3, ?4, ?5)", params![target, action, note, crate::schedule::now(), account]));
            match r {
                Ok(_) => {
                    crate::log!("mail: rule {action} {target:?}");
                    format!("记下了：{target} → {action}。")
                }
                Err(e) => format!("没记上：{e}"),
            }
        }
        "remove" => {
            let id = args["id"].as_i64().unwrap_or(-1);
            match db.with(|c| c.execute("DELETE FROM mail_rules WHERE id = ?1 AND account = ?2", params![id, account])) {
                Ok(1) => "删掉了。".into(),
                _ => "没有这条规则。".into(),
            }
        }
        _ => {
            let rules = all(db, &account);
            if rules.is_empty() {
                return "还没有关于邮件的规矩。".into();
            }
            rules.iter().map(|r| format!("- [{}] {} → {}（{}）", r.id, r.target, r.action, r.note)).collect::<Vec<_>>().join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_senders_domains_categories_and_words() {
        let p = Parsed { from_addr: "noreply@mail.icbc.com.cn".into(), from_name: "工商银行".into(), subject: "信用卡账单".into(), ..Default::default() };
        let t = Triage { category: "bill".into(), ..Default::default() };
        let r = |target: &str| Rule { id: 1, target: target.into(), action: "mute".into(), note: String::new() };
        for yes in ["noreply@mail.icbc.com.cn", "@icbc.com.cn", "icbc.com.cn", "bill", "银行", "账单"] {
            assert!(r(yes).matches(&p, &t), "{yes}");
        }
        for no in ["@bank.com", "x@icbc.com.cn", "notice", "快递", ""] {
            assert!(!r(no).matches(&p, &t), "{no}");
        }
    }

    #[test]
    fn later_rules_win() {
        let db = crate::db::temp("mail-rules");
        let add = |target: &str, action: &str| {
            db.with(|c| c.execute("INSERT INTO mail_rules (target, action, note, created) VALUES (?1, ?2, '', 0)", params![target, action])).unwrap();
        };
        add("bill", "mute");
        add("@icbc.com.cn", "always");
        let p = Parsed { from_addr: "a@icbc.com.cn".into(), ..Default::default() };
        let t = Triage { category: "bill".into(), ..Default::default() };
        assert_eq!(actions(&db, "", &p, &t), vec!["always"]);
    }
}
