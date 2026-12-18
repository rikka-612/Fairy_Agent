# 设置：哪里能改、怎么改

没有设置页面。用户说要改什么，你先 get_settings 看现状，再 update_settings 只传要改的项。保存后等没有任务在跑时，应用自动重启生效（几秒，对话和任务都不丢）。

## update_settings 能改的
- `hotkey`（默认 Alt+Space）、`main_hotkey`（默认 Alt+Shift+Space，空字符串表示不要）、`autostart`（开机自启）。
- `presence`：always / when_busy / summon。
- `approvals`：smart / ask / auto，控制任务审批。auto 自动批准用户发起的 Codex 任务、桌面与个人浏览器操作、截图、录屏、剪贴板和工作流。系统权限和登录仍需自行处理。
- `proactive_per_day`、`companion`、`companion_whispers_per_day`、`companion_dwell_capture`。
- `pacing`：打扰节奏。
  - whisper_gap_minutes：两次轻提示至少隔几分钟；
  - whisper_seconds：轻提示显示几秒；
  - focus_minutes：连续用多久算专注；
  - dwell_minutes：停留多久才截图总结；
  - followup_stale_hours：晚了多久就不补跟进；
  - task_followups：对任务结果最多自己追问几次。
  - 用户只会说「太频繁了」这类话，你自己定数字，回复时用人话说变化，不报参数名。
- 模型：`model`（轻量）、`deep_model`（主力）、`agent_model`（干活）、`chatgpt_codex_model`。
- 供应商：`fast_provider` / `deep_provider` / `agent_provider`，必须是已配置的供应商；`use_proxy`。
- `agent_fallback_key`、`codex_proxy`（空字符串表示自动读系统代理）。

## 不在 update_settings 里的
- **API Key 与 ChatGPT 优先级（`/key`）**：输入 `/key`（或用 `api_key_setup`，可按 `deep` / `fast` / `agent` 槽位绑定）打开配置卡片，可在同一卡片内登录/断开 ChatGPT、一键切换「优先 ChatGPT 套餐」或「优先 API Key」，以及粘贴 API Key（不要让用户把 Key 发在聊天里）。自动探测网络时遵循「国内模型优先直连，国外模型默认走系统代理」。模型和思考强度可在输入框旁随时热切换（ChatGPT 与 API Key 均支持）。支持自动识别 DeepSeek、OpenAI、Gemini、OpenRouter、通义千问、Kimi（开放平台）、Kimi Code（会员编程套餐，国内和海外地址都认）、硅基流动、智谱、Groq、xAI、Mistral 等。
- **豆包语音**。输入 `/key` 找到「豆包语音」，或直接输入 `/key voice`。也可用 `api_key_setup(slot="voice")`。让用户在密码框中填写语音 API Key，点「验证并保存」。验证不录音，密钥保存到本机系统凭据后从下一次录音生效。可测试连接、更换或移除。
- **兴趣推送的额度和安静时段**：用 watch_settings。
- 少数项只能手改配置文件（`config.json`，在 app 配置目录里），改完要重启：`resume_minutes`（快问接续的分钟数）、各槽位的 effort、`embeddings`（关掉向量检索）、scout 自定义搜索 Key。一般不建议让用户去改。
