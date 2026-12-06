use crate::db::{Db, DocStore};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::State;

type ChecklistStates = HashMap<String, bool>;

pub struct Checklists(Mutex<DocStore>);

impl Checklists {
    pub fn new(db: Arc<Db>) -> Self {
        Self(Mutex::new(DocStore::new(db, "checklists")))
    }

    fn toggle(&self, msg_id: &str, item_id: &str, done: bool) -> Result<(), String> {
        if msg_id.trim().is_empty() || msg_id.contains(':') || item_id.trim().is_empty() {
            return Err("无效的清单项目。".into());
        }
        // Keep the read and write together when different items are toggled at once.
        let store = self.0.lock().unwrap();
        let mut states: ChecklistStates = store.load(None).unwrap_or_default();
        states.insert(format!("{msg_id}:{item_id}"), done);
        store.try_save(&states)
    }

    fn load(&self) -> ChecklistStates {
        self.0.lock().unwrap().load(None).unwrap_or_default()
    }
}

#[tauri::command]
pub fn checklist_toggle(
    state: State<'_, Checklists>,
    msg_id: String,
    item_id: String,
    done: bool,
) -> Result<(), String> {
    state.toggle(&msg_id, &item_id, done)
}

#[tauri::command]
pub fn checklists_state(state: State<'_, Checklists>) -> ChecklistStates {
    state.load()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_round_trip_through_sqlite_and_keep_false_overrides() {
        let db = crate::db::temp("checklists");
        let path = db.with(|conn| Ok(std::path::PathBuf::from(conn.path().unwrap()))).unwrap();
        let checklists = Checklists::new(db.clone());
        assert!(checklists.load().is_empty());
        checklists.toggle("message-a", "1", true).unwrap();
        checklists.toggle("message-a", "2", true).unwrap();
        checklists.toggle("message-b", "1", true).unwrap();
        assert_eq!(Checklists::new(db.clone()).load().get("message-a:1"), Some(&true));

        checklists.toggle("message-a", "1", false).unwrap();
        drop(checklists);
        drop(db);
        let reopened = Arc::new(Db::open(&path).unwrap());
        assert_eq!(
            Checklists::new(reopened).load(),
            HashMap::from([
                ("message-a:1".into(), false),
                ("message-a:2".into(), true),
                ("message-b:1".into(), true),
            ])
        );
    }
}
