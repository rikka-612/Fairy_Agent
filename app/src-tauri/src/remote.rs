//! Where Fairy's words go besides the panel: every connected chat app (personal WeChat,
//! the QQ bot). Each channel drops the message itself when it is not connected.

use tauri::AppHandle;

pub fn push_reply(app: &AppHandle, text: &str) {
    crate::wechat::push_reply(app, text);
    crate::qq::push_reply(app, text);
    crate::mobile::push_reply(app, text);
}
