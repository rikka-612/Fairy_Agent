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
- **后台任务**：整理文件、跑命令、翻代码仓库之类的事放到后台做，不影响你继续聊天。超出工作区的操作会先问你；常规操作由它自己审一遍后直接放行。
- **操作电脑（Computer Use）**：可以在别的软件里点击和输入。每次都要你先点同意，按 `Esc` 随时停止。
- **语音输入**：在输入框里按住空格说话，松开结束。用 `whisper-small` 在本机转写，音频不离开你的电脑。
- **记忆**：聊过的内容和它了解到的你的情况存在本地 SQLite，用全文加向量检索。它会定期整理，删掉过时的内容。
- **邮件和日程**：接入 IMAP 邮箱（QQ、163、Gmail、iCloud 等）后，会挑出要紧的邮件，把会议邀请按正确的时区放进日程。
- **关注你感兴趣的事**：提过某个乐队的巡演、某个游戏的兑换码，它会每隔 12 到 72 小时查一次，有新消息再带着来源链接告诉你。
- **不打扰**：你全屏或专注的时候，不急的提醒会等你空下来再说。
- **改设置靠说**：没有设置页面。快捷键、模型、审批方式都直接跟 Fairy 说就行，装 skill 也一样。

## 下载

Windows：到 [Releases](https://github.com/rikka-612/Fairy_Agent/releases/latest) 下载 `Fairy_x.y.z_x64-setup.exe`，双击安装。只装在当前用户下，不需要管理员权限。安装包约 500 MB，因为语音模型已经打包在里面，装好后不用再下载别的东西。

安装包没有代码签名，第一次运行时 Windows 可能会提示「Windows 已保护你的电脑」，点**更多信息**，再点**仍要运行**就行。

Mac 暂时没有安装包，需要按下面的步骤自己编译。

## 开始使用

第一次打开只需要填一个 API Key。下面这些厂商都能自动识别，并配好默认模型：DeepSeek、OpenAI、Gemini、OpenRouter、通义千问、Kimi、硅基流动、智谱 GLM、Groq、xAI、Mistral、Together、Fireworks、Cerebras、MiniMax、阶跃星辰、零一万物、火山方舟。

关注功能的联网搜索走 DeepSeek。如果你填的是别家的 Key，它会问你要不要再补一个 DeepSeek Key；跳过也没关系，其他功能照常可用。

Intel/AMD 的电脑上，语音输入要求 CPU 支持 AVX2（近十年的 CPU 基本都支持）。

## 编译

需要 [Node.js](https://nodejs.org/)、[pnpm](https://pnpm.io/)、[Rust](https://www.rust-lang.org/) 和 [Tauri 2 的编译环境](https://v2.tauri.app/start/prerequisites/)。

```bash
git clone https://github.com/rikka-612/Fairy_Agent.git
cd Fairy_Agent/app
pnpm install
sh scripts/fetch-voice-model.sh   # 下载语音模型，约 485 MB；Windows 用同名 .ps1
pnpm tauri dev                    # 开发模式运行
pnpm run release                  # 打包安装程序
```

打 Windows 安装包前，还要运行 `scripts/fetch-runtime.ps1`，下载后台任务用的运行时。

## 代码结构

```text
app/src/              React 前端：输入框、对话、小眼睛、语音输入
app/src-tauri/src/
  fairy.rs            主对话和工具权限
  dsh.rs              后台任务
  computer/           Computer Use（macOS AX / Windows UIA）
  onboard.rs          首次启动、厂商识别、设置
  scout.rs            兴趣关注
  mail/               IMAP 同步、会议邀请、规则
  memory.rs           记忆和检索
  companion.rs        全屏和专注状态识别
  voice.rs            本地语音转写
```

## 隐私和安全

聊天记录、记忆和邮件缓存都存在本地，邮箱密码放在系统钥匙串里。邮件和网页内容一律当作不可信输入：兴趣关注不带任何工具，也不能在正文里插入链接；要根据外部内容做事，必须由你点确认。

## 致谢

- 名字和形象来自《绝区零》里的 AI 助手 Fairy。本项目是个人非官方作品，与米哈游无关。
- 眼睛的图形和动画移植自 [Fairy-DSH](https://github.com/Chengzhibense/Fairy-DSH) 的 `dsh-fairy-visual`。
- 后台任务基于 DeepSeek Harness（`dsh`）运行时。
- 本地模型：语音用 [`openai/whisper-small`](https://huggingface.co/openai/whisper-small)，记忆用 [`BAAI/bge-small-zh-v1.5`](https://huggingface.co/BAAI/bge-small-zh-v1.5)，都是 MIT 许可，都通过 [candle](https://github.com/huggingface/candle) 在 CPU 上运行。

## 许可证

[MIT](LICENSE)。眼睛部分的代码来自 Fairy-DSH，使用 Apache-2.0 许可，详见 [NOTICE](NOTICE)。
