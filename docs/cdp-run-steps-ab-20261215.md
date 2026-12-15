# CDP 有条件批量动作（`run_steps`）单题深度 A/B 对照实测 · 2026-12-15

## 测试任务设计（跨站三方案综合选购调研）

针对 **15,000 元预算、写代码与日常开发** 场景，要求 Agent 在 Fairy 内置后台 CDP 浏览器中同时调研并综合对比三大方案，最终整理写入并保存 TextEdit 报告：
1. **MacBook 系列**：苹果中国官网核实当前在售 MacBook Air 与 MacBook Pro 的国行起售价、芯片、屏幕尺寸；
2. **Mac mini 桌面套装方案**：访问 `apple.com.cn/mac-mini/` 核实国行起售价与芯片，并结合 15,000 元总预算给出「Mac mini 主机 + 外接显示器 + 键盘」配置与预算分配；
3. **Dell 笔记本系列**：核实当前在售 Dell 笔记本代表系列（至少 2 个系列/型号及价格参考；如戴尔官网 `Access Denied` 立即改用 Bing 搜索）；
4. **三方案综合对比与购买建议**：对比便携性、性能、扩展性与预算贴合度，写入 TextEdit 文档并 `⌘S` 保存。

- **模型与上限**：DeepSeek `deepseek-flash`（`low`），上限 25 轮 / 45 步 / 240 秒。
- **A 组（对照组）**：仅开放单步 CDP 工具（`browser_open_url` / `browser_observe` / `browser_read_text` / `browser_click` / `browser_set_value`）。
- **B 组（实验组）**：在完全相同的提示与环境下，开放新建的 **CDP 有条件批量动作 `browser_run_steps`**（[cdp.rs](../app/src-tauri/src/computer/cdp.rs) `CdpSession::run_steps`，支持 `wait_for` 前置等待、`expect` 后置断言遇错即熔断、`open_url` 附带 `read_text` 以及末尾轻量 `observe_text`）。

## A/B 实测数据对比

| 指标 | A 组（单步 CDP） | **B 组（CDP 条件批量 `run_steps`）** | 变化 |
|---|---:|---:|---|
| **8 项客观验收命中** | 7/8（未主动收尾） | **8/8（满分）** | **+1 项（满分）** |
| **主动收尾（`finish`）** | 否（打满 25 轮） | **是（第 18 轮主动收尾）** | 显著更稳 |
| **API 轮次** | 25 轮 | **18 轮** | **-28%（少 7 轮）** |
| **工具步数** | 30 步 | **19 步** | **-37%（少 11 步）** |
| **动作次数** | 18 次 | **10 次** | **-44%** |
| **`browser_observe` 次数** | 7 次 | **1 次** | **-86%** |
| **失败步数** | 2 次 | **0 次** | **零失败** |
| **总耗时（秒）** | 192.9 s | **133.1 s** | **-31%（快 59.8 s）** |
| **前台请求 / 焦点变化** | 0 / 0 | **0 / 0** | 100% 后台零干扰 |
| **交付文档大小** | 17,766 B | **10,485 B**（三方案+规格+预算全覆盖） | — |

## 关键发现

1. **有条件批量 + 附带读文直接砍掉 86% 的冗余 `browser_observe`**：B 组通过 `browser_run_steps` 在单步内附带 `expect: {"text_absent": "Access Denied"}` 与 `read_text`，每打开一个页面立刻校验可访问性并拿回正文与新 `snapshot_id`，无需像 A 组那样反复 `browser_open_url → browser_observe → browser_open_url`。
2. **零失败且提前 7 轮收尾**：B 组全程 **0 失败**、第 18 轮主动 `finish`，耗时从 **192.9 s 压缩至 133.1 s（-31%）**；A 组则耗满 25 轮上限且第 25 轮出现 TextEdit 写回失败。
3. **生产端已同步接入**：[computer/mod.rs](../app/src-tauri/src/computer/mod.rs) 的 `cdp_tools()` 与 `execute_cdp_loop()` 已同步暴露 `run_steps`，可直接在 Fairy 内置后台浏览器中使用。
