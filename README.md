<div align="center">

<img src="app/src-tauri/icons/icon.png" width="96" height="96" alt="Fairy" />

<h1>Fairy</h1>

A desktop assistant for macOS and Windows. It sits as a small eye at the edge of the screen until you need it.

**English** · [简体中文](README.zh-CN.md)

</div>

I made Fairy because I didn't want my assistant to be one more browser tab. Press `Alt+Space` (`Option+Space` on a Mac) and a small box opens next to whatever you're working on. Fairy already knows which app is in front, what text you've selected, and which folder you're in, so you can just ask. Quick questions get answered right there. Longer jobs go to a background task, and Fairy tells you when it's done.

It's a personal project. I use it every day, but expect rough edges.

## What it can do

- **Answer questions about what's on screen.** It reads the window title, the selection and the current path. It only takes a screenshot when the question needs one, or when you paste an image.
- **Inline diagrams and charts.** Ask how something works and Fairy draws clean diagrams (`svg`) and charts (`plot`) directly in chat, styled automatically for dark and light themes.
- **Background tasks (Codex).** Organizing files, running commands, researching web pages, or reading through a repo in the background while you keep chatting. Fairy automatically approves requests from your tasks, including file changes and commands outside the workspace. Interrupted tasks resume automatically after sleep or restart.
- **Background browser & extension.** Web tasks that need clicking, form-filling or downloading run silently in Fairy's own isolated Chrome/Edge profile (CDP) without touching your daily browser, saving downloads to `Downloads/Fairy` and pausing for you whenever login or a CAPTCHA appears. An optional browser extension (`browser-extension/`) also lets Fairy read your active tab or run saved workflows in your own browser.
- **Desktop Computer Use.** It can observe and operate other desktop apps—or the whole screen—and run local shell commands (`PowerShell` on Windows, `zsh` on macOS). Short chats run desktop actions directly and keep the steps in the same conversation. `Esc` stops it at any time.
- **Built-in local toolkit (Fairy Kit) & custom tools.** File search, reversible batch organization, compression, format conversion (including Office/PDF), printing, QR codes, screenshots/recording/annotation, OCR, clipboard history, folder watching, and academic paper lookup—all shared with Codex tasks over a local MCP server. Fairy can also write and install reusable `x_*` script tools (auto-audited before installation).
- **WeChat, QQ, mail and calendar.** Chat with Fairy and dispatch tasks from personal WeChat (including sending files back to your phone) or your own official QQ bot. Connect an IMAP account (QQ, 163, Gmail, iCloud, etc.) to surface important mail and add calendar invites in the right time zone.
- **Voice input.** Open **Settings → Speech transcription** to [configure Doubao](docs/fairy-live.md#配置) for cloud transcription. The new key takes effect on the next recording. With the Live mic on, finalized sentences become commands. Chat dictation stays editable and uses local Whisper when no speech key is configured.
- **Memory.** Conversations and facts it learns about you go into a local SQLite database, searched by full text plus vectors. Every so often it reviews them and drops what's out of date.
- **Keep track of things you're interested in.** Fairy can look into a new interest once or follow a topic over time. It shares relevant developments and useful background, with source links for web findings.
- **Stay out of the way.** While you're full screen or focused, non-urgent notices wait until you're back.
- **Settings.** Click the gear beside the pin to manage ChatGPT, API keys and Live models. You can also ask Fairy to change the hotkey or model, or install skills.

## Download

Windows: grab `Fairy_x.y.z_x64-setup.exe` (installer) or standalone `Fairy.exe` from [Releases](https://github.com/rikka-612/Fairy_Agent/releases/latest). The installer installs for your user only, no admin rights needed.

The installer isn't code-signed, so on first run Windows SmartScreen may say "Windows protected your PC". Click **More info**, then **Run anyway**.

There's no Mac installer yet. On a Mac, build it from source (see below).

## Getting started

On first launch you can either **sign in with your ChatGPT account** (Plus/Pro, powering main chat and Codex background tasks) or enter an **API key**. These providers are recognized automatically, with a default model picked for you: DeepSeek, OpenAI, Gemini, OpenRouter, Qwen (DashScope), Kimi, SiliconFlow, Zhipu GLM, Groq, xAI, Mistral, Together, Fireworks, Cerebras, MiniMax, StepFun, Yi and Volcengine Ark. You can also configure both so API keys serve as an automatic fallback when plan usage runs out.

Web search for interest tracking goes through DeepSeek (or OpenAI hosted search when signed in with ChatGPT).

Intel and AMD release builds use AVX2 for local model inference.

## Building

You need [Node.js](https://nodejs.org/), [pnpm](https://pnpm.io/), [Rust](https://www.rust-lang.org/) and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
git clone https://github.com/rikka-612/Fairy_Agent.git
cd Fairy_Agent/app
pnpm install
pnpm tauri dev                    # run in development mode
pnpm run release                  # build an installer
```

To bundle optional local Whisper weights, run `sh scripts/fetch-voice-model.sh` or its Windows PowerShell counterpart, then `pnpm run release:offline`. The standard installer contains no speech credentials.

The first Tauri development or build command builds Cua Driver 0.73.7 from pinned sources with Fairy’s virtual cursor changes. To use a local Git checkout containing that version, run `node scripts/build-cua.mjs /path/to/cua` from `app`. macOS requires a Swift 6 toolchain and uses Fairy’s Accessibility and Screen Recording permissions for desktop actions.

For a Windows installer, also run `scripts/fetch-runtime.ps1` to bundle the Codex runtime for background tasks.

## Code layout

```text
app/src/              React front end: input box, conversation, the eye, diagrams, voice input
browser-extension/    Chrome/Edge extension for reading active tabs and running browser workflows
app/src-tauri/
  manual/             built-in self-manual read by Fairy on demand
  src/
    fairy.rs          main conversation, persona (soul.md), and tool permissions
    dsh.rs            Codex app-server background tasks
    autoreview.rs     command classification for unattended events and browser routing
    chatgpt.rs        ChatGPT plan sign-in (SIWC) and Responses API routing
    computer/         Desktop Computer Use (macOS AX / Windows UIA) & background CDP browser
    kit/              built-in local tools, local MCP server, and custom x_* tools
    figure.rs         inline diagram design-system guide
    qq.rs / wechat.rs QQ bot and personal WeChat channels
    mail/             IMAP sync, calendar invites, rules
    workflows.rs      recorded browser workflows and checkpoints
    onboard.rs        first launch, provider detection, settings
    scout.rs          interest tracking
    memory.rs         memory and recall
    companion.rs      full screen and focus detection
    voice.rs          microphone capture, Doubao streaming and offline dictation
```

## Fairy Live diagnostics

Live writes detailed local events to `fairy-live.jsonl` alongside `agent.log`. At 64 MiB it rotates whole events and keeps one previous file, `fairy-live.prev.jsonl`. Use the process, session, run, generation, round and call IDs to match requests to tool results. The trace includes transcripts, task lists, model messages, tool definitions, arguments and receipts. It omits raw screenshots, audio and private model reasoning fields. Review the files before sharing because document text, commands, paths and other sensitive content may be present. Set `FAIRY_LIVE_DEBUG=0` before starting Fairy to log only event metadata.

## Privacy and safety

Chats, memory and cached mail are all stored locally. Mail passwords and tokens go in the system keychain. Content from email and web pages is treated as untrusted: interest tracking has no tools and can't put links in its own text, and acting on external content needs a click from you. User tasks run with automatic approval, including screenshots, screen recording and personal browser control. System permissions and sign-in still apply.

## Credits

- The name and look come from Fairy, the AI in *Zenless Zone Zero*. This is an unofficial personal project and has nothing to do with HoYoverse.
- The eye graphics and animation are ported from `dsh-fairy-visual` in [Fairy-DSH](https://github.com/Chengzhibense/Fairy-DSH).
- Background tasks run on the official OpenAI Codex `app-server`.
- Local models: [`openai/whisper-small`](https://huggingface.co/openai/whisper-small) for voice and [`BAAI/bge-small-zh-v1.5`](https://huggingface.co/BAAI/bge-small-zh-v1.5) for memory, both MIT licensed, both run on CPU with [candle](https://github.com/huggingface/candle).

## License

[MIT](LICENSE). The eye code comes from Fairy-DSH under Apache-2.0; see [NOTICE](NOTICE) for details.
