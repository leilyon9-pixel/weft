# PiNode 架构重构清单与自举原型执行计划

> **文档用途**：作为 PiNode 向「可视化 Graph Engine / Loop Engine」全面重构的唯一执行蓝图，供开发 Agent（如 GPT）按里程碑逐阶段实施与验收。

---

## 一、核心目标与已敲定硬约束

### 1.1 产品愿景
打造一个本地原生 **可视化 Graph Engine / Loop Engine**，用以替代 Claude Code / ChatGPT 等对话式开发工具：
- **无图可对话建图**：打开空白项目，直接通过对话搭建并预览 Graph；
- **有图可点击直聊**：画布上点击任意节点即可直接多轮对话（追问、引导重跑、修改节点定义）；
- **节点即 Loop Agent**：每个 Graph 节点内部都是一个实时可观测、可干预的 Loop Agent；
- **第一阶段目标（自举原型）**：快速拉齐一个可用桌面原型，在原型界面内完成 **Claude / GPT / Gemini** 登录，随后直接用这个原型继续开发 PiNode 自己。

### 1.2 已敲定的 5 条硬约束（实施期间不可偏离）

1. **保留既有 UI 视觉表现，重构底层架构与逻辑**
   - 完整保留当前打磨好的视觉风格、配色主题（`ONE_DARK` / `WARM_INK`）、内置字体、无边框自绘标题栏、圆角面板、画布缩放 LOD、聚焦路径高亮与非路径透明退让等视觉与交互手感。
   - UI 层内部与旧工程图（`Module`/`Task`/`Turn`、`project.rs`、`bootstrap.rs`）耦合的逻辑全部剥离重写。
2. **工作流默认落在目标工程内，走 Git 版本管理**
   - 通过对话新建和修改的工作流默认落盘在目标项目仓库内：`<repo>/workflows/<name>/`（含 `workflow.json` 与 `nodes/<id>.md`），随目标工程走 Git 提交与版本追踪。
   - 同时保留引用外部共享工作流目录的兼容能力。
3. **Claude / GPT / Gemini 全部做 OAuth 订阅登录适配（不依赖付费 API Key）**
   - 三家模型均走 OAuth 账号登录路线，**严禁要求用户购买按量 API Key**。
   - **防误扣费硬约束**：引擎启动模型进程时，主动清理/屏蔽按量计费环境变量（`ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`GEMINI_API_KEY`），确保绝不会意外回退到 API 计费；继续保留 Anthropic 额外用量响应头（`anthropic-ratelimit-unified-*`）熔断保护。
   - Gemini 若经本地探测确认 Pi 1.6.1 原生支持 Google OAuth，则三家统一经 Pi 管理；若 Pi 1.6.1 不支持，则通过独立的 `AuthAdapter` / `RuntimeAdapter` 为 Gemini 做好 Google OAuth 登录与调用适配（绝不退回仅支持 `GEMINI_API_KEY`）。
4. **节点内 Loop 默认轻装上阵，保留 `agent.worker` 为可选高级能力**
   - 保留现有 `agent.worker`（主管 + 工人 `dispatch`）引擎实现作为节点的可选高级配置。
   - 原型期默认每个节点以**单 Loop Agent** 运行，优先保证流式过程透明、节点直聊心智简单、Token 成本可控。
5. **CLI 与 GUI 共享业务内核，严守离线自动化验证**
   - 遵循 [AGENTS.md](../AGENTS.md)：核心能力优先下沉为共享业务方法，同时暴露 `pinode-cli --json` 命令，用离线假模型集成测试验证，避免依赖模拟鼠标验证功能。
   - 每个里程碑完成后必须执行 `./build.ps1` 确保编译与全部离线测试通过。

---

## 二、现状差距审视

当前仓库（`graph-engine` 分支）处于**“CLI 新工作流引擎完成卡 1~4 + GUI 100% 绑定旧工程图”**的双轨过渡态：

| 维度 | 现状 | 距自举原型的核心缺口 |
|---|---|---|
| **原生桌面视觉壳** | 已打磨成型（`src/ui/` ~4,000 行 egui，主题/字体/无边框/LOD 画布完备） | 业务逻辑全量耦合即将删除的 `project.rs` / `bootstrap.rs` |
| **Graph 调度核心** | 已打底（`src/flow/` ~2,600 行，DAG 校验、SQLite、worktree、`refs/pinode/` 快照、安全限权、自举跑通过 `pinode-dev`） | 缺**实时流式事件表与推送**、**工作流校验写回 API**、**从选中节点局部重跑** |
| **三大模型 OAuth 登录** | 新引擎透传 `pi auth check --provider`；GUI 顶栏仅硬编码旧 `auth.json` 的 OpenAI OAuth 检查 | 缺统一 `AuthService`；Claude 未进 UI；GPT 需统一检查并隔离 `OPENAI_API_KEY`；Gemini 未做 Google OAuth 探测与适配 |
| **点击任意节点直聊** | 未实现 | 缺 `messages` 持久化表、多轮节点对话执行模式、节点定义修改提案 diff 预览与一键写回 |
| **无图状态对话建图** | 未实现 | 缺项目级 Graph Architect 对话入口、实时拓扑预览与一键落盘 `<repo>/workflows/<name>/` |
| **节点 Loop 实时观测** | 未实现 | `runner::pi_turn()` 未转发流式增量事件，`steps.activity` 仅覆盖单个字符串 |

---

## 三、全仓库文件级整理清单

### 3.1 直接保留（禁止破坏既有视觉与底层安全基建）

| 文件路径 | 保留比例 | 说明与改动边界 |
|---|---:|---|
| [src/ui/chrome.rs](../src/ui/chrome.rs) | **100%** | DWM 圆角、无边框标题栏拖动、8 向边缘缩放、Windows 最小化/最大化/关闭按钮，零业务耦合，原样保留 |
| [src/ui/design.rs](../src/ui/design.rs) | **95%** | **完整保留** `Theme`（26 语义色）、`ONE_DARK`/`WARM_INK`、内嵌字体（Source Han Sans / JetBrains Mono / Maple Mono / Phosphor）、尺寸常量、以及 `button`/`row`/`tag`/`disclosure`/`code_block`/`prose_block`/`wire`/`port`/`draw_connections` 等全部控件。<br>**仅改 2 处**：`status_color`/`status_dot` 适配新状态（`通过`/`运行中`/`等待`/`不通过`/`中断`/`未运行`）；`kind_name` 改为 `Agent`/`Command`/`Human` |
| [src/files.rs](../src/files.rs) | **100%** | 跨平台安全路径校验（防 `..`、`.git`、Windows 保留设备名、符号链接/重解析点越界） |
| [src/flow/code.rs](../src/flow/code.rs) | **100%** | 独立 `GIT_INDEX_FILE` 的 `refs/pinode/` 无污染树快照、还原与 diff 生成 |
| [src/main.rs](../src/main.rs) | **95%** | 保留 `eframe::NativeOptions` 与无边框配置，仅删除旧 `project`/`runner` 导入 |
| `assets/fonts/*` | **100%** | 全部内嵌字体与开源许可文件 |

### 3.2 先抽离再删除（彻底清除旧工程图双轨代码）

> **编译前置动作**：删除 `src/project.rs` 前，必须先将其被 `flow`、`runner`、`view_control`、`ui` 依赖的 5 个基础函数抽离到新模块 **`src/sys.rs`**：
> - `command(program)`（含 Windows `CREATE_NO_WINDOW = 0x08000000`）
> - `git(dir, args)` 与 `git_output(cmd)`
> - `data_dir()`（`%LOCALAPPDATA%\PiNode`）
> - `create_worktree(repo, dir, base)`

#### A. 整文件删除清单
| 文件路径 | 旧职责 | 处理方式 |
|---|---|---|
| [src/bootstrap.rs](../src/bootstrap.rs) | 旧工程图建图与入库 | 删除 |
| [src/bootstrap/scan.rs](../src/bootstrap/scan.rs) | 旧文档/源码静态扫描器 | 删除 |
| [src/bootstrap/tests.rs](../src/bootstrap/tests.rs) | 旧扫描单测 | 删除 |
| [src/project.rs](../src/project.rs) | 旧 `Module/Task/Turn` 与 `.git/pinode-v1/graph.sqlite` | 抽离 5 个基础函数到 `src/sys.rs` 后删除 |
| [src/project/tests.rs](../src/project/tests.rs) | 旧工程图存储单测 | 删除 |
| [src/tests.rs](../src/tests.rs) | 旧分叉与 `Route::RustTests` 集成测试 | 删除（同步清理 `src/lib.rs` 模块声明） |
| [tests/cli.rs](../tests/cli.rs) | 旧工程图 CLI 集成测试 | 删除（后续按新 CLI 补齐；引擎测试保留在 `tests/flow.rs`） |
| `.claude/handoff/graph-engine.md` | 过时的卡 4 会话交接备忘 | 删除 |

#### B. 局部清理清单
| 文件路径 | 需删除的旧代码 | 必须保留的代码 |
|---|---|---|
| [src/runner.rs](../src/runner.rs) | `GPT_MODEL`、`Route` 枚举、`check_chatgpt_login`、`require_pi_chatgpt`、`login_command(Route)`、`login(Route)`、`login_console(Route)`、`pi()` 旧入口、`execute()`、`rust_tests()`、`Limit::hour()` | `packaged`、`Tree`（Windows 进程树强杀）、`bind_children`（Job Object）、`Limit`、`run_logged`、`Pipe`（双线程异步 RPC 通道）、`pi_turn`、`pi_profile` |
| [src/bin/pinode-cli.rs](../src/bin/pinode-cli.rs) | 14 条旧工程图命令（`open/init/graph/move/link/unlink/show/context/diff/module/task/adopt/run/test`）及其辅助函数 | 零依赖参数解析器、`Output` 统一 JSON 信封与退出码、`flow` 子命令转发；重构 `auth`、`view`/`focus`/`fit` |

### 3.3 保留视觉表现、重写业务逻辑（UI 层逐文件重构清单）

| 文件路径 | 必须保留的视觉与交互手感 | 重构后的新业务逻辑与数据绑定 |
|---|---|---|
| [src/ui/title_bar.rs](../src/ui/title_bar.rs) | 38px 顶部自绘栏、居中 `command_box` 胶囊、`settings_menu` + `theme_card` 主题与代码字体切换 | - `command_box` 切换「当前项目 / 当前工作流 / 当前运行」<br>- `connections_menu` 重写为 **Claude / GPT / Gemini 三大 OAuth 连接状态面板**（状态灯、账号/模式、一键登录、刷新） |
| [src/ui/welcome.rs](../src/ui/welcome.rs) | 圆角 well 容器、居中 260–580px 卡片、`t.input` 发送框、`tag` 快捷按钮、行内报错 | 打开本地 Git 项目目录（或最近项目）；若项目内无 `<repo>/workflows/`，直接引导进入**「对话建图」**首屏 |
| [src/ui/canvas.rs](../src/ui/canvas.rs) | **完整保留**：`pan`/`zoom`（`0.16..1.90`）、鼠标锚点缩放、`fit_to`/`reveal`/`focus`、选中路径高亮与非路径 `0.85` 透明退让、`zoom < 0.90` 概览卡 LOD、`graph_workspace` 圆角框与 `canvas_tools` 工具栏 | - 节点 ID 改为 `String`（`flow::Node.id`）<br>- `Layout` 重写为 **DAG 拓扑层级自动排布**（实线边由 `reads` 推导，虚线回边由 `on_fail` 绘制并标 `"已用 X/Y"`）<br>- 卡片展示类型图标（Agent/Command/Human）、状态灯、当前 Loop 活动摘要与模型标识<br>- **点击任意节点**立即在右侧打开该节点直连对话/观测面板 |
| [src/ui/sidebar.rs](../src/ui/sidebar.rs) | `SidePanel::left` 样式、`group_header` 折叠分组样式 | 三组导航：① **等我处理（Todo）**（带角标）；② **项目工作流列表**（扫描 `<repo>/workflows/*`，含「+ 对话新建工作流」）；③ **运行记录**（状态 + 耗时） |
| [src/ui/inspector.rs](../src/ui/inspector.rs) | 可拖拽宽度圆角 `SidePanel::right` 壳、带角标与高亮条的 `tabs()`、时间线 `entry()` 组件 | **选中节点时**三页签：<br>1. **对话（默认）**：与该节点直接多轮对话（问询、引导重跑、展示定义修改提案 diff、支持「应用到工作流 / 仅用于本次并重跑 / 忽略」）<br>2. **Loop 过程**：实时流式思维与工具调用时间线、stdout/stderr 日志、代码 diff 弹窗、单节点局部重跑按钮、人工审批表单（Human 节点）<br>3. **定义与产出**：查看/编辑 `nodes/<id>.md`、切换节点 Provider/模型（Claude/GPT/Gemini）、查看 `inputs`/`outputs`<br>**未选中节点或空白项目时**：展示**「对话建图（Graph Architect）」**面板 |
| [src/ui/composer.rs](../src/ui/composer.rs) | `t.input` 圆角多行输入框、顶栏上下文胶囊、底部左工具栏/右主按钮、`Ctrl+Enter` 发送、动态高度反馈 | 剥离旧 `Route`/`pinned_parent`，重构为通用输入 Dock 组件，复用于：① 右侧节点直聊与对话建图底部输入（含模型选择胶囊）；② 画布底部浮动「输入需求直接开跑」栏 |
| [src/ui.rs](../src/ui.rs) | 三栏装配、顶部 `error_notice` 条、底部 `status_bar`、独立 `detail` 等宽文本弹窗（看 diff/日志）、全局快捷键、设置读写（改用 `sys::data_dir`） | 重写 `App` 状态机：持有当前 `project / workflow / run_id / selected_node`、认证状态缓存、`data_version` 轻量轮询与实时事件读取，移除所有旧工程图字段与线程 |
| [src/view_control.rs](../src/view_control.rs) & [src/ui/view_control.rs](../src/ui/view_control.rs) | `fs2` 文件锁 + 原子 JSON IPC 机制 | 端点迁至全局 `%LOCALAPPDATA%\PiNode\view-control`；移除旧 `bootstrap::Module` 与数字 ID，改为字符串 `node_id`、`workflow`、`run_id`、`tab` |

### 3.4 核心引擎层增量重构清单（`src/flow/*` + `assets/pi-node.mjs`）

| 文件路径 | 保留部分 | 必须补齐的能力 |
|---|---|---|
| [src/flow/definition.rs](../src/flow/definition.rs) | `Workflow::load()` 全量校验、`reads` 推边、`order()` 拓扑排序、环检测、指纹源文本 | 1. 暴露可序列化 `WorkflowView`（含推导边、节点正文）供 GUI 渲染；<br>2. 新增 `Workflow::save(dir)`：先全量静态校验，通过后原子写回 `workflow.json` 与 `nodes/<id>.md`；<br>3. 支持节点级混编不同 Provider（Claude / GPT / Gemini） |
| [src/flow/store.rs](../src/flow/store.rs) | `runs/steps/outputs/inputs` 四表、`flow.lock` 单运行锁、`recover()` 崩溃恢复 | 1. 新增 **`step_events` 表**（`id, step, seq, kind, payload, created`）记录流式文本、思维摘要、工具起止与错误；<br>2. 新增 **`messages` 表**（`id, scope, project, workflow, run_id, node_id, role, content, proposal_json, created`）持久化「对话建图」与「节点直聊」；<br>3. 提供 `data_version()` 供 GUI 低开销检测变更 |
| [src/flow/agent.rs](../src/flow/agent.rs) & [assets/pi-node.mjs](../assets/pi-node.mjs) | 严格隔离参数、路径与命令白名单、Anthropic 额外用量熔断、`deliver` 交付、可选 `dispatch` | 1. 扩展 `runner::pi_turn()` 监听流式事件并写入 `step_events`；<br>2. 启动子进程前显式 `env_remove` 所有付费 API Key 变量（`ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`GEMINI_API_KEY`），严守 OAuth 路线；<br>3. 新增 **Chat Turn 模式**：加载 `messages` 历史、允许只读浏览项目代码，并通过结构化工具输出 `propose_node` / `propose_workflow` 提案 |
| [src/flow.rs](../src/flow.rs) & [src/bin/pinode-cli/flow.rs](../src/bin/pinode-cli/flow.rs) | `start/decide/resume/stop/check/list/show/todo` | 1. 新增 **`rerun(run, node)`**（复用上游 `outputs` 与 `refs/pinode/` 代码树快照，从指定节点向后重跑）及 `flow rerun` 命令；<br>2. 新增 `chat` / `apply` / `architect` 共享业务方法及对应 CLI 命令 |

---

## 四、目标原型架构图

```mermaid
flowchart TB
    subgraph UI["egui 原生桌面壳（保留既有视觉打磨）"]
        TB["TitleBar: 项目/图切换 + Claude/GPT/Gemini OAuth 状态灯"]
        SB["Sidebar: Todo / 项目工作流 / 运行记录"]
        CV["Canvas: DAG 拓扑排布 + 实/虚线边 + LOD + 实时状态灯"]
        IN["Inspector: 节点直聊 / 实时 Loop 时间线 / 定义与产出（无图时为对话建图）"]
    end

    subgraph CORE["共享业务内核（GUI 与 pinode-cli 共用）"]
        AUTH["AuthService: Claude / GPT / Gemini OAuth 状态检查与登录拉起"]
        ARCH["GraphArchitect: 无图对话建图 -> 预览 -> 落盘 repo/workflows"]
        NCHAT["NodeChat: 点击节点多轮对话 -> 追问/引导/提案 diff 应用"]
        ENG["FlowEngine: DAG 调度 + 局部重跑 + Worktree + refs/pinode 快照"]
    end

    subgraph RT["RuntimeAdapter 层（统一流式事件 + OAuth 隔离）"]
        PI["Pi RPC + pi-node.mjs（Claude / GPT / 原生支持时的 Gemini）"]
        GEM["Gemini OAuth Adapter（若 Pi 1.6.1 不支持 Google OAuth 时启用）"]
    end

    TB --> AUTH
    CV --> ENG
    IN --> ARCH
    IN --> NCHAT
    IN --> ENG
    SB --> ENG
    ARCH --> RT
    NCHAT --> RT
    ENG --> RT
    RT --> PI
    RT --> GEM
```

---

## 五、分阶段执行计划（Milestone 任务书）

### M0：抽离基建与清除旧工程图（清债务，保编译绿灯）
- **目标**：消灭新旧双轨代码，为新架构腾出干净工作面。
- **执行步骤**：
  1. 创建 `src/sys.rs`，从 `src/project.rs` 抽离 `command`、`git`、`git_output`、`data_dir`、`create_worktree`，替换全仓引用。
  2. 删除 3.2A 清单中的 8 个旧文件，更新 `src/lib.rs`。
  3. 清理 `src/runner.rs` 与 `src/bin/pinode-cli.rs` 中的旧 `Route` 与 14 条旧工程图命令。
  4. 将 `src/ui.rs` 临时收敛为可编译的最小三栏空壳（保留 `design.rs` / `chrome.rs` 及各 UI 文件的视觉控件代码）。
- **验收标准**：`./build.ps1` 编译通过；`tests/flow.rs` 全部通过；全仓无 `bootstrap` / `Module` / `Task` / `Turn` 残留。

### M1：Claude / GPT / Gemini 全 OAuth 认证层与 GUI 登录面板
- **目标**：在桌面原型中一键查看并完成三大模型的 OAuth 登录，彻底杜绝意外走付费 API Key。
- **执行步骤**：
  1. **本机实测探测（第一步必做）**：在当前环境运行 Pi 1.6.1 认证命令（如 `pi auth --help`、检查支持的 provider 列表与 Google OAuth 支持情况），核实：
     - Claude：`anthropic` OAuth（已确认可用）；
     - GPT：确认是 `openai` 还是 `openai-codex` 走 ChatGPT OAuth；
     - Gemini：确认 Pi 1.6.1 是否原生支持 Google OAuth（如 `google-gemini-cli`）。
  2. 新建 `src/auth.rs`：
     - 定义 `Provider { Claude, Gpt, Gemini }`、`AuthStatus { Ready(AccountSummary), NotLoggedIn, MissingRuntime, Error(String) }`；
     - 提供 `status_all()`、`check(provider)`、`launch_login(provider)`（Windows 下弹出独立终端完成交互式 OAuth 登录，完成后自动复检）；
     - **若 Pi 1.6.1 不支持 Gemini 的 Google OAuth**：在 `src/runtime/` 抽离 `RuntimeAdapter` trait，为 Gemini 实现独立的 Google OAuth 登录与执行适配（例如基于 Google OAuth / Gemini CLI OAuth 流程），保证三家体验一致且**零 API Key 依赖**；
     - 统一在所有执行入口移除 `ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`GEMINI_API_KEY` 环境变量。
  3. 新增 CLI 命令：`pinode-cli auth status --json`、`pinode-cli auth login <claude|gpt|gemini>`。
  4. 重构 `src/ui/title_bar.rs` 的 `connections_menu`：保留原有视觉样式，展示 Claude / GPT / Gemini 三行状态点、当前登录状态、一键「登录」与「刷新」按钮。
- **验收标准**：打开桌面程序，在顶栏连接菜单中分别完成 Claude、GPT、Gemini 的 OAuth 登录；重启后三者状态均持久化为已连接，且 `pinode-cli auth status --json` 返回一致结果。

### M2：引擎补强——流式事件、对话持久化、工作流写回与局部重跑
- **目标**：补齐可视化观测、节点直聊与空间化迭代所需的全部引擎能力。
- **执行步骤**：
  1. `src/flow/store.rs` 增量建表 `step_events`、`messages`，补充 `data_version()` 与事件/消息读写方法。
  2. `src/runner.rs`（`pi_turn`）与 `src/flow/agent.rs` 解析并落库流式输出（文本增量、思考摘要、工具调用起止与结果），实时写入 `step_events`。
  3. `src/flow/definition.rs` 新增 `WorkflowView` 序列化结构与校验后原子写回 `Workflow::save(dir)`。
  4. `src/flow.rs` 新增 `rerun(run, node)`（基于已有 `refs/pinode/` 代码树快照与上游 `outputs` 复用，从目标节点起向后重跑）及 `pinode-cli flow rerun` 命令。
  5. 在 `tests/flow.rs` 新增 3 组离线假模型测试：流式事件落库、工作流保存校验、局部重跑复用上游产出。
- **验收标准**：`./build.ps1` 全绿；CLI 能跑通 `flow rerun` 且 `flow show --events` 可输出完整的节点内 Loop 事件序列。

### M3：新工作流画布与三栏工作台上线（继承既有 UI 视觉）
- **目标**：桌面端全面切到 Graph Engine，实现“看得见整张图 + 看得见每个节点内部 Loop + 直接审批与局部重跑”。
- **执行步骤**：
  1. `src/ui/canvas.rs` 重写为基于 `WorkflowView` 的 DAG 拓扑分层排布（实线依赖边 + 虚线 `on_fail` 回边与次数标签），完整保留缩放 LOD、平滑聚焦、路径高亮退让与底部留白计算。
  2. `src/ui/sidebar.rs` 接入 Todo / `<repo>/workflows/*` 工作流列表 / 运行历史；`src/ui/welcome.rs` 接入项目打开与最近项目列表。
  3. `src/ui/inspector.rs` 实现「Loop 过程」页签（复用时间线 `entry()` 实时渲染 `step_events`、diff 弹窗、人工审批表单、从本节点重跑按钮）与「定义与产出」页签（查看/编辑 `nodes/<id>.md`、切换节点 Provider/模型）。
  4. `src/ui.rs` 以“拉起后台 `pinode-cli` + `data_version` 轻量轮询”驱动画布刷新（关闭窗口不中断运行）；同步更新 `src/view_control.rs` 为字符串节点 ID 协议。
- **验收标准**：打开 PiNode 仓库即可在画布上完整展示 `workflows/pinode-dev` 拓扑；点击发起运行后实时看到每个节点 Loop 的工具调用和状态灯变化；到达 `approve` 可直接点通过/打回；支持从任意已完成节点点击局部重跑。

### M4：点击节点直聊（Node Chat）+ 空白项目对话建图（Graph Architect）
- **目标**：实现核心范式跃迁——无图靠对话建图，有图点任意节点直接对话演化工具流。
- **执行步骤**：
  1. **Chat Turn 执行模式**：在 `src/flow/agent.rs`、`assets/pi-node.mjs`（以及必要时的 Gemini Adapter）新增对话模式：加载 `messages` 多轮历史、允许只读浏览仓库代码，提供结构化提案工具 `propose_node`（修改节点说明/模型/权限/连线）与 `propose_workflow`（生成完整工作流 JSON + 各节点 `.md`）。
  2. **点击任意节点直接对话**：
     - 画布选中节点时，右侧默认停在「对话」页签（复用 `src/ui/composer.rs` 输入框样式，支持选择对话模型 Claude/GPT/Gemini）。
     - 自动注入该节点定义、上游产出摘要、最近一次运行结果/失败日志。
     - 当模型产出 `propose_node` 提案时，展示改动 diff 及受影响下游节点，提供**「应用到工作流（写入 `<repo>/workflows/`）」/「仅应用到本次并重跑本节点」/「忽略」**按钮。
  3. **空白项目对话建图（Graph Architect）**：
     - 打开无 `<repo>/workflows/` 的项目（或点击侧栏「+ 对话新建工作流」）时进入建图对话面板。
     - 对话模型读取仓库顶层结构，与用户多轮对齐后通过 `propose_workflow` 输出完整图定义，**画布实时渲染预览拓扑**；用户确认后原子落盘至 `<repo>/workflows/<name>/`，可立即发起运行。
  4. 补充 `pinode-cli flow chat` / `architect` 命令与离线假模型集成测试。
- **验收标准**：
  - 打开一个不含工作流的临时 Git 仓库，通过对话生成一套 3 节点工作流，画布实时预览并落盘到 `<repo>/workflows/` 且可运行；
  - 在已有画布点击任意节点直接对话，修改提示词并将模型切换为另一家已登录 OAuth Provider，应用后从该节点局部重跑成功。

### M5：自举原型验收与文档收口
- **目标**：用这个原型正式接管 PiNode 自身的后续开发。
- **执行步骤**：
  1. 在原型界面中实际验证 Claude / GPT / Gemini 三个 OAuth 账号分别驱动节点运行。
  2. 在原型界面中打开 PiNode 本仓库，通过「节点对话微调 + 画布运行」完成一个真实小改动并生成 `pinode/run-*` 分支，审阅合并。
  3. 同步更新 [README.md](../README.md)、[docs/architecture.md](architecture.md) 与 [AGENTS.md](../AGENTS.md)，移除旧工程图残留说明，将分支整理合入 `main`。

---

## 六、给 GPT 的执行提示（开工模板）

实施时请遵循以下原则：
1. **严格按 M0 → M1 → M2 → M3 → M4 → M5 顺序推进**，每完成一个 Milestone 停下来运行 `./build.ps1` 并汇报改动与测试结果，确认通过后再进入下一个 Milestone。
2. **禁止破坏视觉资产**：重构 `src/ui/*` 时，保留 `src/ui/design.rs` 的全部主题、字体、间距、控件风格以及 `src/ui/chrome.rs` 的窗口装饰，不得替换为 egui 默认朴素样式。
3. **严守 OAuth 约束**：M1 第一步先在本机实测 Pi 1.6.1 对 Claude / GPT / Gemini 的 OAuth 支持情况并给出探测结论，再编写 `src/auth.rs` 与适配层，绝不要求用户配置付费 API Key。
4. **先写共享业务层 + CLI + 离线假模型测试，再接 GUI**，确保每个新能力都可自动回归验证。
