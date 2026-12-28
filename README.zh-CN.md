<div align="center">

<img src="app/src-tauri/icons/icon.png" width="96" height="96" alt="Fairy" />

<h1>Fairy</h1>

一个 macOS 和 Windows 上的桌面助手。平时缩成屏幕边上的一只小眼睛，需要时叫出来。

[English](README.md) · **简体中文**

</div>

做 Fairy 是因为我不想再多开一个浏览器标签页来用 AI。按 `Alt+Space`（Mac 上是 `Option+Space`），手边就会弹出一个输入框。它知道你当前在哪个窗口、选中了什么文字、在哪个文件夹，所以直接问就行。简单的问题当场回答，费时间的活交给后台去做，做完再告诉你。

这是个人项目，我自己每天在用，但难免还有粗糙的地方。

## 能做什么

- **结合屏幕回答问题**：会读当前窗口、选中文字和路径。只有问题需要看画面，或者你自己贴了图，才会截图。
- **回复内画示意图与图表**：问原理、流程、架构或对比时，直接在对话里绘制内置设计系统的矢量示意图（`svg`）和数据图（`plot`），自动适配深浅色主题。
- **后台任务（Codex）**：整理文件、跑命令、读网页查资料、翻代码仓库之类的事放到后台做，不影响你继续聊天。用户发起的任务自动批准，包括文件更改和工作目录外的操作。机器睡眠或重启打断的任务会自动续做。
- **独立后台浏览器与扩展**：需要在网页上点击、填表、下载时，在 Fairy 自己隔离的 Chrome/Edge 后台浏览器（CDP）里静默完成，不碰你日常浏览器；下载的文件自动存到「下载/Fairy」并做文件头校验，遇到登录或验证码时再弹出让你亲自完成。配合浏览器扩展（`browser-extension/`）也能读你当前标签页或在你的浏览器里跑工作流。
- **桌面操控（Computer Use）**：可以在其他桌面软件里甚至整个桌面上观察、点击和输入，并支持本地命令行（Windows PowerShell / macOS zsh）。短对话直接执行桌面操作，步骤和结果保留在原对话。按 `Esc` 随时停止。
- **手边工具箱（Fairy Kit）与自制工具**：内置找文件、可撤销批量整理、压缩、格式转换（含 Office/PDF）、打印、二维码、截图/录屏/标注、OCR、剪贴板历史、文件夹监控、学术论文查询等工具，并通过本机 MCP 服务共享给后台 Codex 任务；Fairy 还能给自己编写并安装 `x_*` 脚本工具（安装前自动安全审查）。
- **微信、QQ、邮件与日程**：支持绑定个人微信（可手机对话派活、把电脑文件发回微信）和自己的官方 QQ 机器人；接入 IMAP 邮箱（QQ、163、Gmail、iCloud 等）后会自动挑出要紧邮件，并把会议邀请按正确时区加进日程。
- **语音输入**支持[豆包实时语音识别](docs/fairy-live.md#配置)。在「设置 → 语音转写」验证并保存语音密钥，下次录音生效。配置后，录音会发往豆包转写。Live 开麦后按句提交，普通聊天可编辑再发送。没有密钥时，普通聊天沿用本地 Whisper。
- **记忆**：聊过的内容和它了解到的你的情况存在本地 SQLite，用全文加向量检索。它会定期整理，删掉过时的内容。
- Fairy 会**关注你感兴趣的事**。它可以围绕新兴趣查一次资料，也可以长期跟进一个话题。遇到值得分享的进展或知识，它会结合你在意的细节讲给你听。通过搜索找到的内容会附上来源链接。
- **不打扰**：你全屏或专注的时候，不急的提醒会等你空下来再说。
- **设置**。点击左上角图钉右侧的齿轮，管理 ChatGPT、API Key 和 Live 模型。改快捷键、切换对话模型、安装 skill 也可以直接跟 Fairy 说。

## 下载

Windows：到 [Releases](https://github.com/rikka-612/Fairy_Agent/releases/latest) 下载 `Fairy_x.y.z_x64-setup.exe`（安装程序）或独立的 `Fairy.exe`。安装程序只装在当前用户下，不需要管理员权限。

安装包没有代码签名，第一次运行时 Windows 可能会提示「Windows 已保护你的电脑」，点**更多信息**，再点**仍要运行**就行。

Mac 暂时没有安装包，需要按下面的步骤自己编译。

## 开始使用

第一次打开可以直接**登录 ChatGPT 账号**（Plus/Pro 套餐可直接驱动主对话和后台 Codex 任务），也可以填一个 **API Key**。下面这些厂商都能自动识别，并配好默认模型：DeepSeek、OpenAI、Gemini、OpenRouter、通义千问、Kimi、硅基流动、智谱 GLM、Groq、xAI、Mistral、Together、Fireworks、Cerebras、MiniMax、阶跃星辰、零一万物、火山方舟。两者可以同时配，套餐额度用完会自动回退到 API Key。

关注功能的联网搜索支持 DeepSeek 或 ChatGPT 登录后的托管搜索。

Intel/AMD 的发行版构建使用 AVX2 优化本地模型推理。

## 编译

需要 [Node.js](https://nodejs.org/)、[pnpm](https://pnpm.io/)、[Rust](https://www.rust-lang.org/) 和 [Tauri 2 的编译环境](https://v2.tauri.app/start/prerequisites/)。

```bash
git clone https://github.com/rikka-612/Fairy_Agent.git
cd Fairy_Agent/app
pnpm install
pnpm tauri dev                    # 开发模式运行
pnpm run release                  # 打包安装程序
```

若要把本地 Whisper 模型打进安装包，先运行 `sh scripts/fetch-voice-model.sh`（Windows 使用同名 PowerShell 脚本），再运行 `pnpm run release:offline`。默认安装包不附带语音密钥。

首次运行 Tauri 开发或打包命令会从固定版本的 Cua Driver 0.73.7 源码构建带有虚拟光标补丁的驱动。也可以在 `app` 目录下运行 `node scripts/build-cua.mjs /path/to/cua`，使用包含该版本的本地 Git 仓库。macOS 需要支持 Swift 6 的开发工具，桌面操作使用 Fairy 的辅助功能与屏幕录制权限。

打 Windows 安装包前，还要运行 `scripts/fetch-runtime.ps1`，下载后台任务用的 Codex 运行时。

## 代码结构

```text
app/src/              React 前端：输入框、对话、小眼睛、示意图渲染、语音输入
browser-extension/    Chrome/Edge 扩展：读当前标签页、执行浏览器工作流
app/src-tauri/
  manual/             内置自查手册（Fairy 按需读取）
  src/
    fairy.rs          主对话、人格设定（soul.md）与工具权限
    dsh.rs            Codex app-server 后台任务
    autoreview.rs     后台事件和浏览器命令分类
    chatgpt.rs        ChatGPT 套餐登录（SIWC）与 Responses API 路由
    computer/         桌面 Computer Use（macOS AX / Windows UIA）与独立 CDP 浏览器
    kit/              内置本地工具箱、本机 MCP 服务与自制 x_* 工具
    figure.rs         对话内示意图设计系统提示词
    qq.rs / wechat.rs QQ 机器人与个人微信渠道
    mail/             IMAP 同步、会议邀请、规则
    workflows.rs      浏览器录制工作流与检查点
    onboard.rs        首次启动、厂商识别、设置
    scout.rs          兴趣关注
    memory.rs         记忆和检索
    companion.rs      全屏和专注状态识别
    voice.rs          麦克风采集、豆包实时转写及本地语音转写
```

## Fairy Live 调试日志

Fairy Live 默认记录本机详细日志，目录与 `agent.log` 相同。macOS 默认目录是 `~/Library/Logs/com.rikka.agent`，Windows 默认目录是 `%LOCALAPPDATA%\com.rikka.agent\logs`。当前文件为 `fairy-live.jsonl`。写入下一条会超过 64 MiB 时，先将当前文件轮转到 `fairy-live.prev.jsonl`，只保留上一份。单条较大的记录会完整写入。

每行一条 JSON。按 `pid`、`session`、`run`、`generation`、`round` 和 `sequence` 对齐用户输入、模型请求及工具回执。查看 `executor_model_started.details` 中的待办、消息和可用工具定义，对照 `executor_round_result` 里的调用参数以及 `tool_started`、`tool_result`、`tool_skipped`，可以判断模型想做什么、实际执行了哪些步骤。工具批次的原始步骤和拆分执行的参数会分别记录。模型请求失败和首个输出的用时可查 `model_send_failed` 和 `model_stream_finished`。

日志会包含语音转写、用户输入、文档文字、网页内容、命令和路径，分享前请检查。截图和音频只留占位信息，省略模型内部推理字段，并过滤常见凭据字段。若只需事件元数据，在启动前设置 `FAIRY_LIVE_DEBUG=0` 并重启 Fairy。这不会删除已有的日志。

## 隐私和安全

聊天记录、记忆和邮件缓存都存在本地，邮箱密码和凭据放在系统钥匙串里。邮件和网页内容一律当作不可信输入：兴趣关注不带任何工具，也不能在正文里插入链接；要根据外部内容做事，必须由你点确认。用户发起的桌面操作自动批准，包括截图、录屏及个人浏览器操控。系统权限与登录仍由用户处理。

## 致谢

- 名字和形象来自《绝区零》里的 AI 助手 Fairy。本项目是个人非官方作品，与米哈游无关。
- 眼睛的图形和动画移植自 [Fairy-DSH](https://github.com/Chengzhibense/Fairy-DSH) 的 `dsh-fairy-visual`。
- 后台任务基于官方 OpenAI Codex `app-server`。
- 本地模型：语音用 [`openai/whisper-small`](https://huggingface.co/openai/whisper-small)，记忆用 [`BAAI/bge-small-zh-v1.5`](https://huggingface.co/BAAI/bge-small-zh-v1.5)，都是 MIT 许可，都通过 [candle](https://github.com/huggingface/candle) 在 CPU 上运行。

## 许可证

[MIT](LICENSE)。眼睛部分的代码来自 Fairy-DSH，使用 Apache-2.0 许可，详见 [NOTICE](NOTICE)。
