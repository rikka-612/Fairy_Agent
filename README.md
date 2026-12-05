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
- **Run background tasks.** Organizing files, running commands, reading through a repo. You can keep chatting while it works. Anything outside the workspace waits for your approval, and routine steps are reviewed and approved automatically.
- **Use your computer (Computer Use).** It can click and type in other apps. Every session has to be approved by you first, and `Esc` stops it at any time.
- **Voice input.** Hold `Space` in the input box to talk and let go to finish. Transcription runs on your machine with `whisper-small`, so the audio never leaves it.
- **Memory.** Conversations and facts it learns about you go into a local SQLite database, searched by full text plus vectors. Every so often it reviews them and drops what's out of date.
- **Mail and calendar.** Connect an IMAP account (QQ, 163, Gmail, iCloud, and so on). It picks out the mail that matters, and calendar invites go on your schedule in the right time zone.
- **Keep track of things you're interested in.** Mention a band's tour or a game's redeem codes and it checks every 12 to 72 hours. When something new turns up, it tells you with the source link.
- **Stay out of the way.** While you're full screen or focused, non-urgent notices wait until you're back.
- **Change its own settings.** There's no settings page. To change the hotkey, the model or the approval policy, just ask Fairy. You can also ask it to install skills.

## Download

Windows: grab `Fairy_x.y.z_x64-setup.exe` from [Releases](https://github.com/rikka-612/Fairy_Agent/releases/latest) and run it. It installs for your user only, no admin rights needed. The installer is about 500 MB because the voice model is bundled, so nothing else gets downloaded after install.

The installer isn't code-signed, so on first run Windows SmartScreen may say "Windows protected your PC". Click **More info**, then **Run anyway**.

There's no Mac installer yet. On a Mac, build it from source (see below).

## Getting started

On first launch it asks for one API key. These providers are recognized automatically, with a default model picked for you: DeepSeek, OpenAI, Gemini, OpenRouter, Qwen (DashScope), Kimi, SiliconFlow, Zhipu GLM, Groq, xAI, Mistral, Together, Fireworks, Cerebras, MiniMax, StepFun, Yi and Volcengine Ark.

Web search for interest tracking goes through DeepSeek. If your main key is from another provider, Fairy asks whether you want to add a DeepSeek key as well. You can skip it and everything else still works.

On Intel/AMD machines, voice input needs a CPU with AVX2, which almost anything from the last ten years has.

## Building

You need [Node.js](https://nodejs.org/), [pnpm](https://pnpm.io/), [Rust](https://www.rust-lang.org/) and the [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
git clone https://github.com/rikka-612/Fairy_Agent.git
cd Fairy_Agent/app
pnpm install
sh scripts/fetch-voice-model.sh   # voice model, about 485 MB; on Windows run the .ps1 version
pnpm tauri dev                    # run in development mode
pnpm run release                  # build an installer
```

For a Windows installer, also run `scripts/fetch-runtime.ps1` to download the runtime for background tasks.

## Code layout

```text
app/src/              React front end: input box, conversation, the eye, voice input
app/src-tauri/src/
  fairy.rs            main conversation and tool permissions
  dsh.rs              background tasks
  computer/           Computer Use (macOS AX / Windows UIA)
  onboard.rs          first launch, provider detection, settings
  scout.rs            interest tracking
  mail/               IMAP sync, calendar invites, rules
  memory.rs           memory and recall
  companion.rs        full screen and focus detection
  voice.rs            local voice transcription
```

## Privacy and safety

Chats, memory and cached mail are all stored locally. Mail passwords go in the system keychain. Content from email and web pages is treated as untrusted. Interest tracking has no tools and can't put links in its own text, and acting on external content needs a click from you.

## Credits

- The name and look come from Fairy, the AI in *Zenless Zone Zero*. This is an unofficial personal project and has nothing to do with HoYoverse.
- The eye graphics and animation are ported from `dsh-fairy-visual` in [Fairy-DSH](https://github.com/Chengzhibense/Fairy-DSH).
- Background tasks run on the DeepSeek Harness (`dsh`) runtime.
- Local models: [`openai/whisper-small`](https://huggingface.co/openai/whisper-small) for voice and [`BAAI/bge-small-zh-v1.5`](https://huggingface.co/BAAI/bge-small-zh-v1.5) for memory, both MIT licensed, both run on CPU with [candle](https://github.com/huggingface/candle).

## License

[MIT](LICENSE). The eye code comes from Fairy-DSH under Apache-2.0; see [NOTICE](NOTICE) for details.
