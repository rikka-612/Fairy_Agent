---
trigger: always_on
---

# Syncing & Building RikkaAgent on `misaka` (Windows)

Follow the completion workflow in [AGENTS.md](../../AGENTS.md) after each task. Check the remote HEAD, working tree, build processes, executable and running Fairy before deploying. Reuse any steps the user has already completed. If the current build is already running, leave it running. Preserve unrelated local files and remote edits. If the histories diverge or an update would overwrite work, report the conflict and keep the existing app running.

`app/src-tauri/Cargo.toml` sets `[profile.dev.package."*"] opt-level = 3`. Any action that invalidates Cargo's dependency fingerprint on `misaka` (`D:\RikkaAgent`) triggers a 15+ minute full `-O3` rebuild of all ~400 crates (`candle`, `windows`, `rusqlite`, `tauri`, etc.). Always preserve Cargo's incremental cache:

1. **Never rewind `git` back and forth on `misaka`**:
   - Before running `git reset` or `git pull`, verify that `origin/main` on `misaka` is actually up to date (GitHub access on `misaka` may need `-c http.proxy=http://127.0.0.1:7897`).
   - Prefer **forward-only** updates: `git fetch` (with proxy or via a git bundle transferred over SFTP) followed by `git merge --ff-only` / single forward `git reset --hard <target>`. Never reset backward to an older commit and then forward again, because touching `Cargo.toml` / `Cargo.lock` / `build.rs` invalidates the dependency cache.
2. **Match `misaka`'s interactive build environment**:
   - Always keep `CARGO_HOME=D:\Rust\cargo` and `RUSTUP_HOME=D:\Rust\rustup` (with `D:\Rust\cargo\bin` on `PATH`), matching Console Session 1.
   - Use `cargo build --manifest-path D:\RikkaAgent\app\src-tauri\Cargo.toml --features tauri/custom-protocol` directly for incremental rebuilds of standalone `target\debug\Fairy.exe` (without `--features tauri/custom-protocol`, `Fairy.exe` tries to load Vite at `http://localhost:1420` and shows a blank white window, and also misses the cached `custom-protocol` build). Avoid running `cargo check` in the same `target` dir right before/after `cargo build` (separate check metadata can force long dependency re-checks).
3. **Frontend updates & restarting `Fairy.exe`**:
   - When `app/src/` or `app/src/assets/` changes, run `pnpm exec vite build` in `D:\RikkaAgent\app` first so `dist/` is updated before `cargo build` embeds it into `Fairy.exe`.
   - Stop the old `Fairy.exe` before linking the new one, then launch `D:\RikkaAgent\app\src-tauri\target\debug\Fairy.exe` in **Console Session 1** (via an interactive scheduled task `/IT`, never directly in SSH Session 0).
   - Verify the deployed commit, process path, interactive session and fresh startup log. Report the commit and deployment status. If the build or launch fails, restore the previous working executable when possible and report the failure.

## Fairy Live and Computer Use acceptance on Desktop

Run real tasks on Desktop (`desktop-5cs9sup`). On misaka, verify deployment from the running executable, session and logs. Keep its normal launch configuration.

Use the actual installed application, its configured model, the user's everyday browser and real websites and documents. Submit a normal natural-language request and verify the visible result independently. For browser-to-document image transfer, use a real source such as the Luckin Coffee website or Google Images. Check the clipboard image, the target document's objects, and the rendered slide. Do not use localhost pages, simulated sites, dummy documents or a mock executor for these tasks.
