# B1 双路观察实验

> 这是首轮历史协议。下面的运行命令对应第一版源码快照。当前工作树复跑请用[第二轮四组实验说明](../v2/README.md)。保留这里的统计脚本用于复核首轮文件。

本目录提供 Windows 长流程的第二个模型接入和离线分析。主程序改动在 `app/src-tauri/src/computer`。运行方式和评分口径沿用[基准文档](../README.md)。详见[首轮报告](../../../docs/fairy-windows-B1.md)。

## 输入与执行权

- 应用默认关闭 B1。进程环境变量 `FAIRY_COMPUTER_OBSERVER=1` 启用。原有执行器继续负责所有动作、授权、目标校验和回执。观察器使用独立请求状态和 Fast 路由，推理档位为 low。若 API 的提供方、地址或密钥与主路不同，跳过观察器。观察器不启用备用密钥回退。
- 桌面和 CDP 复用现有读取。观察器只收到结构化控件元数据，包含编号、角色、受限制的短标签和是否有值。标签仍可能含有应用内文字。缺省不附图、控件值、任务目标、对话正文、剪贴板或原生句柄。快照过小、过大、重复编号、差分和特殊桌面读取等不进入这一流程。
- `observer.rs` 在同一轮并发调用主模型和观察器。观察器没有工具。它只能返回当前快照号、状态和至多六个不重复的有效控件编号。四种状态为可见、受阻、仅见局部和不确定。每个待观察快照消费一次，每次工具调用前丢弃旧候选。只允许对当前拟执行批次的第一项提出异议。不会据此替换目标、点击、提交、批准或宣布任务完成。
- 若只见工具栏且主路打算结束，或观察到阻挡而主路打算在相关控件之外操作，可以放弃未执行的计划并给主模型固定提示。每任务最多三次。观察器起算上限 7 秒，主路先到后额外等待预算 150 毫秒，实际耗时含系统调度。未知、超时和无效回包不干预主路。任务取消一并释放两路 Future。远端中断与计费以服务端为准。

## 缓存与测量

主路在写入本轮历史时只折叠快照内重复的长动作列表，保留每项能力和编号。历史压缩策略、工具可用范围和权限检查沿用项目设置。观察器固定指令和首条输入，后续把有效的观察与判断追加至末端。应用端在目标变化或历史达到八对、约 24 KiB 的任一条件后分批清空。CDP 会话视为一个目标。先前的判断不作为下一次动作的凭据。

基准用 `win_observer.rs` 启动 `observer.py`，每题一个独立的临时 Codex 线程，限定 `gpt-6-luna` 和 low。主路继续用原始 `terra.py` 的 `gpt-6.1-terra` 和 medium。两路均不交给 Codex 操作电脑。测量复用应用的快照筛选、动作列表压缩、并发等待、判断校验和重规划逻辑。实际应用经 Llm 路由调用，基准经 CLI 调用，缓存和延时不能直接外推到应用。基准允许首个冷请求在过期后运行至该次请求开始后约 11 秒，以建立可复用前缀。已过期的判断不能回到执行流程，后续过期请求会申请中断。

按题对每路会话取累计值。中断后重复上报的上轮用量不会累加。缺失用量不推算。命中率取服务端上报的缓存输入 token 总数除以输入 token 总数。评估整体开销时两路一并计算。已上报用量是下限，不能反推物理 KV 占用。

## Windows 复跑

先按照上级文档准备依赖、WebView2Loader、Cua Driver、独立桌面及已登录 Codex 的命令行。以下命令从仓库根目录运行。将构建结果路径赋给 `$exeB`，将原始 A 组运行目录赋给 `$rawA`。B 组输出目录每次需选新路径。

```powershell
cargo test --manifest-path app/src-tauri/Cargo.toml --locked --lib --no-run
python -B eval/win11-long/b1/test_metrics.py
$env:FAIRY_B1_PYTHON = (Get-Command python.exe).Source
$env:FAIRY_COMPUTER_OBSERVER = '1'
$rawB = 'D:\FairyRuns\B1'
$reports = 'D:\FairyReports\B1'
$baseline = 'eval/win11-long/baselines/2026-12-16/windows-A.json'
python -B eval/win11-long/run.py --exe $exeB --out $rawB --mode score --arm B
Remove-Item Env:FAIRY_COMPUTER_OBSERVER
python -B eval/win11-long/b1/compare_b1.py $baseline $rawB --out $reports
python -B eval/win11-long/b1/numeric_review.py $rawA $rawB "$reports\numeric-review.json"
python -B eval/win11-long/b1/render_b1.py $baseline $reports
```

- 关闭开关后可跑单路。原始 A 使用更早的窗口句柄校验逻辑。既有 A 保留原值。新版本若更改动作协议或评分器，需重跑对应 A 组。
- `compare_b1.py` 校验模型、预算、驱动、顺序、题面和输入种子、六个基准脚本哈希及观察器活动。若有中断题，会保留 `windows-B-incomplete.json` 和中断标记，缺少完整计时的题从配对时间与用量比较中排除。原有 `report.py` 仍拒绝不完整轮次。
- `numeric_review.py` 从两组原始测试目录核验所有评分、保护项和脚本哈希。只在独立的第二次复核中规范中文货币单位前的千位分隔符，原始成绩保持不变。原始日志和工作目录仅保留在测试机上。
- 无需再次调用模型也能重建本次 HTML。把 `$reports` 设为包含已导出的 B1 数据、`comparison.json` 与 `numeric-review.json` 的目录，运行最后一条命令即可。
