//! A task asking the user something mid-way: the question goes to Fairy (who answers
//! it herself if she knows, else asks the user), and the answer comes back through
//! `tell_task` (`ComputerUse::answer_ask`).

use super::until_stopped;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// How long a question to the user may stay open.
const ASK_TTL: Duration = Duration::from_secs(20 * 60);

pub(super) struct Reply {
    pub ok: bool,
    pub text: String,
}

/// Pass the question to Fairy (who asks the user, or answers it herself if she knows)
/// and wait for the answer `tell_task` routes back.
pub(super) async fn ask_user(app: &AppHandle, task_id: &str, stop: &Arc<AtomicBool>, args: &Value, paused: &mut Duration) -> Result<Reply, String> {
    let question = args["question"].as_str().map(str::trim).unwrap_or_default().to_string();
    if question.is_empty() {
        return Ok(Reply { ok: false, text: "question 是空的".into() });
    }
    let st = app.state::<super::App>();
    let task = st.tasks.get(task_id).ok_or("任务已结束")?;
    if task.origin == "user" {
        // Return missing information to the caller instead of posting a card
        // in an unrelated conversation or waiting there for twenty minutes.
        return Err(format!("需要用户补充信息，请在当前对话询问：{question}"));
    }
    let title = task.title;
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    st.computer.asks.lock().unwrap().insert(task_id.to_string(), tx);
    crate::log!("computer: ask_user {task_id}: {question}");
    crate::fairy::deliver_event(
        app,
        crate::fairy::Input::Event {
            text: format!(
                "电脑操作任务「{title}」（{task_id}）做到一半停下来问：{question}\n\
                 你知道答案（之前聊过、记忆里有）就直接用 tell_task 回给它；不确定就原样问用户，用户答了再用 tell_task 转给它。它最多等 20 分钟。"
            ),
            approval: None,
            reminder: None,
            delivery: crate::fairy::EventDelivery::Model,
        },
    );
    // Say so on screen: the dock's task bubble and the overlay show the question
    // instead of "using"; the bubble opens the chat where the answer goes.
    crate::cu_overlay::set_asking(app, Some(&question));
    let waited = Instant::now();
    let answer = tokio::time::timeout(ASK_TTL, rx);
    let outcome = match futures_util::future::select(Box::pin(answer), Box::pin(until_stopped(stop))).await {
        futures_util::future::Either::Left((Ok(Ok(a)), _)) => Some(a),
        _ => None,
    };
    *paused += waited.elapsed();
    crate::cu_overlay::set_asking(app, None);
    st.computer.asks.lock().unwrap().remove(task_id);
    if stop.load(Ordering::SeqCst) {
        return Err("已停止".into());
    }
    Ok(match outcome {
        Some(a) => Reply { ok: true, text: format!("用户的回答：{a}\n（这段时间界面可能变了，先 observe 再继续）") },
        None => Reply {
            ok: false,
            text: format!("等了 {} 分钟没有回答。能按最稳妥的方式继续就继续；不能就 finish 说明需要用户决定什么。", ASK_TTL.as_secs() / 60),
        },
    })
}
