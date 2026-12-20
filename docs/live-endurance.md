# Live 长会话历史基线

以下为旧调度器的历史实验。复现原实验需使用旧提交 `a6a8a2e` 的完整工作树。当前版本的验收和计时见 [真实桌面任务](../eval/live-real/README.md)。

三轮测试各打开一次会话。单轮使用同一个 Rust 会话、一份用户消息队列和一个桌面写入者。每轮结束才发送关闭事件。三轮在同一个已解锁的 Windows 桌面依次运行。每一轮内的任务和话语交错出现。

## 复测方法

按照 `eval/win11-long/README.md` 和 `eval/app-tools/README.md` 准备驱动、测试用的 Codex 传输和 Python 依赖。使用装有 Word、Excel、PowerPoint、Chrome 和 Edge 的隔离测试桌面。设计轮需要已启动、已许可且没有打开文档的 Illustrator 和 Photoshop。PowerPoint 测试要求启动前没有其他 PowerPoint 实例。若某个程序不满足条件，对应任务会报告不可用，不会替用户关闭工作文件。

在 `app/src-tauri` 用 `cargo test --locked --lib --no-run` 构建 Windows 库测试程序。把程序绝对路径放进环境变量 `FAIRY_TEST_BINARY`。从 `eval/app-tools` 运行以下命令，`FAIRY_LONG_OUT` 指向存放整组新结果的目录。每个测试目录必须是新目录，以免旧文件影响核验。

```powershell
$root = $env:FAIRY_LONG_OUT
$test = $env:FAIRY_TEST_BINARY
python -B -u live_marathon.py $test "$root/day-office" office
python -B -u live_marathon.py $test "$root/day-design" design
python -B -u live_marathon.py $test "$root/day-mixed" mixed
python -B live_audit.py "$root/report" "$root/day-office" "$root/day-design" "$root/day-mixed"
```

`live_stories.py` 给出每句短指令的时间和可选触发条件。普通指令按单调时钟发送。部分输入在观察到写入、规划或空闲时触发，等待有上限。话语之间不会统一等待执行器返回。以 @ 开头的项目只驱动测试接管、切换或检查，不发送给模型。模拟接管在空闲时进行，错过窗口会记录跳过。固定台词不会动态回答临时追问，故要结合上下文看未完成的原因。

## 连续指令回归

使用同一套 Windows 环境，在 `eval/app-tools` 运行下面的命令。请给本轮指定尚未创建的目录。

```powershell
python -B -u live_followup.py $test "$root/focused"
```

一次会话共 18 句，覆盖标题改写、连续改口、跨应用查阅和写回、人工修改保留、另一组快速改口、网页只读与目录复制。可在末尾追加任意有意义的组序列，例如 `title burst`。完整顺序为 `title burst lookup transfer another read copy`。每组内按约定时间输入，组间等到 Live 回到等待状态。测试时由前台窗口解析原生文档，再与测试副本校验，避免选中其他文件。

`checked.json` 含每句话的等待时间、共享决策编号 `batch_end`、执行记录、现场快照和 11 个结果检查点。核对响应速度时以每句话输入到对应决定返回为准。统计模型请求次数时按批次去重，查阅结果需有成功答复且内容正确。标题连说沿用长会话混合轮的 8 句及相对时间，前文和空闲间隔不同，适合定位问题。完整长会话和延迟对照仍需用上面的三轮脚本。

为核对设计应用分两次导出时的文件身份，可在空闲、已许可、没有打开文档的测试宿主中设置 `$env:FAIRY_ADOBE_SPLIT_PREVIEW='1'`，再分别运行 `creative_fixture.py Illustrator` 和 `creative_fixture.py Photoshop`，后接库测试程序路径和各自的新输出目录。每个应用分开运行。该检查直接调用 Rust 原生工具，核对二次导出前后可编辑副本的哈希，并对同名预览重试一次验证拒绝覆盖。

## 如何看记录

- `events.jsonl` 每行是一条本地事件。`say`、`routing`、`decision`、`start`、`dispatch`、`receipt`、`complete` 分别代表用户输入、开始理解、得到安排、执行器开始、工具发出、工具回执和执行器结束。`blocked` 记录拦下的预测或工具组。
- `artifacts.json` 记录文件内容、表格公式、页面事件和图层等。Office 以已保存文件为准。浏览器读取本机回环页面事件。Adobe 使用带校验的测试源文件和新副本。测试用户在指定时刻打开生成的副本，以便检查和继续。人工接管不会计作模型的动作。
- `live_audit.py` 输出一份可复盘的 JSON 和一份逐条 CSV。`live_checks.py` 依据预定业务结果做抽查。文件核验、工具回执、计划理解是三个不同的指标。单个遗漏可能影响多个检查点，这些检查点不构成总体任务成功率。
- 用户输入到决定的总时间含在队列里等待前一条指令的时间。模型耗时另列。首个操作耗时只在能对应到同一条输入时计入，按发出首个非只读工具的时刻记录，不能精确代表屏幕重绘时间。请求超时纳入总等待分布。有效模型请求按批次计时，同一决定只计一次。每次运行的 `tool_durations` 从派发算到回执，`observe_s` 列出每次观察耗时，`repeat_observe_s` 累计首次之后的观察。`total_after_input_s` 仅在有对应输入、期间没有新输入且执行成功时计算。缓存命中率按已报告的输入 token 加权，Planner 汇总其并行分支，两个角色的统计分开。
- `post_write_s` 统计最后一次修改的成功回执至该次执行成功结束的时间，包括核对、可能的再次观察和收尾。无写入、被打断、失败或缺少对应回执的运行不计入，用 `n` 核对样本数。`finish_proposals` 统计候选结束请求，包含被校验退回的请求。它与真正执行的工具次数分开。
- 评估 Director 时区分单次调度耗时、首段文字耗时和用户侧的排队时间。观察输出 token 数时按批次计算。要隔离历史差异，可对同一批合成的 `routing.request` 交替代入两个版本的提示，仅比较模型请求。该测试不派发桌面动作，独立 Codex 传输的计时不能证明应用内 HTTP 复用或 KV 缓存带来的收益。
- 前台采样在工具边界核对系统窗口。计数以有结果的回执为准。每次操作前和提到前台后还会检查 Live 会话是否放行。批次已进入应用后仍可能有未完成的写入，不能根据采样结果断言所有时刻都无遮挡或所有操作都能瞬间撤销。

## 测试边界

采用真实 Windows 软件、原生工具和 Rust 会话调度。Director 使用 gpt-6-luna 低推理档位，Planner 使用 gpt-6.1-terra 中等推理档位，最多三路候选，关闭提前规划。测试使用独立 Codex 传输，Director 单次模型事件等待上限为 30 秒，应用内总超时设置另计。每次调度使用新的基准执行器进程，继承有效任务和磁盘上的真实进度，不复用已打包程序里完整的 Planner 对话与预算。

Live 直接在测试副本上执行，窗口按进程和句柄绑定。网页在可见的隔离测试配置中运行。邮箱只记录事件，无法发信。附件是模拟的已附加标记。共享应用只允许专属的限定操作。界面观察按需提供授权测试窗口的文字记录。测试没有覆盖个人浏览器配置、真实账号、语音识别、打包应用的前端或 macOS。

## 首次操作延时实验

保持 `live_followup.py` 的输入顺序和组内时序相同。B1 不设置并行环境变量。B2 单候选用 `FAIRY_LIVE_PARALLEL=1`，三候选再加 `FAIRY_LIVE_CANDIDATES=3`。执行器原有的常规规划分支设置不随本实验改变。候选由独立的 Codex 测试传输生成，执行器仍走 Rust 的状态核对。

- `first_action_after_input_s` 从本次执行前的最后一句到首次派发非只读操作，包括积压、Director、观察和未能重叠的规划时间。只读问题与未发生写入的失败需另报，不纳入中位数。
- 在 `events.jsonl` 区分 `draft_result` 的实际模型请求、`parallel` 的参数匹配，以及 `candidate.accepted` 的现场复核。模型参数一致时仍可能因插话或状态改变被丢弃。候选输入与命中缓存的 token 另计。测试进程可能仍会记录未选中分支的尾部开销。
- 在此目录运行 `python live_candidate_compare.py <混合场景目录> <演示场景目录> <新输出目录>`，输入需是含预览的同版合成会话。只回放同一份模型输入，不接触桌面。以同一批三路请求的第一路作为单候选对照，两个条件共用同一个 Director 结果。比较按时匹配数和可派发时间，不能据此推断单独运行时的负载、耗时和实际修改成功率。

## 连续输入回归

在 `eval/app-tools` 下运行 `python live_schedule_check.py <旧测试程序> <新测试程序> <新结果文件.json>`，使用真实 Rust 会话和固定时长的模拟回复，检查单句、快速回复、密集补充、较晚改口、连续替换和切换窗口。模拟器在新决定之前故意交回旧的取消计划，检查原话没有遗失或重复，执行器保持等待，最终接手有效。不访问桌面和模型。该测试只能说明调度的影响。

实机仍用 `live_followup.py` 和常规 PowerPoint 流程。Rust 返回计时参数，Windows 驱动只负责等到指定时刻再向会话提交计时事件。会话接受替换时，测试传输中断原来的 Director 和候选，等待旧请求响应退出后复用进程。时间线中的 `superseded` 表示会话更换了请求，`discarded` 表示测试进程丢弃了过期返回。统计按最终有效请求重新归属每句话，中断请求已知的 token 单列，服务没有返回用量时无法推断真实开销。
