# Fairy Windows 输入实现对照与回归记录

2026-12-28 · 早期基线 Fairy `53a2e6e` · [Live 说明](fairy-live.md)

**拖动有两种不同的症状。** Desktop 的画图曾把笔迹连到静止的系统鼠标位置，修复虚拟光标浮层后重放通过。misaka 的 Windows 11 画图用鼠标消息无法落笔，虚拟触摸能落笔，但系统会隐藏箭头。Fairy 现将普通前台点击和拖动统一为[系统鼠标输入][pointer]，正常结束时归位，用户接手时保留接手位置。下文对照 13 个开源项目，逐项说明应用如何接收输入、哪些做法会动用户鼠标，以及用什么证据判断操作生效。

## 先找实际执行路径

| 变更 | Fairy 代码入口 | 影响范围和容易漏测的行为 |
| --- | --- | --- |
| `2fa8310` 共享光标 | [Driver::cursor][localcua]、[驱动补丁][patch]、[Windows Pointer][win] | 本地和驱动共用光标。Windows 前台拖动也从系统鼠标输入改为窗口消息，改变了应用能感知的按键状态。 |
| `7e58c1e` 速度、窗口、采集 | [foreground_action][actions]、[check_pointer][win]、[屏幕取帧][capture] | 启动驱动时传入 `--glide-ms 160`。合成画面的坐标点击可命中弹层。窗口快照、控件引用和拖动仍有各自的窗口校验。 |
| `f8bfbf5` 桌面延迟 | [tab_summary][win] | 复用系统桌面识别，遇到桌面直接结束标签查询。截图、控件读取和名称匹配仍可耗时。 |
| `2faf4b1` 键盘与语音 | [route_speech][live]、[首轮决策][speech]、[实时会话][realtime] | 共用首轮决策、工具和目标解析。部署版本、模型配置、输入内容和上下文仍会影响工具选择。 |
| `e87d862` 点击激活 | [click_presses][actions]、[任务栏与坐标分发][vision]、[PrimaryAction][win] | 区分控件主操作和鼠标按压次数，处理透传浮层与旧式辅助功能接口。 |
| `53a2e6e` 按落点区分主按钮和箭头 | [point_element、click_owner、same_click][win] | 这次改动只涉及控件命中和归属。当前拖动没有调用这三个函数。 |

[构建脚本][build]锁定 CUA `fb3fb6b9`，Windows 另应用[光标补丁][patch]和[控件树补丁][uipatch]。根据日志中 `run_steps` 的 `delivery_mode` 和手势参数，可以对照 [local_pointer][localcua] 确认分支。多点轨迹走本地前台路径。普通两点拖动也走这条路径，支持时长、步数和鼠标键参数。

- **普通前台点击和拖动**分别经过 [foreground_action][actions] 和 [foreground_drag][localcua]，共用 [Mouse][pointer]。点击时虚拟光标直接到达目标并显示点击反馈，无需等待 160 毫秒滑行。拖动仍滑到起点，再沿轨迹更新。两者都先绑定实际命中窗口，用 [SendInput][sendinput] 移动、按下、松开和归位。系统指针在动作期间实际移动，应用仍可能在目标处显示它。没有全局隐藏箭头或按窗口类分流。
- **接手和停止。** 手势期间监听鼠标按键、移动和滚轮。钩子按注入标志和本进程的 32 位标记识别本次输入。其他鼠标输入会唤醒手势，停止后续移动和按下，释放 Fairy 按下的键并保留接手位置。普通取消或报错仍会释放并归位。触控板和其他软件的鼠标输入也能中断。已落下的笔迹可能保留。
- **带条件或修饰键的驱动步骤**以及未解析的选择器仍由 CUA 处理。直接交给 CUA 的 Windows 拖动经过补丁中的 `post_drag_screen`，沿用[窗口消息实现][cuamouse]。后台操作和单独悬停保留原路径。
- **外观与输入分开验证。** [原版 CUA][cuamove] 的桌面移动会移动系统指针，窗口移动可以只画浮层。Fairy 调用 `move_cursor` 时，`pulse` 让光标直接定位并显示点击反馈，`pressed` 让它跟随已计时的拖动采样点。光标到位时，窗口仍可能拒收或忽略动作。

## 拖动为何容易出现假成功

| 源码证据 | 对 Fairy 的含义 |
| --- | --- |
| [AutoHotkey ControlClick][ahk] 向目标控件投递按下和抬起。[PostMessageW][post] 在消息入队后即可返回。 | 即使每次调用都成功，应用仍可能没有进入绘制状态。把等待加长无法补齐系统按键状态。 |
| [WPF 鼠标设备][wpfd] 用 `GetKeyState` 查按键。[CUA 前台拖动][cuafg] 为这类控件使用系统输入。[CUA 的 WinUI 3 记录][cuadrag] 说明其测试宿主忽略投递的拖动，笔或触摸又可能激活窗口，因此该后台路径返回不可用。 | 消息里的 `MK_LBUTTON` 和系统感知的按下状态可以不同。后台不抢焦点、系统鼠标不动、应用收到连续笔划是三项独立要求。上述现象还不能确定 Win11 画图走了哪条内部路径。 |
| ReactOS 画图在[画布内部按下][canvas]后设置绘制状态并捕获鼠标，[移动][paintmove]时根据状态绘制，[抬起][paintup]时释放并结束笔划。 | 这是可查源码的对照实现。只知道顶层窗口是画图，仍缺少实际接收子窗口、画布命中和工具状态的证据。 |
| [FlaUI 拖动][flamouse] 经 [Position][flapos] 操作系统指针。[pywinauto 拖放][pywin] 有起拖微移，底层使用 [SetCursorPos][pymouse]。[Appium Windows][appdrag] 实现端点拖放。 | 可参考按下、移动、释放的顺序。起拖微移会给自由绘制添一小段线，端点拖放也无法表达闭合轮廓。直接采用系统鼠标输入会占用用户指针。 |
  | [CUA 触摸设备][cuadev] 试图减少触摸转鼠标的影响，但[实际实现][cuainj]只插入 1 至 3 次直线移动，还可能两次调用 `SetCursorPos` 归位。[中途失败][cuaerr]可能已有部分动作生效。 | 只量起点和终点会漏掉指针跳动，也可能覆盖用户同时进行的移动。重复发送整笔可能叠画。 |
| [Sunshine][sun] 分开处理按下、接触中更新、抬起与取消，分别创建[触摸][sundev]和[笔][sunpen]设备。Windows 的 [CURSOR_SUPPRESSED][cursor] 表示触摸或笔输入期间系统抑制光标显示。 | 连续接触和取消处理值得借鉴。合成笔或触摸仍需独立验证画布反应、焦点和系统箭头的可见性，现有证据不足以把它当作无干扰方案。 |

### Desktop 的串线复现与修复

12 月 28 日 15:29 的实验中，第 168 条记录的第一笔有 16 个点。在 1600 × 873 的截图上，横坐标范围为 345–615，纵坐标范围为 195–500。画布上却出现了多条指向系统鼠标位置的直线。单独发送窗口消息可以画出正确的折线，拖动期间改变另一个窗口的层级则能复现串线。

[CUA 的浮层渲染循环][overlay]在绘制期间每隔约 80 ms 重新设置浮层的窗口层级。即使鼠标静止，[Windows 也可能因窗口层级变化生成移动消息][syntheticmove]。画布在按下期间捕获鼠标，便可能把系统鼠标位置当作下一个绘制点。[驱动补丁][patch]沿用 CUA 的层级检查，补上无绑定窗口时的判断。只有浮层偏离目标层级时才重新排列。动画和轨迹采样保持原样。

| Windows 10 22H2 交互桌面对照 | 旧驱动 | 新驱动 |
| --- | --- | --- |
| 系统鼠标静止，私有测试窗口在虚拟拖动期间收到的额外 `WM_MOUSEMOVE` | 6 条 | 0 条 |
| 用 [run_steps][localcua] 在新画布上重放同一组 5 次点击和 4 笔拖动 | 多笔连向系统鼠标 | 树冠、树干和星星可辨，缩小窗口后笔迹保留 |
| 两次回放中采到的系统指针移位或隐藏 | 310 次采样均未发现 | 359 次采样均未发现 |

回放使用日志坐标，绕过模型决策。缩小窗口让系统鼠标离开画布，排除画笔悬停预览。此次结果只覆盖该版本画图的连续笔迹。新增的交互测试 `virtual_drag_does_not_generate_physical_mouse_moves` 需要保持系统鼠标静止，并使用已应用补丁的驱动。

### misaka 的无笔迹记录

15:38 的 22 次前台拖动中，21 次返回发送成功，最后一次停止，可能部分生效。成功返回的 21 次里有 12 次首尾重合。第一笔有 16 个点，在 1600 × 957 的截图上横跨 652–947、纵跨 350–665。`tool_started` 记录的是[转换前的截图像素](../app/src-tauri/src/computer/live_batch.rs)。旧回执只计算首尾位移，完整闭合路径也会显示 `(0,0)`。现在 [drag_receipt][localcua] 同时给出传入点数、截图像素范围和首尾位移。回执仅描述发送的轨迹。

另开一张空白画布，在 Windows 11 画图 `11.2609.441.0` 上做输入对照。UIA 确认画笔已启用，起点和终点都在画布内。前台路径使用的 `WindowFromPoint` 和 CUA [逐层查找可见子窗口][childpoint]的算法都命中 `Microsoft.UI.Content.DesktopChildSiteBridge`。焦点在其零尺寸子窗口 `InputSiteWindowClass`。

绕过模型和浮层，直接发送悬停、按下、20 个带左键状态的移动点和抬起。对命中窗口和焦点窗口各试异步投递和同步发送，再分别向根窗口、`MSPaintView` 和 `AfxWnd140u` 投递。7 组均未在按下后采到鼠标捕获，抬起后检查每条线段所在的 320 × 100 区域，均未发现笔迹。单独投递 `WM_POINTERUPDATE` 时 Windows 返回错误 1002。系统生成的[指针事件][pointerinfo]另有与输入关联的数据。仅修改窗口句柄、换成同步发送或替换消息编号没有解决落笔问题。

在同一新画布上单独试了一笔 [Windows 合成触摸][injectms]。起点和终点相差 240 × 20 屏幕像素，中间发送了 20 次更新。局部像素从全白变为连续 243 列、706 个有色像素，间隔 600 ms 再读结果相同。触摸前、触摸中、抬起后分别采样 229、395、814 次，系统鼠标位置均未变化。但在触摸中的 331 次和抬起后约 800 ms 的全部 814 次采样中，系统均报告 [`CURSOR_SUPPRESSED`][cursor]。之后确认箭头恢复可见。测试窗口已关闭，未保存画作。

**旧版虚拟触摸的适用范围。** [CUA 的 WinUI 判断][cuawinui]检查顶层窗口类 `WinUIDesktopWin32WindowClass`。它对识别出的 WinUI 3 [后台拖动][cuadrag]返回不可用，通用[前台拖动][cuafg]使用系统鼠标。此次画图顶层为 `MSPaintApp`。`a67476c` 只看起点实际命中的 WinUI 子窗口类，不判断应用名。这个类也承载工具栏，触摸可能被理解为平移或滚动。其他宿主还可能发生触摸转鼠标。这个旧版本不调用鼠标移动或归位接口。

每笔触摸使用一个设备。坐标按虚拟桌面左上角换算，关闭触摸反馈图形，保留 Fairy 的光标。按下后逐点更新，正常结束时在最后成功送达的坐标抬起。中断时在该点发送带取消标志的抬起事件并销毁设备。失败不重放整笔。回执中的「虚拟触摸已发送」记录投递结果，无法证明应用留下了笔迹。

**旧版触摸的 Desktop 集成验证。** 在 Windows 10 的 WinUI 3 测试画布上通过 Fairy 的 `run_steps` 重放原始四笔。应用读回的触摸轨迹按序匹配全部 54 个输入点，四笔均独立抬起。Windows 有时会在一次移动通知中合并多个采样点。仅取当前点时第一笔缺角，测试画布通过 `GetIntermediatePoints` 读回了合并的点。另测中断后重新起笔，前一笔已结束，未发生跨笔连线。旧版 Win32 画图的 5 次点击和 4 笔拖动也重放通过。misaka 上只做过上述独立的触摸实验，未用集成后的程序再次绘制。

另一个独立对照是 Desktop 上的 WPF InkCanvas。系统鼠标停在测试窗口外时，窗口能读到两组共 36 条原始鼠标消息，画布收到的鼠标事件和笔画数均为 0。把测试窗口放在静止的鼠标下方，两组各留下一笔。[WPF 输入实现][wpfover]在输入源尚未激活时检查捕获窗口与真实鼠标落点。这项实验解释了 WPF 行为，WinUI 的处理细节仍需单独核对。

## 一次 click 如何落到正确的控件

[WinUI 模板][split]把主按钮和箭头都放在 UIA 原始视图中。[父级 Invoke][action] 会走主按钮，[Expand][peer] 才是展开语义。[CUA][cuaclick] 能显式请求展开，[FlaUI][flaexpand] 在不同框架下调用内部按钮或展开接口。Fairy 保留一个 `click` 入口，模型不需要知道内部按钮名称或箭头朝向。

- **按实际落点操作。** [Appium Windows][appium] 支持元素内偏移或中心点。Fairy 保留传入的坐标，按钮主区域、箭头、弹出选项如何处理鼠标由目标应用决定。前台点击不再调用控件主操作，也不在操作后额外折叠菜单。后台控件操作仍有 `Invoke`、`Toggle` 和 [DoDefaultAction][actionms]。
- **按名称定位。** [任务栏名称命中][vision]与控件引用都从控件范围得到中心点，任务栏坐标相对任务栏窗口换算。普通点击按实际传入的次数发出鼠标按压。`double_click` 发两次，按名称定位时的 `right_click` 发一次。控件自报的默认动作名称不决定次数。
- **控件归属。** [ElementFromPointBuildCache][hitms] 和原始父链仍用于识别点击候选、比较是否同一控件。不同进程的透传浮层可能需要在接收窗口内查找可见控件。[pywinauto][pyraw] 也记录了原始视图遍历的开销。

### Desktop 对照结果

同一 WinUI 3 样例，两种相反的箭头布局，分别点主按钮和箭头。以下是修复前的独立对照实验，结果来自样例自身的事件记录。

| 做法 | 主按钮两次 | 箭头两次 |
| --- | --- | --- |
| 向子窗口投递鼠标消息 | 均无响应 | 均未展开 |
| 调用父控件 Invoke | 均触发主操作 | 均误触主操作 |
| 按原始视图落点执行 | 均触发主操作 | 均展开并成功选择 |

`53a2e6e` 的后续验证在 Windows 10 22H2 交互桌面通过实际 `run_steps` 做了 15 次点击。覆盖文字和图标、左右布局、普通和切换式拆分按钮、原生画图的刷子与蜡笔。画图菜单另起窗口，首次沿用旧窗口被拒，重新查询前台后选中蜡笔，画布辅助功能描述随之变化。6,189 次系统指针采样未发现移位或隐藏，图标句柄有 6 次变化。采样间隙仍可能漏掉瞬时变化。

这组验证用测试入口提供坐标，未经过模型。WinUI 用普通 Flyout，独立 MenuFlyout 样例直接调用 `ShowAt` 也触发资源错误 `0x80073B01`，该变体未通过验证。这些结果没有覆盖 Win11 画图落笔或整轮浏览器启动。

## 光标闪烁、控件并行和应用启动

**捕获。** [OBS 的 GDI 路径][obsdc] 将 `SRCCOPY` 取图与绘入光标分开，[WinRT 路径][obs]单独控制是否采集指针。Fairy 的 [Live 桌面取帧][capture] 已去掉 `CAPTUREBLT`。[该标志][bltms]影响分层窗口是否进入图像。验证时可以对照空闲、仅连续取帧、仅虚拟滑行和实际操作，分别记录系统箭头位置、可见标志、图标句柄，以及截图里菜单和浮层是否完整。截图不含箭头、箭头换形、用户看到箭头消失各有不同证据。现有采样没有单独证明高频闪烁的根因。

**并行。** [UIA 缓存][cachems]减少跨进程往返，[微软的桌面查询说明][findms]指出整棵桌面子树可达数千项。Program Manager 是系统桌面窗口，旧的标签摘要路径可能把整个桌面当作应用窗口遍历。修复只跳过这次标签查询。[观察][vision]的截图与控件可以并行返回。[按名称定位][match]有预读时并行处理控件、OCR 和可用的图标候选，两路一致可提早结束，未形成一致时可能继续等待和仲裁。没有预读数据时只有控件路径。

**只读快照。** [标签摘要和窗口控件][win]使用 [UIA 的 AutomationElementMode_None][cachems]，只获取需要的缓存数据。图册只处理截图像素，候选框不触发 UIA 查询。普通前台点击按位置发送，后台控件操作在执行时解析相应控件。Desktop 画图对照中，两版都读到 107 个控件，其中 66 个带主操作，13 个支持展开。

**实测时间线。** misaka 11:30:43 的一次预读中，窗口控件读取 2,960 ms，调用方等待 0 ms。11:33:28 的另一次定位中，`omni_controls.window_ms=648`，`wait_ms=0`。OCR 在定位开始后 1,109 ms 提出候选，图标候选在 3,745 ms 到达。仲裁本身用了 1,845 ms，结束时累计 5,631 ms。这次主要等图标候选和仲裁。把所有并行耗时相加、把累计耗时归给控件读取，都会误判。

**输入与切窗。** [OpenAI Agents JS 的实时会话][agents]通过同一传输对象接收文本和音频。Fairy 开启实时模型时，键盘整句和语音共用首轮决策与工具，输入载荷、音频结束检测和预读时机仍有差异。相同配置下可以比较两条路径拿到的工具与上下文，模型具体选择保留给模型。[PowerToys Window Walker][windowwalk] 单独处理已最小化窗口的恢复。[Playwright Chromium][play] 用浏览器协议向页面发送坐标和按键状态，其成功范围不含桌面任务栏和原生画布。

| 排查的问题 | 日志或代码证据 | 可判断的范围 |
| --- | --- | --- |
| 有没有选择 `switch_app` | `input_received`、`omni_response`、`omni_action` 或 `tool_started` | 核对来源、上下文和实际调用。选了任务栏点击的请求没有走启动接口。 |
| 是解析慢、启动慢还是页面慢 | [request_switch][switch] 的 `switch_resolved`、`launch_submitted`、`launch_window`，以及[前台绑定][adapter] | 名称解析、提交启动、窗口出现和页面可用分别计时。已有窗口和按窗口 ID 切换不一定产生启动事件。 |
| 是截图、标签摘要还是控件慢 | `omni_frame_sent.capture_ms` 和 `tabs_wait_ms`，另对照 `observe` 的 `foreground_frame`、`window_controls_pending`、`window_controls.wait_ms` | 取帧和等待标签摘要分别计时。截图先返回时，后台控件可能尚未读完。 |
| 定位为何卡住 | `omni_controls`、`omni_ocr`、`omni_gallery`、`system_one`、`omni_match`、`omni_consensus`、`omni_arbitration` | 按同一请求和时间顺序核对读取总时长、剩余等待、候选来源、次数与仲裁。 |
| 光标到了，操作生效了吗 | `omni_dispatch` 或同一调用的 `tool_started` 与 `tool_result`，再对照目标应用 | 区分未发出、已投递、途中停止和应用已变化。日志缺少应用状态时保留未知。 |

## 系统鼠标的 Desktop 验证

在 Windows 10 交互桌面向 `run_steps` 提供日志坐标，绕过模型选点。在新画图窗口中展开画笔、选中蜡笔、换色并画出四笔，缩小窗口后仍有完整树冠、树干和星星。该轮鼠标从 `(991, 528)` 回到同一位置，348 次采样均为可见。WinUI 3 测试画布的四笔按顺序读回全部 54 个点，均独立抬起。另测取消再起笔，没有跨笔连线。

Desktop 的 WPF 测试画板沿用与 Skydive 对照时的控件。打开颜色、选绿色、画一条横线。两次动作都记录为按钮点击，没有记录 `Invoke`、`Expand` 或 `Collapse` 调用。选色约 26 毫秒后记录到菜单关闭，第一条绿色线的首尾相差 520 × 0 像素。另在 WinUI 3 画布连续原地点击三次、双击、长按、拖动，共收到七对按下和松开。

在空白测试区按下后，原位截图能看见箭头副本，松开后该区域恢复空白。另一进程在长按和拖动期间注入移动、按键或滚轮，确认 Fairy 报告中断、系统按键松开、坐标保留在接手位置。此处模拟的是外部鼠标输入，没有测量真实硬件的延迟。以上结果未覆盖 Win11 画图和游戏。

### 原位光标与松开时的位置

`86306c3` 在滑行开始时就画出副本，半透明边缘与固定底色混合。新版等实际指针离开原位才显示副本，按像素保留透明度。Desktop 的独立测试窗口使用带半透明边缘和偏移热点的彩色光标，在相同深色背景上对照系统绘制结果。64 × 64 区域中，旧版有 1,628 个像素的 RGB 值不同，新版为 0。这个测试只验证该静态指针的外观。

旧版在最后一次松开后立即归位。测试窗口处理三次松开时读到的都是原位。新版普通前台点击默认按住 35 毫秒，最后一次松开后再停留 50 毫秒。重测三次都读到目标位置。WPF 画板上的颜色和绿色按钮也都在目标处处理松开，菜单收起，第一笔横线长 520 像素。另一进程在松开后的停留期移动鼠标，指针保留在接手位置。

## 关联回归用例

[CUA 的 WPF 滑块用例][wpf]在拖动后重新读取滑块的值。[WinUI 滑块用例][winuitest]验证的是直接写值。两者会得到相似的界面结果，却覆盖了不同的输入路径。下面是开发时的对照用例，不给日常模型调用增加检查、重试或工具约束。

| 改到的部分 | 一起复查的场景 | 能证明生效的结果 |
| --- | --- | --- |
| 光标、动画、截图 | 本地和 CUA 交替移动，短移、长移、连续取帧、拖动中止 | 共用一个虚拟光标，前台点击直接定位，拖动途中不反复起滑。全程采样系统箭头并对照录屏，松开后无残留按压。 |
| 坐标、绑定、缩放 | 偏移窗口、不同 DPI、透传浮层、弹出菜单独立窗口、移动中的窗口 | 点击和拖动指向可见位置，命中记录与应用结果一致。旧窗口被拒与已投递无响应分开记录。 |
| 点击和次数 | Chrome、Edge、开始、搜索。对照名称和坐标、普通按钮、开关、显式双击、右键、长按 | 记录初始状态。目标窗口、菜单或搜索焦点按预期变化，开关只翻转一次，显式手势产生对应效果。 |
| 拆分控件和菜单 | 主按钮与箭头、左右或上下布局、文字与图标、展开后选蜡笔再落笔 | 主操作、展开、选项改变和画布笔迹分别核对。主按钮内邻近点归属相同，箭头独立。 |
| 拖动与中断 | 真实画布上画折线、首尾重合三角形、短线，再单独拖滑块。中途停止后开始下一笔 | 对照操作前后画布，排除浮层。拐角、各边和闭合处有持久笔迹，无错误直连或跨笔连线。滑块回读数值。停止时记录已有部分。正常结束核对原位，外部移动、按键和滚轮中断后核对接手位置及按键状态。 |
| 文字、语音、观察和切窗 | 同一输入目标、模型配置与初始桌面，分别覆盖冷启动、已有窗口、最小化窗口 | 对比工具可见性与实际选择，分别记录首个动作、定位、启动提交、窗口可见和可交互时间。 |

仓库已有的测试入口包括 [共享光标和缩放坐标][localcua] 的 `local_and_cua_moves_share_one_virtual_cursor`、`omni_click_and_drag_match_live_pixels_on_an_offset_scaled_window`，[路径拐点][motion] 的 `drag_times_the_whole_path_and_visits_each_corner`，[点击次数][actions] 的 `clicks_use_the_requested_press_count`、[系统鼠标释放与归位][pointer]的 `foreground_stroke_releases_and_restores_the_pointer` 和[首轮决策][speech]的 `keyboard_and_microphone_schedule_the_same_first_action`。实机结果另按[日常任务对照](../eval/live-real/README.md)记录。源码链接固定到本次核对的上游提交，Fairy 路径指向本仓库。

[localcua]: ../app/src-tauri/src/computer/cua.rs
[patch]: ../app/scripts/cua-pointer.patch
[win]: ../app/src-tauri/src/computer/win.rs
[pointer]: ../app/src-tauri/src/computer/win_pointer.rs
[sendinput]: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput
[actions]: ../app/src-tauri/src/computer/actions.rs
[capture]: ../app/src-tauri/src/context/win.rs
[live]: ../app/src-tauri/src/live/mod.rs
[speech]: ../app/src-tauri/src/live/speech.rs
[realtime]: ../app/src-tauri/src/live/realtime.rs
[vision]: ../app/src-tauri/src/computer/live_vision.rs
[build]: ../app/scripts/build-cua.mjs
[uipatch]: ../app/scripts/cua-win-uia.patch
[motion]: ../app/src-tauri/src/computer/mod.rs
[overlay]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/overlay.rs#L1486-L1500
[syntheticmove]: https://devblogs.microsoft.com/oldnewthing/20031001-00/?p=42343
[childpoint]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/input/mouse.rs#L104-L132
[pointerinfo]: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getpointerinfo
[injectms]: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-injectsyntheticpointerinput
[cuawinui]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/input/delivery.rs#L243-L258
[wpfover]: https://github.com/dotnet/wpf/blob/6bdc37ecaa75215588bf41ee80704df115756be8/src/Microsoft.DotNet.Wpf/src/PresentationCore/System/Windows/InterOp/HwndMouseInputProvider.cs#L1160-L1207
[cuamouse]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/input/mouse.rs#L290-L357
[cuamove]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/tools/move_cursor.rs#L35-L60
[ahk]: https://github.com/AutoHotkey/AutoHotkey/blob/b0c699403a188803c56f09e37aa30da7fccf6826/source/lib/win.cpp#L570-L603
[post]: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-postmessagew
[wpfd]: https://github.com/dotnet/wpf/blob/6bdc37ecaa75215588bf41ee80704df115756be8/src/Microsoft.DotNet.Wpf/src/PresentationCore/System/Windows/Input/Win32MouseDevice.cs#L33-L64
[cuafg]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/tools/drag.rs#L320-L355
[cuadrag]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/tools/drag.rs#L253-L265
[canvas]: https://github.com/reactos/reactos/blob/45216eb1b3a76ba0e5633803da55d81b969827cb/base/applications/mspaint/canvas.cpp#L510-L519
[paintmove]: https://github.com/reactos/reactos/blob/45216eb1b3a76ba0e5633803da55d81b969827cb/base/applications/mspaint/canvas.cpp#L546-L589
[paintup]: https://github.com/reactos/reactos/blob/45216eb1b3a76ba0e5633803da55d81b969827cb/base/applications/mspaint/canvas.cpp#L672-L689
[flamouse]: https://github.com/FlaUI/FlaUI/blob/fd7cc64ab01908a0ae4cc7d05e704caa34f98d16/src/FlaUI.Core/Input/Mouse.cs#L290-L300
[flapos]: https://github.com/FlaUI/FlaUI/blob/fd7cc64ab01908a0ae4cc7d05e704caa34f98d16/src/FlaUI.Core/Input/Mouse.cs#L73-L94
[pywin]: https://github.com/pywinauto/pywinauto/blob/46b1b0ae8b6cc1a5cb066ada7f88e44677231a47/pywinauto/controls/win_base_wrapper.py#L270-L289
[pymouse]: https://github.com/pywinauto/pywinauto/blob/46b1b0ae8b6cc1a5cb066ada7f88e44677231a47/pywinauto/windows/mouse.py#L217-L222
[appdrag]: https://github.com/appium/appium-windows-driver/blob/83193ee24bc20c7d819ad886ce4457c680cbc4dc/lib/commands/gestures.ts#L348-L405
[cuadev]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/input/inject.rs#L770-L798
[cuainj]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/input/inject.rs#L842-L881
[cuaerr]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/input/inject.rs#L261-L265
[sun]: https://github.com/LizardByte/Sunshine/blob/65f14e1003f831e776c170621bd06d8292f65155/src/platform/windows/input.cpp#L782-L815
[sundev]: https://github.com/LizardByte/Sunshine/blob/65f14e1003f831e776c170621bd06d8292f65155/src/platform/windows/input.cpp#L910-L922
[sunpen]: https://github.com/LizardByte/Sunshine/blob/65f14e1003f831e776c170621bd06d8292f65155/src/platform/windows/input.cpp#L1039-L1066
[cursor]: https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-cursorinfo
[split]: https://github.com/microsoft/microsoft-ui-xaml/blob/76e3bc4a30d40f2751eb0d5280a5694b170269b9/controls/dev/SplitButton/SplitButton.xaml#L227-L228
[action]: https://github.com/microsoft/microsoft-ui-xaml/blob/76e3bc4a30d40f2751eb0d5280a5694b170269b9/controls/dev/SplitButton/SplitButton.cpp#L288-L310
[peer]: https://github.com/microsoft/microsoft-ui-xaml/blob/76e3bc4a30d40f2751eb0d5280a5694b170269b9/controls/dev/SplitButton/SplitButtonAutomationPeer.cpp#L68-L89
[cuaclick]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/platform-windows/src/tools/click.rs#L205-L217
[flaexpand]: https://github.com/FlaUI/FlaUI/blob/fd7cc64ab01908a0ae4cc7d05e704caa34f98d16/src/FlaUI.Core/AutomationElements/ComboBox.cs#L182-L199
[appium]: https://github.com/appium/appium-windows-driver/blob/83193ee24bc20c7d819ad886ce4457c680cbc4dc/lib/commands/gestures.ts#L168-L231
[hitms]: https://learn.microsoft.com/en-us/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomation-elementfrompointbuildcache
[actionms]: https://learn.microsoft.com/en-us/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomationlegacyiaccessiblepattern-dodefaultaction
[pyraw]: https://github.com/pywinauto/pywinauto/blob/46b1b0ae8b6cc1a5cb066ada7f88e44677231a47/pywinauto/windows/uia_element_info.py#L206-L207
[obsdc]: https://github.com/obsproject/obs-studio/blob/1aa92f2402ef4ef79c867e412a57ddc2f344e276/plugins/win-capture/dc-capture.c#L153-L180
[obs]: https://github.com/obsproject/obs-studio/blob/1aa92f2402ef4ef79c867e412a57ddc2f344e276/libobs-winrt/winrt-capture.cpp#L346-L357
[bltms]: https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-bitblt
[cachems]: https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-cachingforclients
[findms]: https://learn.microsoft.com/en-us/windows/win32/api/uiautomationclient/nf-uiautomationclient-iuiautomationelement-findall
[match]: ../app/src-tauri/src/computer/live_click.rs
[agents]: https://github.com/openai/openai-agents-js/blob/9b9939f103ef280abd641f6bc4ec5dd886159d7b/packages/agents-realtime/src/realtimeSession.ts#L2278-L2338
[windowwalk]: https://github.com/microsoft/PowerToys/blob/c3a7533c59bdc377281c897cf27468d07b65cd02/src/modules/launcher/Plugins/Microsoft.Plugin.WindowWalker/Components/Window.cs#L214-L236
[play]: https://github.com/microsoft/playwright/blob/854ed017757ddb4c8f064fbc8360e1f6e2c8921e/packages/playwright-core/src/server/chromium/crInput.ts#L99-L153
[switch]: ../app/src-tauri/src/computer/live_window.rs
[adapter]: ../app/src-tauri/src/computer/live_adapter.rs
[wpf]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-e2e/tests/harness_wpf_test.rs#L2043-L2068
[winuitest]: https://github.com/trycua/cua/blob/fb3fb6b9a05ac64c9a3775e226814aab2718a0c9/libs/cua-driver/rust/crates/cua-driver-e2e/tests/harness_winui3_test.rs#L575-L618
