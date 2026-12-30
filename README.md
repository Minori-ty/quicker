# 快捷面板 · quicker-panel

纯 Rust + egui 实现的桌面快捷面板（Quicker 风格，UI 默认使用明亮浅色主题）：**长按鼠标右键**在光标处呼出 **4×4 方格面板**（按住标题或底部提示可拖动）；方格即动作——简单的「打开软件 / 文件 / 文件夹」在面板上点空白格「＋」选完即建，需要多个步骤的**组合动作**再交给 **DeepSeek** 用一句话生成；方格右键即可编辑 / 复制 / 删除；支持**开机自启动**；整份配置可导出 / 导入，方便换机。

```
┌─────────────────────────────────────────────────────┐
│ ⚡ 快捷面板  3 / 16                            ⚙ 管理 │
│ ┌────────┐ ┌────────┐ ┌────────┐ ┌────────┐         │
│ │  图标  │ │  图标  │ │  图标  │ │   ·    │ ← 空白格 │
│ │打开记事本│ │B站+知乎 │ │查本机IP │ │(悬停显＋)│         │
│ └────────┘ └────────┘ └────────┘ └────────┘         │
│ ┌────────┐ ┌────────┐ ┌────────┐ ┌────────┐         │
│ │   ·    │ │   ·    │ │   ·    │ │   ·    │         │
│ └────────┘ └────────┘ └────────┘ └────────┘         │
│        … 共 4 行 × 4 列，固定 16 格 …                │
│   左键运行 · 右键编辑/删除 · 拖动标题移动 · Esc 关闭   │
└─────────────────────────────────────────────────────┘
```

- 面板窗口与可见面板等大（不留透明边距），圆角、1px 边框与投影由系统窗口框架（Win11 DWM）直接绘制；固定 4×4 共 16 格，窗口尺寸恒定（410×508），增删动作不会跳动。
- 点击空白格的「＋」弹出**新建菜单**：`打开软件… / 打开文件… / 打开文件夹…`（系统对话框选完即创建单步动作，立刻出现在面板上）；分隔线下是 `AI 生成组合动作…`（进入 AI 页，用一句话生成多步骤组合动作）。不提供「手动新建空白动作」入口，也不再有插件管理页。
- 按住面板**标题区**或**底部提示区**即可拖动整个面板到任意位置。

## 功能一览

| 能力 | 说明 |
|------|------|
| 长按右键呼出 | 全局轮询鼠标，按住右键超过阈值（默认 380ms，设置页自绘滑杆 180~1500ms 可调，带填充进度条）即在光标处弹出面板 |
| 关闭规则 | 浮窗面板：**左键点在面板外立即关闭**（全局监听左键按下沿 + 窗口矩形判定，12ms 轮询；矩形在呼出瞬间按目标位置登记并在界面线程二次校验，避免窗口移动过渡帧里的旧位置把方格点击误判成「点在外面」），Esc 也关闭；不再用失焦自动隐藏（Windows 常拒绝后台进程抢焦点，那样会把刚弹出的面板自己藏掉）。**管理窗口不随点击外部关闭**，只由右上角 ✕、Esc（先关确认框）或「设置 → 退出」关闭 |
| 方格动作 | 固定 **4×4 网格共 16 格**；每格有矢量图标、强调色、名称；左键运行，**右键菜单：运行 / 编辑 / 复制一份 / 删除** |
| 空白格新建 | 不单独占「新建」方格：**空白格悬停浮现「＋」**，点击弹出新建菜单——打开软件 / 文件 / 文件夹直接创建；组合动作走 AI 或手动编辑器 |
| 简单动作直建 | 「打开软件」= `launch` 单步；「打开文件 / 文件夹」= `open` 单步；名称取文件名、图标与强调色自动分配，选完即落盘并提示「右键方格可编辑」。**「打开软件」自动使用目标软件自己的图标**：后台线程调用系统 PowerShell（.NET `System.Drawing`，零 `unsafe`）读取 32×32 图标像素，转成 RGBA 随 `icon_image` 字段存进配置（base64，导出/导入一并携带），面板方格、动作库列表与 AI 预览都优先显示它；提取失败或旧配置则回退内置矢量图标 |
| 面板拖动 | 按住标题区或底部提示区拖动整个面板（`ViewportCommand::StartDrag` 交给系统移动窗口），位置会被记住用于执行失败时回到原处 |
| 管理窗口拖动 | 按住左上品牌区（Logo / 标题）或页面标题区即可拖动管理窗口（同样走系统移动窗口） |
| 删除可撤销 | 删除后 Toast 带「撤销」，4.5 秒内可恢复 |
| 组合动作 | 一个动作 = 1~12 个有序步骤；每步可设「执行前延迟 ms」「失败仍继续」 |
| 动作插件（引擎层） | 内置 `launch` `open` `shell` `wait` `http` 五个执行插件；`plugins/` 目录下的外部清单仍在启动时自动加载并进入 AI 提示词目录（界面不再提供插件管理页） |
| AI 新建组合动作 | 仅组合动作上 AI：输入一句需求 → DeepSeek 返回 JSON → 按插件声明的参数归一化并严格校验 → 预览步骤 → 保存到面板 / 在编辑器微调 |
| 可视化编辑器 | 动作库：名称、18 个矢量图标、6 种强调色、**软件自带图标**（已有时显示预览与「改用矢量图标」，没有时为含「启动程序」步骤的动作提供「使用软件自带图标」一键提取）、步骤增删改排序、插件下拉、参数表单（路径带文件选择框）、实时校验提示 |
| 应用 Logo | `assets/icon.ico` 由 `build.rs` 调用 Windows SDK 的 `rc.exe`（winresource）编译进 exe 资源：资源管理器里的 exe 图标、任务栏 / Alt+Tab 窗口图标都显示绿色闪电 Logo；窗口图标与托盘图标使用 `assets/icon_64.rgba`、`assets/icon_32.rgba` |
| 系统托盘 | 通知区域常驻托盘图标（`tray-icon`）：**左键单击 → 显示面板**；**右键菜单：显示面板 / 打开管理窗口 / 退出快捷面板**。托盘让「程序正在后台运行」可见，也是不占任务栏时的退出入口之一 |
| 开机自启动 | 设置页「开机自动启动」开关（自绘开关控件），开启后写入 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `QuickerPanel` 值（带引号的 exe 绝对路径，当前用户、无需管理员权限）；换 exe 位置后重新打开一次开关即更新；命令行 `--autostart on\|off\|status` 可无界面操作 |
| 配置迁移 | 一键导出 / 导入 JSON（含动作、**软件自带图标**、图标配色、面板与模型设置）；**不包含 API Key 与外部插件清单** |
| 双主题 | **默认明亮的浅色主题**（白底卡片 + 深绿强调，文字对比度 ≥ 4.5:1），可切换深色（科技蓝灰 + 荧光绿）；全部颜色走设计令牌 |
| 健壮 | 配置损坏自动备份为 `config.broken-*.json` 并恢复默认；配置版本过高拒绝导入；清单损坏只警告不拖垮其他插件 |

## 快速开始

环境：Windows 10/11（使用系统 Segoe UI / 微软雅黑 / Consolas 字体与 schannel TLS）、Rust ≥ 1.95。

```bash
cargo run --release                      # 启动（首次启动会展示面板与使用提示）
cargo run -- --check                     # 打印配置目录 / 动作 / 密钥 / 开机自启动状态后退出
cargo run -- --autostart on|off|status   # 开启 / 关闭 / 查看开机自启动（写入当前用户启动项）
cargo run --example ai_generate -- "打开记事本并打开 B 站"   # 命令行试一下 DeepSeek 生成
cargo test                               # 全部测试
```

> 调试构建保留控制台窗口便于看日志；`release` 构建使用 `windows_subsystem = "windows"`，无控制台。
> 退出程序：管理窗口 → 设置 → 退出快捷面板。

## 使用说明

1. **呼出**：在任意界面按住鼠标右键约 0.4 秒，面板出现在光标附近（自动避开屏幕边缘）。按住标题或底部提示区可拖动面板；左键点在面板外面立即关闭，Esc 也可关闭（启动时不再弹出提示 Toast）。
2. **运行**：左键点方格；面板隐藏并执行，失败时面板会带着红色提示重新出现。
3. **编辑 / 删除**：右键点方格 → 「编辑」进入动作库编辑器；「删除」后可点 Toast 的「撤销」。
   - 页面副标题按右上角操作按钮的宽度自动截断，不会和按钮互相遮挡。
5. **新建简单动作（直接支持）**：点任意空白格浮现的「＋」→ 选择：
   - `打开软件…`：选 exe / bat / cmd / lnk，立即生成单步 `launch` 动作并出现在面板，后台约 1 秒后自动换上**软件自己的图标**（旧配置里已有的「打开软件」动作在启动时自动补全一次）；
   - `打开文件…` / `打开文件夹…`：立即生成单步 `open` 动作；
   - 生成后可右键→编辑修改名称、图标、配色或追加步骤；编辑器「图标」区可一键「使用软件自带图标 / 改用矢量图标」。
6. **新建组合动作（才用 AI）**：同一个「＋」菜单里选 `AI 生成组合动作…`（或「管理 → 新建组合动作」）：
   - 在「设置 → DeepSeek AI」填入 API Key（或设置环境变量 `DEEPSEEK_API_KEY`，优先级更高），选择模型；
   - 输入需求（或点示例胶囊），点「生成动作」；
   - 预览卡片里会展示生成思路与每一步的插件、参数、延迟；点「保存到面板」直接落盘，或「在编辑器中微调」（编辑器里仍可继续添删步骤）。
7. **管理窗口三个页面**
   - **动作库**：左侧列表 + 右侧编辑器（图标 / 颜色 / 步骤表单 / 保存 / 还原 / 删除），两栏空状态（图标 / 标题 / 换行说明）严格按同一中轴线对齐；管理窗口可按住品牌区或标题拖动，点击窗口外面不会关闭；
   - **新建组合动作**：输入、示例、加载 / 错误 / 结果状态；
   - **设置**：长按阈值（自绘滑杆：浅灰轨道 + 绿色已选进度 + 圆形手柄，点击/拖动调节）、主题、**开机自动启动开关**、DeepSeek Key / 模型 / Base URL、导出 / 导入配置、打开配置目录、退出。

## DeepSeek AI 生成是怎么做的

- 请求 `{base_url}/chat/completions`（OpenAI 兼容，默认 `https://api.deepseek.com`），`Authorization: Bearer <key>`，整体超时 90s，连接超时 10s，在后台线程发起，不阻塞 UI。
- **系统提示词**动态注入 [`PluginRegistry::prompt_catalog`](src/plugin/mod.rs)：每个插件的 id、名称、说明以及每个参数的键 / 类型 / 是否必填 / 示例，外加输出 JSON 结构、规则（只能用列出的插件与参数、路径写 Windows 绝对路径、常见程序优先 `start "" 程序名`、禁止破坏性命令）与一个示例；`deepseek-chat` 附带 `response_format: json_object`，`deepseek-reasoner` 不附带（该模型不支持）。
- 返回内容按「**宽容解析 + 严格校验**」处理：
  - 自动剥离 Markdown 代码块与前后闲话，括号配平提取第一个 JSON 对象；
  - 支持 `{"action": {...}}` 包装；未知图标 / 颜色回退默认；超长文本截断；`delay_ms` / `continue_on_error` 接受字符串形式；
  - 参数只保留插件声明过的键并按类型转换，然后调用插件自己的 `validate`；未知插件、缺必填参数、步骤数为 0 或超过 12 都会给出带步骤序号的中文原因；
  - 401 / 402 / 429 / 5xx 映射为可读中文提示。

## 插件体系（可插拔）

### 内置插件

| id | 名称 | 参数 | 行为 |
|----|------|------|------|
| `launch` | 启动程序 | `path` 必填、`args`、`working_dir` | 启动 exe / bat / cmd，不等待退出；默认工作目录设为程序所在目录（与双击启动一致）；`.lnk` / `.msc` 走系统外壳（`ShellExecute`）打开；程序要求管理员权限（错误 740）时自动退回外壳触发 UAC |
| `open` | 打开路径 / 网址 | `target` 必填 | `http(s)/ftp/mailto/ms-*` 交给默认程序；`www.` 自动补 `https://`；其余按路径检查存在后用系统默认程序打开 |
| `shell` | 执行命令 | `command` 必填、`cwd`、`detach` | Windows 下 `cmd /C` 并隐藏控制台窗口；等待时报告退出码与 stderr 首行 |
| `wait` | 等待 | `ms` 必填（≤60000） | 可被取消打断的睡眠 |
| `http` | HTTP 请求 | `url` 必填、`method`、`body` | GET / POST / PUT / DELETE，JSON 体自动按 `application/json` 发送，20s 超时 |

### 外部插件（启动时自动加载）

界面不提供插件管理页；把 `<id>.json` 清单放进 `<配置目录>/plugins/` 后重启程序即自动加载：

```json
{
  "id": "notify",
  "name": "系统通知",
  "description": "弹出一条系统通知",
  "command": "C:/tools/notify.exe",
  "args": ["--json"],
  "params": [
    { "key": "title", "label": "标题", "kind": "text", "required": true },
    { "key": "silent", "label": "静默", "kind": "bool" }
  ]
}
```

- 重启程序后生效（`--check` 会列出已加载插件与警告）；`id` 只能小写字母 / 数字 / `_` / `-`（1~32 位）；`kind` 支持 `text / path / url / number / bool`。
- 执行协议：主程序启动 `command args...`（隐藏控制台），把 `{"plugin":"<id>","params":{…}}` 写入子进程 **stdin** 后关闭；退出码 0 视为成功（**stdout 首个非空行**作为成功提示），非 0 视为失败（**stderr 最后一个非空行**作为错误信息）。
- 清单损坏、id 与内置插件冲突等情况只记警告（日志与 `--check` 可见），不影响其他插件。
- 外部插件同样进入 AI 提示词目录，可以直接被自然语言生成引用。

### 想写编译进主程序的插件

实现 `quicker_panel::plugin::ActionPlugin`（`id / name / description / params / execute`，`validate` 默认按 `params` 声明校验），在 `builtin_plugins()` 里注册即可；编辑器表单、AI 提示词、执行引擎会自动适配。

## 配置与迁移

配置根目录默认 `%APPDATA%\QuickerPanel\config`（设置环境变量 `QUICKER_PANEL_HOME` 可切到任意目录做便携模式）：

```
<root>/
  config.json      主配置：version + settings + actions（可导出）
  secrets.json     DeepSeek API Key（不参与导出）
  plugins/*.json   外部插件清单（按主机路径配置，不参与导出）
```

- **导出配置…**：写出与 `config.json` 同构的 JSON（动作、软件图标 `icon_image`、图标配色、长按阈值、主题、模型 / Base URL）。软件图标是 32×32 RGBA 的 base64（约 5.5KB / 个），纯文本可随配置迁移；损坏的 `icon_image` 会在加载 / 导入时被丢弃并回退矢量图标。
- **导入配置…**：解析 → 版本检查 → 结构校验（动作数不超 16 格、id 唯一、名称 / 步骤 / 参数合法）→ 弹窗确认覆盖 → 应用并落盘。旧配置里遗留的 `columns` 字段加载时自动忽略。
- 换机流程：旧机导出 → 新机导入 → 在「设置」重填 API Key → 把外部插件清单与依赖程序放到新机对应位置。导入不会带入 API Key。
- 落盘采用「先写 `.json.tmp` 再改名」的原子写入；`config.json` 损坏或版本过高会被改名为 `config.broken-<时间戳>.json` 备份并恢复默认配置，同时给出提示。

## 架构

```
src/
  main.rs            薄入口：参数（--check / --autostart / --help / --version）、日志、窗口图标、拉起 eframe 窗口
  ../build.rs        构建脚本：定位 Windows SDK rc.exe 并把 assets/icon.ico 编译进 exe 资源
  autostart.rs       开机自启动：基于 winreg 读写 HKCU\...\Run 的 QuickerPanel 值
  lib.rs             模块导出与版本号
  error.rs           ConfigError / PluginError / AiError / IconError / AutostartError（thiserror）
  model.rs           Config / Settings / Action / Step / IconImage / IconId / Accent / 校验与规范化
  config.rs          ConfigStore：加载（损坏自愈）、原子保存、secrets、导出/导入
  icon.rs            从 exe / lnk 提取软件自带图标（PowerShell + System.Drawing → RGBA → IconImage）
  net.rs             统一 HTTP Agent（系统 TLS / schannel，超时策略）
  plugin/
    mod.rs           ActionPlugin trait、ParamSpec、参数校验/归一化、PluginRegistry、AI 提示词目录
    builtin.rs       launch / open / shell / wait / http
    external.rs      外部清单插件加载、校验与 stdin/stdout 执行协议
  executor.rs        顺序执行引擎：delay、continue_on_error、协作式取消、步骤报告
  ai.rs              DeepSeek 客户端、提示词、JSON 提取、草稿解析与校验
  hotkey.rs          HoldDetector 状态机 + device_query 轮询线程（InputWatcher）
  app/
    mod.rs           状态机（Hidden/Panel/Manager）、事件循环、窗口命令、后台任务
    theme.rs         设计令牌（深/浅双主题）、字体加载、egui 全局样式
    icons.rs         矢量图标（0..1 归一化坐标图元）+ 动作位图图标的纹理缓存与绘制
    widgets.rs       自绘按钮/胶囊/徽标/输入框/横幅/菜单项/加载动画/Toast
    panel.rs         浮窗面板（4×4 方格、悬停＋的空白格、新建菜单、右键菜单、拖动）
    manager.rs       管理窗口（侧栏 + 动作库 / 新建组合动作 / 设置 + 导入确认框）
    tray.rs          系统托盘图标与菜单（显示面板 / 打开管理窗口 / 退出，左键单击显示面板）
assets/icon.ico / icon_256.png / icon_64.rgba / icon_32.rgba   应用 Logo（多尺寸 ICO + 窗口/托盘用原始 RGBA）
examples/ai_generate.rs   命令行试用 AI 生成
tests/integration.rs      端到端集成测试
```

**线程模型**

| 线程 | 职责 |
|------|------|
| 主线程（winit 事件循环） | eframe `logic()` 收事件发窗口命令；`ui()` 渲染，不阻塞 |
| `quicker-input-watcher` | 每 12ms 轮询全局鼠标，喂给 `HoldDetector`；达成阈值时发 `HotkeyShow{物理坐标}` 并 `request_repaint()` |
| `quicker-ai` | 调 DeepSeek → `AiDone{seq, result}`（带序号丢弃过期结果） |
| `quicker-exec` | 执行动作步骤 → `ExecDone{report}`；失败时把面板带回前台并弹错误 Toast |
| `quicker-icon` | 新建「打开软件」动作后提取目标程序图标 → `IconExtracted{action_id, result}` 回填并落盘（不阻塞 UI） |

**单窗口复用**：窗口以「无边框 + 置顶 + 不占任务栏 + 不可拖拽缩放」创建并初始隐藏，**窗口尺寸始终等于当前界面尺寸**（不再预留 16px 透明阴影边距，避免 Windows 透明窗口出现一圈「玻璃」与双层边框）；`ViewportCommand::{InnerSize, OuterPosition, Visible, Focus}` 在面板 / 管理窗口之间切换尺寸与位置；隐藏时 eframe 只调用 `logic()` 不渲染，收到后台事件时被 `request_repaint()` 唤醒。

**长按右键检测**：`hotkey::HoldDetector` 是纯状态机（`update(pressed, now_ms) -> bool`，每次按住最多触发一次）；`InputWatcher` 用 `device_query` 每 12ms 采样一次（无系统钩子、无 `unsafe`）。窗口可见时 `set_suppressed(true)` 暂停检测，避免在面板上右键长按再次触发。同一线程还检测**左键按下沿**：呼出面板时先按目标位置登记物理像素矩形（`enter_panel` → `set_outside_close`），之后每帧按实际窗口位置同步（跳过显示后 250ms 的移动过渡帧）；左键在范围外按下发出携带坐标的 `WatcherEvent::OutsideLeftClick{x,y}`，界面线程再与当前面板矩形二次比对，确认在外才关闭，管理窗口与系统文件对话框打开时不登记 / 忽略该事件。

## 测试与质量门禁

- 单元测试 106 项：配置自愈 / 原子保存 / 导出不含密钥、导入各类错误、参数校验与归一化、插件清单校验、外部插件真实进程执行、执行引擎顺序 / 中止 / 失败继续 / 取消 / 延迟、AI 提示词与请求体、JSON 提取、草稿解析与各类校验失败、DeepSeek 错误映射、长按状态机、窗口外点击判定与物理矩形换算、4×4 面板几何与弹窗夹取、简单动作构造（名称截断 / 强调色轮换）、表单校验、管理窗口状态、**空状态文本块居中的形状级断言、单行输入框文字垂直居中的几何断言（100% / 150% DPI）、自绘滑杆的点击 / 步进换算、自绘开关的点击切换、软件图标解析（十六进制 / BGRA 行跨度 / 真实 exe 提取）/ 校验 / 配置往返 / 纹理缓存失效、自启动命令构建 / 路径比对（引号、空白、大小写）、三个管理页面的离屏渲染 + 三角化冒烟测试（深/浅主题、各状态，含带软件图标的动作）**。
- 集成测试 6 项：AI 回复 → 草稿 → 保存 → 导出 → 另一主机导入全链路、外部插件清单 → AI 解析 → 真实执行、损坏清单容错、失败快速路径、篡改 / 未来版本 / 重复 id 拒绝、损坏配置自愈后再次保存。
- 文档测试 12 项：模型（含 `IconImage`）、插件参数校验、执行引擎、热键状态机等公开 API 的 `# Examples`。
- 红线：生产代码零 `unwrap/expect/panic/unsafe`、零 `let _ =` 丢弃；`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 全绿。

## 已知边界

- 轮询方案无法拦截右键松开事件：面板在触发瞬间出现在光标下方并抢占焦点，绝大多数情况下松开落在面板上；极少数强制捕获鼠标的程序可能仍会弹出自己的右键菜单。要彻底拦截需要 Win32 低级鼠标钩子（会引入 `unsafe` FFI），本实现有意规避。
- 进程后台待命时通过长按右键或托盘图标呼出；退出入口在托盘菜单或「设置 → 退出」。
- 软件图标由 Windows 自带的 PowerShell 调用 .NET `System.Drawing.Icon.ExtractAssociatedIcon` 提取，通常是 32×32；对需要管理员权限 / 特殊外壳解析的程序可能只能得到通用图标，此时可在编辑器改用内置矢量图标。
- 中文字体读取 Windows 自带的微软雅黑 / 等线 / 黑体；缺失时设置页会提示且中文可能显示为方框。
- 外部插件为同步执行，适合 10 秒内返回的短任务；需要长驻的程序请用 `launch` / `shell detach`。
