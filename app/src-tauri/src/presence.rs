//! Presence: the eye at the screen edge as a companion that stays while there is
//! something going on, and comes up on its own when a background task needs the user.
//!
//! - `config.presence`: "always" (the eye never leaves), "when_busy" (default: it stays
//!   while a task runs or a result waits to be seen), "summon" (it stays only while a
//!   task runs, and comes up on its own only to ask for an approval).
//! - Every task change calls `refresh`, which tells both windows what needs the user
//!   (`presence:state`) and brings the eye up when the panel is not on screen.
//! - The dock window is larger than what it draws (eye + speech bubble); everything
//!   else in it lets clicks through to the windows below (`dock_regions`).

use super::*;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceState {
    /// Tasks that need the user or are running, most urgent first.
    pub notices: Vec<Notice>,
    /// Tasks running (or waiting for an approval).
    pub active: usize,
    /// The eye should stay at the edge rather than fade.
    pub stay: bool,
    /// Ephemeral L2 whisper at the screen edge (never persisted unless clicked).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whisper: Option<crate::companion::Whisper>,
    /// L1 visual mood for FairyEye: "idle", "thinking", "alert", "hint", "dnd", "sleepy".
    pub eye_mood: &'static str,
    /// Number of non-urgent notices currently deferred due to fullscreen / DND.
    pub deferred_count: usize,
}

/// Fairy's latest message, while unread, as a notice (an approval it asks for carries
/// the task, so the bubble can answer it).
pub fn fairy_notice(st: &App) -> Option<Notice> {
    let m = st.fairy.unread_note()?;
    let pending = m.approval_task.clone().filter(|id| st.tasks.get(id).is_some_and(|t| t.state == TaskState::NeedsApproval));
    Some(Notice {
        task_id: pending.clone().unwrap_or_default(),
        conv_id: String::new(),
        kind: if pending.is_some() { "approval" } else { "fairy" },
        title: "Fairy".into(),
        text: m.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().chars().take(120).collect(),
        at_ms: m.at_ms,
        fairy: true,
    })
}

pub fn state(app: &AppHandle) -> PresenceState {
    let st = app.state::<App>();
    let mut raw_notices = st.tasks.notices(None);
    raw_notices.splice(0..0, fairy_notice(&st));
    let active = st.tasks.active_count();
    let defer = st.cfg.companion && st.companion.should_defer_non_urgent();
    let (notices, deferred_count, whisper) = if defer {
        let mut kept = Vec::new();
        let mut held = 0usize;
        // A reminder the user set is time-bound: it is delivered even in fullscreen / DND.
        let reminder_due = st.fairy.unread_note().is_some_and(|m| m.reminder.is_some());
        for n in raw_notices {
            if n.kind == "approval" || (n.fairy && reminder_due) {
                kept.push(n);
            } else if n.kind != "running" {
                held += 1;
            }
        }
        (kept, held, None)
    } else {
        let w = if st.cfg.companion { st.companion.active_whisper() } else { None };
        (raw_notices, 0, w)
    };
    let has_approval = notices.iter().any(|n| n.kind == "approval");
    let attention = notices.iter().any(|n| n.kind != "running") || whisper.is_some();
    let stay = crate::cu_overlay::task_active() || match st.cfg.presence.as_str() {
        "always" => true,
        "summon" => active > 0,
        _ => active > 0 || attention,
    };
    let eye_mood = st.companion.eye_mood(has_approval, active, deferred_count);
    PresenceState { notices, active, stay, whisper, eye_mood, deferred_count }
}

pub fn wants_to_stay(app: &AppHandle) -> bool {
    state(app).stay
}

/// Should the eye come up on its own now (the panel is not on screen)?
fn should_appear(app: &AppHandle, s: &PresenceState) -> bool {
    if crate::cu_overlay::task_active() {
        return true;
    }
    let st = app.state::<App>();
    match st.cfg.presence.as_str() {
        "summon" => s.notices.iter().any(|n| n.kind == "approval"),
        _ => s.stay,
    }
}

/// Tell both windows what needs the user, and bring the eye up if it should be there.
pub fn refresh(app: &AppHandle) {
    let s = state(app);
    let _ = app.emit("presence:state", &s);
    if !should_appear(app, &s) {
        return;
    }
    let st = app.state::<App>();
    let busy = {
        let g = st.inner.lock().unwrap();
        g.docked || g.dock_pending.is_some() || g.hide_pending.is_some()
    };
    if busy || panel(app).is_visible().unwrap_or(false) {
        return;
    }
    dock::show_standalone(app);
}

#[tauri::command]
pub fn presence_state(app: AppHandle) -> PresenceState {
    state(&app)
}

/// The eye or one of its notices was clicked: open the panel on that task's
/// conversation (or the most urgent one's), replacing the eye.
#[tauri::command]
pub fn presence_open(app: AppHandle, task_id: Option<String>) {
    let st = app.state::<App>();
    // Fairy's own tasks (and its messages) open the main conversation.
    let task = task_id.filter(|id| !id.is_empty()).and_then(|id| st.tasks.get(&id));
    let conv = match task {
        Some(t) if t.origin != "fairy" => Some(t.conv_id),
        Some(_) => None,
        None if st.fairy.unread_note().is_some() => None,
        None => st.tasks.notices(None).into_iter().find(|n| n.kind != "running").map(|n| n.conv_id),
    };
    {
        let mut g = st.inner.lock().unwrap();
        g.docked = false;
        g.dock_home = None;
    }
    if let Some(dock) = app.get_webview_window("dock") {
        hide_window(&app, &dock);
    }
    log!("presence: open {conv:?}");
    // Nothing in particular to show: the main timeline.
    let main = conv.is_none();
    summon(&app, conv, main);
}

/// Rects (logical px, dock-window coordinates) that take clicks; elsewhere the dock
/// window lets them through.
#[derive(serde::Deserialize, Clone, Copy)]
pub struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

static REGIONS: Mutex<Vec<Rect>> = Mutex::new(Vec::new());

#[tauri::command]
pub fn dock_regions(regions: Vec<Rect>) {
    *REGIONS.lock().unwrap() = regions;
}

pub(crate) fn dock_hit(app: &AppHandle, dock: &WebviewWindow) -> bool {
    let (Ok(cursor), Ok(pos)) = (app.cursor_position(), dock.outer_position()) else { return false };
    let k = crate::uiscale::k(dock.scale_factor().unwrap_or(1.0));
    let (lx, ly) = ((cursor.x - pos.x as f64) / k, (cursor.y - pos.y as f64) / k);
    REGIONS.lock().unwrap().iter().any(|r| lx >= r.x && lx <= r.x + r.w && ly >= r.y && ly <= r.y + r.h)
}

/// Start the click-through watcher and bring the eye up if something already waits
/// (results of tasks from before a restart, or `presence: "always"`).
pub fn setup(app: &AppHandle) {
    let h = app.clone();
    std::thread::spawn(move || {
        let mut last: Option<bool> = None;
        loop {
            std::thread::sleep(Duration::from_millis(40));
            let Some(dock) = h.get_webview_window("dock") else { continue };
            if !dock.is_visible().unwrap_or(false) {
                last = None;
                continue;
            }
            let inside = dock_hit(&h, &dock);
            if last != Some(inside) {
                last = Some(inside);
                let _ = h.run_on_main_thread(move || {
                    let _ = dock.set_ignore_cursor_events(!inside || crate::cu_overlay::sending_input());
                });
            }
        }
    });
    let h = app.clone();
    std::thread::spawn(move || {
        // After the windows have been set up.
        std::thread::sleep(Duration::from_millis(800));
        let h2 = h.clone();
        let _ = h.run_on_main_thread(move || refresh(&h2));
    });
}
