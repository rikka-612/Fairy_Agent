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
///
/// Held mode (a `<dir>/agent` folder exists): each call is numbered (`n` in
/// tasks.jsonl) and waits until the script drops `<dir>/agent/<n>.json` with
/// {"answer": ...} or {"error": ...}, so a script can keep tasks running as long as it
/// likes and decide how well they went. At most 3 run at once, as with the real runtime;
/// the rest wait (`started.jsonl` says when each got a place).
pub async fn fake_task(text: &str) -> Option<Result<crate::dsh::TurnResult, String>> {
    let d = dir()?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let held = d.join("agent").is_dir();
    // Numbering continues across restarts of the app (one tasks.jsonl per run).
    let _ = SEQ.compare_exchange(0, std::fs::read_to_string(d.join("tasks.jsonl")).map(|t| t.lines().count() as u64).unwrap_or(0), Ordering::SeqCst, Ordering::SeqCst);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    write_line(&d.join("tasks.jsonl"), json!({"at": crate::schedule::now(), "n": n, "prompt": text}));
    if held {
        // At most 3 at once, the rest wait for a place (as dsh.rs does).
        while RUNNING.try_update(Ordering::SeqCst, Ordering::SeqCst, |r| (r < 3).then_some(r + 1)).is_err() {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        append(&d, json!({"started": n}));
        let f = d.join("agent").join(format!("{n}.json"));
        let v: Value = loop {
            if let Some(v) = std::fs::read_to_string(&f).ok().and_then(|t| serde_json::from_str(&t).ok()) {
                break v;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        };
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        if let Some(e) = v["error"].as_str() {
            return Some(Err(e.to_string()));
        }
        let answer = v["answer"].as_str().unwrap_or_default().to_string();
        return Some(Ok(crate::dsh::TurnResult { answer, steps: Vec::new(), remembered: Vec::new() }));
    }
    let head: String = text.chars().take(120).collect();
    Some(Ok(crate::dsh::TurnResult { answer: format!("（模拟运行时）已按说明完成。说明开头：{head}"), steps: Vec::new(), remembered: Vec::new() }))
}

fn append(d: &std::path::Path, v: Value) {
    write_line(&d.join("started.jsonl"), v);
}

/// One JSON line, whole: tasks starting at once must not interleave their lines.
fn write_line(path: &std::path::Path, v: Value) {
    use std::io::Write;
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = LOCK.lock().unwrap();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{v}\n").as_bytes());
    }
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
            let name = f.file_name().unwrap_or_default().to_owned();
            let target = d.join("out").join(name);
            // A background op (e.g. a turn that waits on a workflow confirmation) runs on
            // its own thread, so later ops can answer it.
            if cmd["background"] == true {
                let app = app.clone();
                std::thread::spawn(move || {
                    let out = run(&app, &cmd);
                    let _ = std::fs::write(target, serde_json::to_string_pretty(&out).unwrap_or_default());
                });
                continue;
            }
            let out = run(&app, &cmd);
            let _ = std::fs::write(target, serde_json::to_string_pretty(&out).unwrap_or_default());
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
        "live_input" => {
            let session = crate::live::live_open(app.clone()).session;
            match crate::live::live_input(app.clone(), session, s("message")) {
                Ok(view) => json!(view),
                Err(error) => json!({"error":error}),
            }
        }
        // Replay an ASR final through the normal Live speech queue. This does
        // not open an audio device or replace an active microphone.
        "live_speech" => {
            let session = crate::live::live_open(app.clone()).session;
            let id = format!("final-{session}");
            let result = crate::live::voice_open(app, session, &id).and_then(|()| {
                let result = crate::live::speech_started(app, session, &id)
                    .and_then(|()| {
                        if let Some(partials)=cmd["partials"].as_array(){
                            for part in partials.iter().filter_map(Value::as_str) {
                                crate::live::speech_partial(app,session,&id,part);
                            }
                        }
                        crate::live::speech_final(app, session, &id, s("message"), false)
                    });
                crate::live::voice_end(app, session, &id);
                result
            });
            match result {
                Ok(()) => json!({"session": session}),
                Err(error) => json!({"error": error}),
            }
        }
        "live_state" => json!(crate::live::live_state(app.clone())),
        "live_stop" => json!(crate::live::live_stop(app.clone(), cmd["session"].as_u64().unwrap_or_default())) ,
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
            let input = match cmd["reply_to"].as_str().map(str::trim).filter(|v| !v.is_empty()) {
                Some(id) => crate::fairy::Input::UserReply { text: s("text"), reply_to: id.to_string() },
                None => crate::fairy::Input::User(s("text")),
            };
            tauri::async_runtime::block_on(crate::fairy::turn(app.clone(), input, None));
            let msgs = st.fairy.messages_for_view(1000);
            let new_msgs: Vec<_> = msgs.iter().skip(before).collect();
            let user_msg = new_msgs.iter().find(|m| m.role == "user").map(|m| json!({"id": m.id, "reaction": m.reaction, "reply_to": m.reply_to}));
            let fairy_msgs: Vec<_> = new_msgs.iter().filter(|m| m.role == "fairy").collect();
            let reply: Vec<String> = fairy_msgs.iter().map(|m| m.text.clone()).collect();
            let consent = fairy_msgs.iter().rev().find_map(|m| m.computer_consent.clone());
            json!({
                "reply": reply.join("\n"),
                "user_msg": user_msg,
                "consent": consent,
                "held": crate::fairy::pending_mail_approval(&st.fairy)
            })
        }
        "approve" => {
            let task_id = s("task_id");
            let allow = cmd["allow"].as_bool().unwrap_or(false);
            let ok = st.tasks.answer(&task_id, allow).is_some();
            json!({"ok": ok})
        }
        "wait_task" => {
            let task_id = s("task_id");
            let max = Duration::from_secs(cmd["max"].as_u64().unwrap_or(180));
            let start = std::time::Instant::now();
            let mut last = None;
            while start.elapsed() < max {
                if let Some(t) = st.tasks.get(&task_id) {
                    let active = t.state.active();
                    last = Some(t);
                    if !active {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            wait_idle(Duration::from_secs(20));
            let msgs = st.fairy.messages_for_view(20);
            let last_fairy = msgs.iter().rev().find(|m| m.role == "fairy").map(|m| m.text.clone());
            json!({"task": last, "last_fairy": last_fairy})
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
        // The computer "slept" for the last `seconds` (wake.rs).
        "sleep" => {
            let now = crate::tasks::now_ms();
            crate::wake::record(now - cmd["seconds"].as_u64().unwrap_or(1) * 1000, now);
            json!({"ok": true})
        }
        "dump" => dump(app),
        // Browser bridge: a fresh pairing code and the port, as the pairing card shows.
        "bridge" => {
            if cmd["renew"] == true { let _ = st.workflows.renew_code(); }
            st.workflows.eval_state(app)
        }
        // Wait for a workflow confirmation card; answer it when `allow` is given.
        "checkpoint" => {
            let max = Duration::from_secs(cmd["max"].as_u64().unwrap_or(300));
            let start = std::time::Instant::now();
            let code = loop {
                if let Some(code) = st.workflows.checkpoint_code() { break Some(code) }
                if start.elapsed() > max { break None }
                std::thread::sleep(Duration::from_millis(300));
            };
            let Some(code) = code else { return json!({"pending": false}) };
            let text = st.fairy.all_messages().iter().rev()
                .find(|m| m.action_approval.as_ref().is_some_and(|a| a.code == code)).map(|m| m.text.clone());
            let answered = cmd["allow"].as_bool().map(|allow| st.workflows.answer_pending_checkpoint(app, allow));
            json!({"pending": true, "text": text, "answered": answered})
        }
        "workflows" => st.workflows.eval_state(app),
        other => json!({"error": format!("unknown op {other}")}),
    }
}

fn dump(app: &AppHandle) -> Value {
    let st = app.state::<App>();
    let main: Vec<Value> = st
        .fairy
        .all_messages()
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "role": m.role,
                "text": m.text,
                "taint": m.taint,
                "reminder": m.reminder,
                "reply_to": m.reply_to,
                "reaction": m.reaction,
                "computer_consent": m.computer_consent,
            })
        })
        .collect();
    let schedule: Vec<Value> = st
        .schedule
        .all()
        .iter()
        .map(|x| json!({"id": x.id, "kind": x.kind, "title": x.title, "text": x.text, "by": x.by, "at": x.rule.describe(), "next": x.next_run, "mail": x.mail, "sender": x.sender, "prompt": x.prompt, "source": x.source}))
        .collect();
    let mails: Vec<Value> = st.mail.recent(0, 1000)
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
    let tasks: Vec<Value> = st.tasks.by_origin("fairy").iter().map(|t| json!({"id": t.id, "title": t.title, "state": format!("{:?}", t.state), "question": t.question, "conv": t.conv_id, "error": t.error})).collect();
    let rules: Vec<Value> = crate::mail::rules::all(&st.db, &st.mail.mailbox()).iter().map(|r| json!({"target": r.target, "action": r.action})).collect();
    let profile = st.memory.profile();
    json!({"main": main, "schedule": schedule, "mails": mails, "facts": facts, "tasks": tasks, "rules": rules, "profile": profile})
}
