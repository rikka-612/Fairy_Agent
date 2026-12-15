# Fairy Computer Use · Cua Driver 0.73.7 深度接入与简化总结（2026-12-15）

## 1. 改造目标与核心取舍

对照 TryCua 上游架构与本地已集成的 Cua Driver 0.73.7（63 个 MCP 工具及内置 `SKILL.md` / `batching` / `menus` 指南），本次改造把确定性批量执行、受限脚本流程、增量观察和结构化状态验证下沉回驱动层，同时精简 Fairy 外层补偿与验收逻辑：

- **保留**：Fairy 自己的模型路由/预算、任务审批与单应用 `Scope` 边界、停止控制（`AtomicBool` / `until_stopped`）、前台租约与浮层（`ForegroundLease`）、Windows 侧完全兼容。
- **完整接入（macOS Cua Driver 0.73.7）**：
  1. **增量观察 `observe(..., since: "latest", include_screenshot: false)`**：复读同一窗口仅返回变化行与新 `snapshot_id`；`since_status == "no_change"` 时自动沿用上一快照控件列表并刷新 `element_token` 前缀，避免旧 `ref_id` 失效；不再在刻意跳过截图时误报录屏权限警告。
  2. **批量执行 `run_steps`**：1–64 步一次调用，支持 `{role, name, nth?}` 自动定位/失效重定位、`element_token`、`ref_id` 自动转译、单步 `wait_for` / `expect` 断言、以及默认返回 `since: "latest"` 增量观察（不带截图）；强制执行跨进程/跨窗口/跨应用 `Scope` 拦截，仅在前台模式或 `foreground_fallback: true` 时申请 `ForegroundLease`。
  3. **确定性状态验证 `verify_state`**：1–8 条结构化谓词（`element` / `window`），明确区分 `satisfied` / `unsatisfied` / `unknown`（`unknown` 绝不视为成功）。
  4. **受限流程脚本 `run_script`**：QuickJS 沙箱一次执行循环/分支/重试逻辑；由 Fairy 注入作用域代理（`wrap_scoped_script`），同时识别授权名与本地化应用名（如 `TextEdit` / `文本编辑`），以已锁定 `pid` 为权威身份，阻止跨应用访问、`launch` 及 `foreground` 投递，并过滤桌面 `pid = 0`。
  5. **后台原生菜单 `invoke_menu`**：macOS 下 `menu_select` 只使用 Cua Driver 后台 `invoke_menu`，失败时返回驱动原始错误，不再切换前台重试。
- **统一收尾与复核**。执行器和两套桌面基准共用 `Progress`，不再保存验收用的工具输出队列或调用第二个模型。动作回执只能证明对应操作，最终交付仍需按任务核对。
  - 在请求结束时，若操作效果尚不明确，允许执行模型再做一轮只读核对，下一轮只开放 `finish`。这是 Fairy 为限制重复调用采用的策略。
  - `verify_state` 明确失败时，普通观察不能将其改为成功。未知结果需要重新核验，重复声明完成无法通过。测试程序与正式执行器都会跳过同条模型回复中失败操作后面的依赖步骤。
- **区分控件与图像**。依据 [TryCua 操作流程](https://github.com/trycua/cua/blob/9dd99e0fd88feeface25ed320e232bc6636439f9/libs/cua-driver/rust/Skills/cua-driver/WORKFLOW.md) 分别检查返回的控件树和截图。无有效截图时可继续读取控件和静态文本，不能使用上一帧进行坐标操作。脚本调用后丢弃旧元素和画面。无画面、无文字、无控件且无增量信息时返回错误。
- **适配 TryCua 官方 Skill**：更新 `computer/mod.rs` 系统提示词与 `progress::GUIDE`，默认引导 `observe` → `run_steps(..., observe:{})` → `run_script`（循环/分支）→ `verify_state` → `finish`。

## 2. 涉及文件

- [cua.rs](../app/src-tauri/src/computer/cua.rs)：增量 `observe_with_opts`、`call_with_timeout`、`run_steps`（含 `Scope` 校验、`ref_id` 转译与 `snapshot_id` 剥离）、`verify_state`、`run_script`（含多语言 + PID 权威作用域代理）、`invoke_menu` 及单元测试。
- [progress.rs](../app/src-tauri/src/computer/progress.rs)：管理最近一次动作和核验状态、只读补查与收尾。
- [mod.rs](../app/src-tauri/src/computer/mod.rs)：为 `Observation` 增加 macOS 专属 `driver_snapshot_id` / `diff_text`，暴露 `observe(since, include_screenshot)`、`run_steps`、`verify_state`、`run_script`，更新 `execute_loop`、`format_observation`、`format_step` 与系统提示词。
- [extra.rs](../app/src-tauri/src/computer/extra.rs)：macOS `menu_select` 仅走后台 `invoke_menu`。
- [actions.rs](../app/src-tauri/src/computer/actions.rs)：更新测试 `Observation` 字面量。
- [desktop_e2e.rs](../app/src-tauri/src/computer/desktop_e2e.rs)：新增 `cua_v2_native_live` 与 4 题 DeepSeek 真机端到端基准 `cua_v2_deepseek_bench_live`。

## 3. 历史验证与实测成绩（收尾简化前）

### 3.1 单元测试与底层真机回归

| 测试项 | 结果 | 耗时 | 说明 |
|---|---|---|---|
| `cargo test --lib computer::` | **40 passed / 0 failed** | 1.0 s | 覆盖全部原有 28 项 + 新增 12 项（`cua.rs` / `progress.rs`） |
| `desktop_fixture_live` (E1–E9) | **PASS** | 32.0 s | 原生窗口、中文/表情、后台点击、过期快照、重排/缩放/最小化 |
| `cua_background_live` | **PASS** | 58.4 s | 27/27 后台动作命中 + 重排拒绝 |
| `desktop_observe_live` | **PASS** | 1.1 s | 桌面全屏观察 |
| `cua_deepseek_live` | **PASS** | 15.3 s | DeepSeek 单步选控件 |
| `cua_v2_native_live` | **PASS (9/9)** | 18.5 s | 增量 `since`、后台 `run_steps`、跨应用拦截、`verify_state`、`run_script` 作用域防护、零 LLM 验收 |

### 3.2 4 题 DeepSeek（`deepseek-flash`）端到端真机基准 vs 参考与历史基线

| 题目 | 通过 | 轮次 | 工具调用 | 耗时 | 焦点变化 | 光标移动 | 额外验收模型 | 自主收尾 | 对照基线 / 参考 |
|---|---|---|---|---|---|---|---|---|---|
| **B1 后台批量表单** (`native_batch_bg`) | **PASS** | **4** | **4** | **9.1 s** | **0** | **0.0 px** | **0** | **是** | 另次 TryCua 原生参考（5–7 轮 / 17.7–23.8 s） |
| **B2 后台脚本 3 轮循环** (`native_script_bg`) | **PASS** | **9** | **8** | **26.3 s** | **0** | **0.0 px** | **0** | **是** | 另次 TryCua 原生参考（7 轮 / 27.6 s） |
| **B3 双窗口合同编辑** (`dual_contract_bg`) | **PASS** | **6** | **7** | **11.1 s** | **0** | **0.0 px** | **0** | **是** | 2026-12-14 基线第 11 题：25 轮 / 26 步 / 72.4 s / 未收尾 / 2 次移光标 → **提速 6.5×、轮次降 76%、0 干扰** |
| **B4 后台反馈分类** (`feedback_classify_bg`) | **PASS** | **15** | **13** | **33.3 s** | **0** | **0.0 px** | **0** | **是** | 2026-12-14 基线第 10 题：切走前台得 0/15 后台分 → **现全程 0 焦点切换、0 光标移动、磁盘内容 100% 正确** |

## 4. 复跑命令

```sh
cd /Users/rikka/RikkaAgent/app/src-tauri
cargo test --lib computer::
cargo test --lib cua_v2_native_live -- --ignored --nocapture --test-threads=1
DEEPSEEK_API_KEY=<key> cargo test --lib cua_v2_deepseek_bench_live -- --ignored --nocapture --test-threads=1
```

## 5. 收尾简化后的离线回归

`cargo test --offline --locked --lib computer:: -j5` 通过 44 项，失败 0 项，默认跳过 19 项。删去了已移除的模型验收器专用测试，增加了只读补查、重复收尾、驱动报错、静态文本、无效截图和脚本后快照失效等测试。测试总数与上一版不直接可比。机器锁屏期间未运行真实桌面任务，没有更新 11 题成绩。

## 6. 解锁后合成窗口回归

原生 `cua_v2_native_live` 通过，18.22 秒，覆盖增量观察、后台批量写入与点击、作用域、验证正反例和三轮脚本。独立无头浏览器的 `cdp_select_live` 通过，3.25 秒。

首次原生测试因合成窗口位于前台而中止，首次 DeepSeek 表单虽然完成但也位于前台，两者均从后台统计中排除。之后使用独立合成前台窗口 FairySentinel，测试程序按 PID 绑定后台 RikkaM4Fixture。前台对照窗口只在测试窗口启动时激活一次。执行模型为 DeepSeek Flash，最多 25 轮、40 步、90 秒。状态文件独立核对字段和提交次数，焦点与指针按工具步骤采样。

| 后台任务 | 字段及提交次数 | 主动结束 | 轮次 | 秒 | 焦点变化 | 指针变化 |
|---|---|---|---:|---:|---:|---:|
| 填写两项并提交一次 | 通过 | 是 | 14 | 45.1 | 0 | 1 |
| 读取编号并只填第二项，禁止提交 | 通过 | 是 | 13 | 35.7 | 0 | 0 |
| 填写两项并提交一次，独立复测 | 通过 | 是 | 23 | 71.1 | 0 | 0 |

首次后台表单第 2 步 observe 期间采到一次指针变化，发生在首次写入前，来源未确定。该轮不计为无干扰通过。读取编号任务第 10 轮核验返回 unknown，第 11 轮的结束请求触发只读补查，第 12 轮核验成功，第 13 轮结束。窗口状态文件确认第一个输入框保持为空、第二框为 8346、提交次数为零。

本组回归未覆盖原有 11 题，未修改先前评分。焦点和指针采样不能覆盖两个采样点之间的所有变化。
