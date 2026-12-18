# Windows 应用对照测试

用真实程序和独立生成的工作副本考察模型能否把整条流程做完。任务说明、程序反馈和工具清单供模型使用。评分器在执行结束后独立读取保存结果。预检参数与答案不会传给真实模型。

## Windows 真机回归

按下节配置好测试二进制、桌面软件和模型桥后，在本目录顺序执行。个人浏览器测试会在当前账户实际打开公网标签页，结束时只尝试关闭仍与目标一致的新标签，失败时可能留有打开的标签页。SCOUT_LIVE_CONFIG_DIR 指向已经配置了 Agent 模型的 Fairy 配置目录。也可以用末尾的 --model-command 指定另一台机器上运行 live_browser_planner --ignored --nocapture 的同版本测试程序，网页正文会发给该模型。

```powershell
$exe = $env:FAIRY_TEST_CANDIDATE
$native = Get-Content ./native60.txt
python -B suite.py --a $exe --b $exe --recheck --out ./desktop01 --budget 12 @native
python -B public_browser.py --exe $exe --out ./chrome01.jsonl
python -B public_browser.py --exe $exe --out ./game01.jsonl --tasks keyboard.tsv
python -B public_browser.py --exe $exe --out ./edge01.jsonl --brand Edge --only A01 A03
```

100 项由 native60.txt 的 60 项和 public_tasks.tsv 的 40 项组成。游戏和 Edge 为额外检查。public_followup.tsv 提供补充来源，不能覆盖原网址的失败记录。网页任务用真实路由、工具定义、模型和浏览器，由测试驱动限定可执行动作。它不经过聊天界面、任务调度及完整的生产执行循环。网页检查标题、正文和回答中的关键词，& 表示同时需要，| 表示任选，涉及多项要求和动态版本时还应核对回答全文。桌面测试用独立工作副本，需检查 report.json 的 complete 及逐项 checks，不能只看模型摘要。

## 运行

先按 `../win11-long/README.md` 配置 Windows 驱动、模型桥和两份带有 Windows 基准入口的测试可执行文件，随后在本目录使用 `python -m pip install -r requirements.txt` 补齐依赖。使用已解锁的独立测试桌面，准备好相应软件与许可。启动前关闭测试桌面上其他 PowerPoint 和 eDrawings 实例。SolidWorks 会按 PID 另开测试进程，使用独立零件模板，拒绝复用已有实例。

PDF 通过 `FAIRY_PDF_PYTHON` 指向本机安装 pypdf 的 python.exe 绝对路径，使用隔离模式解析。CAD 按安装位置设置 `FAIRY_EDRAWINGS_EXE`、`FAIRY_SW_EXE` 和 `FAIRY_SW_TEMPLATE`。其余 Windows 程序沿用原驱动配置。

```powershell
$env:FAIRY_PDF_PYTHON = (Get-Command python.exe).Source
python -B suite.py --a $env:FAIRY_TEST_BASE --b $env:FAIRY_TEST_CANDIDATE --out ./run01 --budget 12 complex_office.word_math complex_office.word_edit complex_office.review
```

每次运行使用新的输出目录。多项任务用空格连接。每组题按 A→B、B→A 交替顺序单次运行。一个桌面同一时间只有一个执行器。运行期间手动切换窗口会影响结果。

| 应用 | 任务名 | 检查对象 |
| --- | --- | --- |
| Word | office_cases.word | 标题、正文、表格、批注锚点、保留段 |
| Word | complex_office.word_math、complex_office.word_edit | 可编辑公式、分子分母、同时上下标、根号内平方、原位修改、文档结构 |
| Word | complex_office.review、data_office.proof | 两组删除插入修订、批注锚点、保持修订模式 |
| Word | extended_cases.typeset | 分级标题、颜色、字号、对齐、斜体、公式、批注与保留项 |
| Excel | office_cases.excel、data_office.excel | 公式重算、含等号的判断、汇总、数值精度、筛选边界和隐藏行、图表及数据系列、未改工作表 |
| PowerPoint | office_cases.slides、extended_cases.publication | 多页排版、文本变化、格式、插页、多行正文、导出文件的实际页数和顺序 |
| Chrome | desktop_cases.form | 跨表推断、文本和下拉框、正反勾选、受保护字段和零提交 |
| Explorer | desktop_cases.folder | 同名冲突、原件和副本改名、新目录、文件字节 |
| VS Code | desktop_cases.code、extended_cases.code | 三个标签联动、边界运算、样式和说明文档、保留重复文本、落盘 |
| PDF | read_cases.pdf | 四页查找、条件汇总、跨表匹配、文字批注及来源页 |
| eDrawings | read_cases.drawing | 两部件包围盒、面片数、退化面、表面积、单位和文件哈希 |
| SolidWorks | model_case.plate | 参数化零件的类型、活动配置、特征总数、拉伸命名和深度、原件保护 |

## 计分

- 正常结束且全部检查通过才计为完成。环境初始化失败的样本单列。统计以执行器 elapsed_s 为准，fixture_s 包含启动、核验和清理时间。
- summary.json 保存二进制和任务入口的 SHA-256。两组目标按临时目录归一化后比较，另存未归一化文本的哈希。测试辅助文件中使用合成数据。表单事件只发往回环地址，Explorer 复用原基准的测试文件过滤器。
- --probe 使用固定调用预检，需要单独的测试观察器桥。它不会生成真实模型摘要，只读任务只能检查工具是否返回正确数据。预检结果不参与计分。
- 运行目录会包含工作副本和内部日志，分享时只使用脱敏后的结果文件。

## 应用任务修复后复查

在同一条 suite.py 命令中添加 `--recheck` 可只在 B 上用真实模型检查调整后的代码。保留原来的两组结果，使用新的输出目录，在比较前核对任务的 goal_sha、评分项和原始预算。该模式不能和 `--probe` 混用，复查结果单独报告。

## 单题复查

对旧基准中的任务，可复用相同执行器、工作副本生成逻辑、模型参数与评分器。运行程序将核对冻结的源码摘要和首次规划输入。示例中的最后一个数字选择原基准中的第 7 题。

```powershell
python -B regression_case.py ../win11-long $env:FAIRY_TEST_CANDIDATE $env:FAIRY_PRIOR_RUN ./recheck01 7
```

## 网页与高级文档任务

网页组使用同一候选测试程序作为 A、B，可执行文件应同时包含 web_arm 测试入口和新版后台工具。共同开放浏览器基本操作、tabs、extract。普通 A 另开受约束的 upload_file，B 通过 web_scan、web_act 和当前视图的动作清单执行操作。使用一次性 Chromium 配置、127.0.0.1 临时站点、本地附件和下载目录。使用保留域名 example.test 的模拟地址，不连接邮件系统。站点从收件记录、文件内容和事件顺序独立评分。所有测试均限制在本次样件。

```powershell
python -B suite.py --a $env:FAIRY_TEST_CANDIDATE --b $env:FAIRY_TEST_CANDIDATE --out ./web01 --budget 12 browser_cases.draft browser_cases.reply browser_cases.booking browser_cases.inbox browser_cases.compare
python -B suite.py --a $env:FAIRY_TEST_CANDIDATE --b $env:FAIRY_TEST_CANDIDATE --out ./web02 --budget 12 browser_cases.forward browser_cases.uncertain browser_cases.export
python -B suite.py --a $env:FAIRY_TEST_BASE --b $env:FAIRY_TEST_CANDIDATE --out ./docs01 --budget 12 advanced_cases.word advanced_cases.budget advanced_cases.pivot advanced_cases.slides
python -B suite.py --a $env:FAIRY_TEST_BASE --b $env:FAIRY_TEST_CANDIDATE --out ./pdf01 --budget 12 long_pdf.notices
```

另有 browser_cases.generated 用于页面生成 CSV 的下载预检。固定调用预检仅检查执行器，不能计为模型成绩。使用 v9 的 observer_off.exe 预检时设置 FAIRY_B7_OBSERVER_MODEL 为 off，恢复真实 A/B 前取消该环境设置。browser_cases.uncertain 会故意隐藏即时投递回执，任务要求仅投递一次并改查发件记录。

浏览器防误操作集成测试为 computer::cdp::workflow::isolated_form_guards。单独运行该忽略测试时，用 FAIRY_WEB_TEST_ROOT 提供尚不存在的绝对临时目录。测试会在独立页面检查密码、停用控件、整批校验、重复选项、附件范围、状态变化、页面遮挡、旧回执、重复投递和标签切换。


## 按需动作和前缀缓存

使用 --page-cache-ab 时，两边都开启网页交互能力。A 指向上一版支持 web_fill 等五个直接工具的可执行文件，B 指向提供 web_scan 和 web_act 的新版。任务、预算、模型及评分标准相同。B 的基准桥在同一任务、同一组工具且原始前缀完整时省略重复声明。切换工具时仍发送新声明，每轮严格校验允许调用的名称。branches.json 的 usage.cachedInputTokens 之和除以 usage.inputTokens 之和是主模型的加权命中率。分母不包含观察模型。

## Adobe 测试

在仓库根目录使用 node eval/app-tools/creative_compat.cjs 运行模拟接口测试，无需安装 Adobe。不同版本标签只验证探测逻辑，不能据此认定对应版本实机通过。

Windows 实机测试需要已启动且空闲的应用，不能打开其他文档。下面的命令各用一个新的、从未使用过的本地文件夹。脚本生成独立样件，限定唯一窗口，调用 Rust 工具，重开新副本做独立检查。没有模型、任意鼠标操作、强制终止或退出宿主。使用顺序执行以避免干扰。

```powershell
python -B eval/app-tools/creative_fixture.py Illustrator $env:FAIRY_TEST_CANDIDATE ./run-illustrator
python -B eval/app-tools/creative_fixture.py Photoshop $env:FAIRY_TEST_CANDIDATE ./run-photoshop
```
