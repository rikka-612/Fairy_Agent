//! Dev builds only: drive the app from a script, for end-to-end evaluations of Fairy
//! (eval/mailsim). Active only when `RIKKA_EVAL_DIR` is set; run such an instance with
//! its own `HOME` so it never touches the user's data.
//!
//! The script drops `<dir>/in/<n>.json` ({"op": ...}); the result appears as
//! `<dir>/out/<n>.json`. Ops: connect, sync, say, wait, fire_due, digest, dump.
//! Agent tasks are faked (`fake_task`): recorded to `<dir>/tasks.jsonl`, never run.

use crate::App;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{AppHandle, Manager};

fn dir() -> Option<PathBuf> {
    std::env::var_os("RIKKA_EVAL_DIR").map(PathBuf::from)
}

/// Under evaluation: what an agent task would have been asked, and a canned report.
pub fn fake_task(text: &str) -> Option<Result<crate::dsh::TurnResult, String>> {
    let d = dir()?;
    let line = json!({"at": crate::schedule::now(), "prompt": text}).to_string();
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join("tasks.jsonl")) {
        let _ = writeln!(f, "{line}");
    }
    let head: String = text.chars().take(120).collect();
    Some(Ok(crate::dsh::TurnResult { answer: format!("（模拟运行时）已按说明完成。说明开头：{head}"), steps: Vec::new(), remembered: Vec::new() }))
}

pub fn setup(app: &AppHandle) {
    let Some(d) = dir() else { return };
    let app = app.clone();
    let _ = std::fs::create_dir_all(d.join("in"));
    let _ = std::fs::create_dir_all(d.join("out"));
    log!("evaldrive: watching {}", d.display());
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(200));
        let Ok(entries) = std::fs::read_dir(d.join("in")) else { continue };
        let mut files: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
        files.sort();
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else { continue };
            let _ = std::fs::remove_file(&f);
            let cmd: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let out = run(&app, &cmd);
            let name = f.file_name().unwrap_or_default().to_owned();
            let _ = std::fs::write(d.join("out").join(name), serde_json::to_string_pretty(&out).unwrap_or_default());
        }
    });
}

/// Wait until no Fairy turn is running or queued (for 2 s in a row), at most `max`.
fn wait_idle(max: Duration) -> bool {
    let start = std::time::Instant::now();
    let mut quiet = 0;
    while start.elapsed() < max {
        std::thread::sleep(Duration::from_millis(250));
        if crate::fairy::IN_FLIGHT.load(Ordering::SeqCst) == 0 {
            quiet += 1;
            if quiet >= 8 {
                return true;
            }
        } else {
            quiet = 0;
        }
    }
    false
}

fn run(app: &AppHandle, cmd: &Value) -> Value {
    let st = app.state::<App>();
    let s = |k: &str| cmd[k].as_str().unwrap_or_default().to_string();
    log!("evaldrive: {}", cmd["op"]);
    match s("op").as_str() {
        "connect" => {
            let r = tauri::async_runtime::block_on(crate::mail::mail_connect(app.clone(), s("address"), s("password"), Some(s("server")), None));
            json!({"ok": r.ok, "error": r.error})
        }
        "sync" => {
            crate::mail::sync_waiting(app);
            json!({"ok": true})
        }
        "say" => {
            let before = st.fairy.messages_for_view(1000).len();
            tauri::async_runtime::block_on(crate::fairy::turn(app.clone(), crate::fairy::Input::User(s("text")), None));
            let msgs = st.fairy.messages_for_view(1000);
            let reply: Vec<String> = msgs.iter().skip(before).filter(|m| m.role == "fairy").map(|m| m.text.clone()).collect();
            json!({"reply": reply.join("\n"), "held": st.fairy.held.lock().unwrap().as_ref().map(|h| json!({"tool": h.0, "parts": h.1}))})
        }
        "wait" => json!({"idle": wait_idle(Duration::from_secs(cmd["max"].as_u64().unwrap_or(600)))}),
        "fire_due" => {
            let until = crate::schedule::now() + cmd["hours"].as_i64().unwrap_or(24) * 3600;
            let due: Vec<crate::schedule::Item> = st.schedule.upcoming().into_iter().filter(|x| x.next_run.is_some_and(|t| t <= until)).collect();
            let mut fired = Vec::new();
            for it in due {
                if crate::schedule::fire_now(app, &it.id) {
                    fired.push(json!({"id": it.id, "title": it.title, "kind": it.kind, "by": it.by}));
                }
            }
            json!({"fired": fired})
        }
        "digest" => {
            crate::mail::digest(app);
            json!({"ok": true})
        }
        "dump" => dump(app),
        other => json!({"error": format!("unknown op {other}")}),
    }
}

fn dump(app: &AppHandle) -> Value {
    let st = app.state::<App>();
    let main: Vec<Value> = st.fairy.all_messages().iter().map(|m| json!({"role": m.role, "text": m.text, "taint": m.taint, "reminder": m.reminder})).collect();
    let schedule: Vec<Value> = st
        .schedule
        .all()
        .iter()
        .map(|x| json!({"id": x.id, "kind": x.kind, "title": x.title, "text": x.text, "by": x.by, "at": x.rule.describe(), "next": x.next_run, "mail": x.mail, "sender": x.sender, "prompt": x.prompt, "source": x.source}))
        .collect();
    let mails: Vec<Value> = crate::mail::store::recent(&st.db, 0, 1000)
        .iter()
        .map(|m| json!({"id": m.mail.id, "from": m.mail.from_addr, "subject": m.mail.subject, "verified": m.mail.verified, "bulk": m.mail.bulk, "status": m.status, "triage": m.triage.as_ref().map(|t| serde_json::to_value(t).unwrap_or_default())}))
        .collect();
    let facts: Vec<Value> = st
        .db
        .with(|c| {
            let mut q = c.prepare("SELECT text, source FROM facts ORDER BY id")?;
            let rows = q.query_map([], |r| Ok(json!({"text": r.get::<_, String>(0)?, "source": r.get::<_, String>(1)?})))?;
            Ok(rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();
    let tasks: Vec<Value> = st.tasks.by_origin("fairy").iter().map(|t| json!({"id": t.id, "title": t.title, "state": format!("{:?}", t.state)})).collect();
    let rules: Vec<Value> = crate::mail::rules::all(&st.db).iter().map(|r| json!({"target": r.target, "action": r.action})).collect();
    let profile = st.memory.profile();
    json!({"main": main, "schedule": schedule, "mails": mails, "facts": facts, "tasks": tasks, "rules": rules, "profile": profile})
}
