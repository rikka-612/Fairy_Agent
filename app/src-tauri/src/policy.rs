//! User turns execute directly. An external notification is not a user turn.
use crate::autoreview;
use serde_json::Value;

fn risky_goal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    autoreview::destructive(text, "").is_some() ||
        ["删掉", "删除", "清空", "清除所有", "移入废纸篓", "移到回收站", "格式化磁盘",
         "强推", "强制推送", "抹掉", "付款", "转账", "支付订单", "下单购买", "发送密钥",
         "上传私钥", "delete ", "wipe ", "transfer funds", "place order", "make payment",
         "send password", "upload private key"].iter().any(|s| lower.contains(s))
}

pub(crate) fn needs_confirmation(
    user: Option<&str>, name: &str, args: &Value, mcp_write: bool, fresh_web: bool,
) -> bool {
    if user.is_some() { return false; }
    if fresh_web || mcp_write || crate::mcp::USER_ONLY.contains(&name) { return true; }
    if name == "file_ops" && args["ops"].as_array().is_some_and(|ops|
        ops.iter().any(|op| op["op"].as_str().is_some_and(|v| v.trim().eq_ignore_ascii_case("trash")))) {
        return true;
    }
    matches!(name, "remember" | "wechat_send_file" | "start_computer_use" | "workflow_run" |
        "update_settings" | "mail_disconnect" | "chatgpt_disconnect" | "wechat_disconnect" | "qq_disconnect")
        || (matches!(name, "start_task" | "tell_task" | "schedule_add" | "plan_followup")
            && risky_goal(&args.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn user_tools_do_not_request_approval() {
        let args = serde_json::json!({"ops":[{"op":"trash"}],"goal":"delete a file"});
        for name in ["start_computer_use","start_task","tell_task","file_ops","workflow_run","screenshot","mcp_write"] {
            assert!(!needs_confirmation(Some("run"), name, &args, name == "mcp_write", true));
        }
        assert!(needs_confirmation(None,"start_computer_use",&args,false,false));
        assert!(needs_confirmation(None,"file_ops",&args,false,false));
        assert!(!needs_confirmation(None,"task_status",&args,false,false));
    }
}
