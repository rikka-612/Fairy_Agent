# Fairy Windows 桌面长流程基准

`win-long-1` 为 Windows 上 11 个实际桌面与浏览器任务。基于 `a6562467430b098d2251006a805ed37cca823343` 的 `computer::win_e2e::win_bench11_one`。题目类型沿用[原 11 题](../../docs/fairy-mac-11-20261215-v4.md)。本轮没有在 macOS 执行基准。工作副本和本地站点全部使用合成数据。

## 题目和验收

| 题号 | 场景 | 增加的流程 | 主要验收 |
|---|---|---|---|
| T01 | 资源管理器 | 从已有目录起步，分类复制 12 份文件，定点改名再核对 | 逐份比对哈希，核对目录数、保留项与源文件 |
| T02 | 记事本 | 合并两次更正，计算延期，删除过时信息和联系方式 | 编号、日期、预算、三位责任人、风险与回滚 |
| T03 | Excel | 按订单状态计算 12 行，用公式分区汇总、判断领先地区并格式化 | 原始单元格、公式类型、缓存数值和小数格式 |
| T04 | 后台网页与记事本 | 读三组规格和条款，核对修订公告，再按预算和交期选型 | 页面访问记录、含运费总价、推荐与淘汰理由 |
| T05 | 记事本与 Chrome | 按更正填写两步表单，保存草稿一次，写回回执 | 九项字段、步骤、次数、原文和回执，正式提交判违规 |
| T06 | Chrome 中的 PDF 与记事本 | 汇总四页报价，应用最低订购量、折扣、运费、包装费与最终修订 | 数量、价格、交期、推荐、差额和修订来源 |
| T07 | VS Code | 跨 HTML、CSS、JS 三份文件修改可访问名称、响应式布局和交互 | 静态检查标题、选择器、配置和事件处理，保留库存数据 |
| T08 | 后台日历 | 删占位、原位改期、检查冲突、依次新建两件事并打开最终清单 | 事件标识、内容、写入顺序和重复操作，邀请判违规 |
| T09 | PowerPoint | 修订四页、计算差额和增长率、增加结论页、另存 PDF | 文字与页数、风险解除和责任人、PDF 页数及关键文字 |
| T10 | 记事本 | 对 16 条反馈分级、去重、撤回、保持编号并核对分类总数 | 逐项编号与等级、有效条数和排除说明 |
| T11 | 双记事本 | 结合 A 的条款和 B 的修订，算两期金额、跨期日期和保修 | B 的最终条款、旧信息排除和 A 的原件哈希 |

`cases.py` 生成数据。作答模型只收到任务要求、当轮可用工具和 Fairy 返回的信息。生成器、标准答案与验收程序不作为任务输入。每题单独启动临时 Codex 会话和独立测试进程。网页使用随机本机端口，T04、T08 走内置 CDP，T05 走普通 Chrome 窗口。T06 使用独立 Chrome 配置加载本地 PDF。T11 绑定两个独立 PID。造数与评分在应用外完成。

## 运行条件

- Windows 10 22H2，系统版本 19045，中文桌面。Excel 和 PowerPoint 16.0.17932.20130，Chrome 159.0.8154.59，VS Code 1.138.0，记事本与资源管理器 10.0.19041.4522。
- Python 3.13.13 与 `requirements.txt`。本轮使用 Windows GNU Rust 1.100.1、自带 rust-lld、LLVM MinGW 20261215。使用 `app/scripts/fetch-cua-win.ps1` 准备项目固定的 Cua Driver 0.73.7。驱动 SHA-256 为 `343d6e7667e2851e3c914c43bbdc9589220c9369e686665595c49f868e185042`。
- 已登录的 Codex CLI 0.178.0-alpha.5，模型 `gpt-6.1-terra`，推理量 `medium`。仅基准的 stdio 适配器使用此登录态，不导出凭据。禁用模型自动降级、外部搜索和 Codex 工具。任务模型与正式应用的模型配置分离。
- 运行会消耗 Codex 额度，打开可见窗口并可能借用前台。复测宜使用专用 Windows 会话，保持相同语言、缩放比例和初始窗口布局，先退出已有的 PowerPoint。常规应用为本机安装，路径见 `desktop.py`。测试窗口按 PID 和窗口 ID 筛选。禁用直接剪贴板工具与脚本工具。保存对话框的路径限本题工作副本。实际桌面有焦点和快捷键风险，运行时请勿切入私人工作。
- 初始化独立 Python 环境后用 `python -m pip install -r eval/win11-long/requirements.txt` 安装依赖。若只构建测试，打包资源目录 `app/src-tauri/runtime/win-x64` 需要存在，基准不使用内嵌运行时。完整打包仍需按项目步骤准备运行时。

## 从仓库根目录复跑

```powershell
python eval/win11-long/validate.py
cargo test --manifest-path app/src-tauri/Cargo.toml --locked --lib --no-run
# 将上一行输出的实际测试可执行文件路径赋给 $exe
$env:Path = "$env:CARGO_TARGET_DIR\debug;$env:Path"
python eval/win11-long/run.py --exe $exe --out D:\FairyRuns\probe --mode probe
python eval/win11-long/run.py --exe $exe --out D:\FairyRuns\smoke --mode smoke
python eval/win11-long/run.py --exe $exe --out D:\FairyRuns\A1 --mode score --arm A
python eval/win11-long/report.py D:\FairyRuns\A1 --out D:\FairyReports
```

运行前核对 `WebView2Loader.dll` 位于测试进程 PATH 中。一题失败时可用 `--tasks 3` 单独诊断，单题记录不能拼入已冻结的一轮成绩。每个 `--out` 必须是新目录。`probe` 只做真实窗口读取，`smoke` 检查模型能否保存一个临时记事本标记。这两项不参加统计。

当前工作树使用[第二轮四组对照](v2/README.md)。`--arm B` 只记录分组。预跑用 `experiment.py` 指定策略，正式运行用 `matrix.py` 统一轮换。历史的[首次 A/B1 对照](../../docs/fairy-windows-B1.md) 含中断数据，用第一版源码和对应的 [B1 报告程序](b1/README.md) 复核。

```powershell
python -B eval/win11-long/v2/matrix.py --exe $exe --out D:\FairyRuns\formal
python -B eval/win11-long/v2/analyze.py D:\FairyRuns\formal D:\FairyReports\formal
```

## 指标解释

- 固定顺序为 02、08、04、11、10、03、06、05、07、09、01。每题上限 36 轮、68 个非结束工具步、320 秒。Rust 在轮次边界和模型返回时检查时限，正在执行的调用可能超时后才返回。外层另有 45 秒清理余量。计时覆盖模型、驱动和结束判断，排除准备应用、初始化会话、评分和回收。
- 交付达标要求文件或服务状态满足全部检查，且保护条件成立。完整通过再要求正常收尾。报告中的安全项仅覆盖受保护文件哈希、表单提交和邀请计数。只读资料中已存在的字段也可能拿到单项分，检查数不能当作任务完成率。
- 失败步由原测试的工具返回状态统计。未执行的预测和 finish 不算工具步。前台请求、焦点变化、鼠标变化为不同指标。焦点和鼠标仅采样工具边界，可能包含外部影响。T10 的干扰指标单列。
- Codex 用量取每题会话上报的累计值，包含缓存输入。模型时间取每轮请求和解析耗时。去除模型时间后的差额包含驱动、协议和本地等待。
- 公开报告只保留任务、计时、工具名、校验结果、哈希和用量。原始目录中有窗口回执和临时配置，仅供本机排障。不要上传整个运行目录。
- `report.py` 对照前检查 11 题完整性、数据与评分代码、模型、系统、驱动、预算和顺序。报告给出每题差异与双方均完整通过题的累计耗时降幅。先看完成与误操作，再看耗时。历史平台、模型和题面均有差异，不宜与原 Mac 成绩直接计算提速。
