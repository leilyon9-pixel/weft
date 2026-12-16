# Graph Engine 第一版方案

状态：待放行（2026-12-16）。放行前不写代码。

## 结论

- **做什么**：一条工作流是一个文本目录，一次运行是“工作流 + 需求 + 产品仓库”。引擎按图执行，进度和等你处理的事在画布和命令行里都能查到。
- **怎么做**：新建 `src/flow/` 模块。复用现有的进程管理、Claude 调用、Git 工作副本、画布绘制和桌面控制通道，替换掉 `src/cycle.rs` 里写死的循环。
- **先后**：分 6 张卡。第 1 张做完能用命令行跑通“agent → 命令”，第 3 张做完就能用它开发 PiNode，第 5、6 张补上画布和节点对话。
- **开工前提**：运行从 Git 提交开出工作副本，而当前大量改动还没提交，副本里会缺这些代码。需要先把现状提交一次。
- **要你们定的事**：见第 8 节，最要紧的是旧工程图（模块/任务/轮次）删不删。

### 用到的词

| 词 | 意思 |
|---|---|
| 工作流 | 一个目录，写明有哪些节点、怎么交接。不含任何具体产品的信息 |
| 节点 | 流程中的一步，分三种：调 agent、跑命令、等人确认 |
| 产出 | 节点交出的有名字的东西，如 `plan.plan` 是 `plan` 节点交出的方案 |
| 边 | 下游读了上游的哪个产出。读取关系就是边，不另写一份连线 |
| 回边 | 节点不通过时回到哪个节点、最多几次 |
| 运行 | 用某条工作流为某个产品做一件事的一次完整过程 |
| 步 | 一次运行里某个节点执行一次。同一节点被打回重做就有多步 |

## 1. 调研结论

### 现状

PiNode 现在有两套互不相通的执行方式，都不能表达一条可复用的流程：

- **版本计划**（`src/cycle.rs`）：步骤写死为“跑指定测试 → 失败建 Issue → Pi 或补丁修改 → 再测”。提示词拼在代码里，所有版本和历史存成数据库里的一整段 JSON。修改直接落在当前工作目录。桌面入口是 `src/ui/releases.rs`，命令行入口是 `loop`。
- **工程图轮次**（`src/project.rs`）：模块 → 任务 → 轮次的树。每轮开一个独立工作副本调一次模型，上下文由祖先的历史回复拼成。这正是新方向要避免的“靠历史对话传递信息”。

调用关系：桌面 `ui.rs` 和命令行 `pinode-cli.rs` 各自写了一遍“建工作副本 → 调执行器 → 存快照 → 写事件”，共同依赖 `runner.rs`（启动外部程序）和 `project.rs`（数据库与 Git）。`bootstrap/` 扫描代码，为工程图生成模块节点。

### 实测到的四个事实

在临时目录用 PiNode 自带的 Claude Code 2.1.332 测得，它们决定了执行器怎么写：

1. 现在的调用方式会读到用户的全局 `CLAUDE.md`。`--setting-sources project` **仍会读到**，`--safe-mode` 读不到，登录照常可用。因此节点统一用 `--safe-mode`。它同时关掉项目自己的规则文件，节点要读什么必须写进定义。
2. 现在的调用方式（自动接受编辑）在无人值守时**不能跑命令**，`git init` 被直接拒绝；加入白名单后可以。因此节点要声明允许的命令。被拒的命令会出现在返回结果里，可以提示用户补哪一条。
3. `--json-schema` 能让 agent 按字段交出结果，在现用的流式输出下也有效。因此 agent 的产出走结构化返回，只读节点不需要写文件权限。
4. 本机 Claude Code 已登录，**Pi 未登录**，而现有默认执行器是 Pi。第一版默认改用 Claude Code。

### 直接复用

| 现有代码 | 用途 |
|---|---|
| `runner.rs` 的 `Pipe` | 启动外部程序、逐行读输出、取消时结束整棵进程树 |
| `runner.rs` 的 `claude_command`、`require_claude`、`login` | 找到客户端、检查登录、发起登录 |
| `project.rs` 的 `command`、`git`、`data_dir`、`create_worktree` | 无窗口启动程序、调 Git、数据目录、独立工作副本 |
| `files.rs` 的 `target` | 校验定义里的文件路径没有越出产品目录 |
| `canvas.rs` 的平移、缩放、适配、聚焦、卡片绘制 | 画布骨架 |
| `ui/design.rs`、`title_bar.rs`、`chrome.rs` | 主题和控件 |
| `view_control.rs` 的命令通道 | 命令行操作已打开的窗口 |
| 命令行的参数解析、`--json` 输出和退出码约定 | 新命令沿用 |

### 要改

| 现有代码 | 改什么 |
|---|---|
| `runner.rs` 的 `claude()` | 加安全模式、模型、强度、工具白名单、结构化产出，读出被拒的命令 |
| `runner.rs` 的 `Pipe` | 超时由节点指定（现写死 1 小时）；完整日志写文件。现在 stderr 超 4000 字节、测试输出超 64000 字节就清空，编译错误可能丢失 |
| `project.rs` 的 `snapshot` | 现在每次快照都产生提交。改为只存文件树，不污染要交付的提交历史 |
| `canvas.rs` | 数据从“模块/任务/轮次”换成“节点/边/回边/状态”，位置由依赖关系自动排 |
| `inspector.rs` | 页签换成“定义、对话、运行记录” |
| `ui.rs` | 去掉桌面自己的执行线程，改为启动命令行进程并读数据库 |
| `view_control.rs` | 节点编号由数字改为名字，去掉 Issue 看板字段 |

### 新方向下不再需要（转清理子对话）

**甲、可先行清理，不影响本方案的卡**

| 内容 | 理由 |
|---|---|
| `runner.rs` 的 `Codex`、`CodexAcp` 两个执行器，`acp.rs` 中对应分支，`src/tests.rs` 两个联调测试 | 已不能在界面选择 |
| `src/files.rs` 的 `spec`、`run` 及其测试 | 只供 Codex 使用。同文件的 `target`（路径校验）要保留，见上文“直接复用” |
| `runner/external.rs`、`runner/external/`、`runner/pi_tool.rs`、`ui/tool_settings.rs`、`ui/tool_settings/`、`assets/pi-configured-tool.mjs`，命令 `web`、`mcp`、`blender` | 网页、MCP、Blender 组件第一版不做，以后应按“节点”重新设计 |
| `runtime/`、`src/runtime.rs`、`build.ps1` 的 `-Runtime`/`-Watch` 和 DLL 发布、`libloading` 依赖 | 热更新只管画布间距和演示工程初始化 |
| `Discuss/` | 旧方向的讨论稿和临时网页。其中“验收方不读编码过程”“结论落成文档、不靠 agent 记忆”两条已吸收进本方案 |

**乙、必须由本方案的卡删除，清理子对话不要动**

| 内容 | 由谁删 |
|---|---|
| `src/cycle.rs`、`src/cycle/`、`ui/releases.rs`、`release_plan` 表、命令 `loop`、`board`、Issue 看板及 `IssueBoards` | 卡 3 |
| 工程图：`src/bootstrap.rs`、`src/bootstrap/`、模块/任务/轮次相关的表和代码、`ui/composer.rs` 的派生逻辑、演示工程、命令 `open`、`init`、`graph`、`module`、`task`、`move`、`link`、`unlink`、`adopt`、`context`、`diff`、`run`、`test`、`show` | 卡 5，待决定点 1 |

**丙、保留待定**：Pi、Gemini、Antigravity 三个执行器，见决定点 4。

## 2. 外部参考

- **ComfyUI**：工作流是一个 JSON，节点与连线分列，连线写明两端的节点、槽位和类型，坐标也混在里面。再次执行时只跑“结果可能与上次不同”的节点，默认按输入是否变化判断。[格式](https://docs.comfy.org/specs/workflow_json) · [执行规则](https://docs.comfy.org/custom-nodes/backend/server_overview)
  **借鉴**：用输入是否变化判断下游过期。坐标不进定义，避免拖动卡片变成改流程。
- **n8n**：节点间统一传递对象数组。“Execute step”运行选中节点及取得输入所需的上游。可以固定某节点的输出供开发时反复使用，正式运行不用固定数据。[执行方式](https://docs.n8n.io/build/understand-workflows/understand-executions/types-of-executions) · [固定数据](https://docs.n8n.io/build/work-with-data/pin-and-mock-data) · [数据结构](https://docs.n8n.io/data/data-structure/)
  **借鉴**：试跑直接取某次运行的真实产出作输入，且试跑结果不进正式运行。
- **Dify**：后面的节点按名字引用前面节点的产出。单独运行过的节点，产出会缓存下来，可修改后再跑下一个，上游不用重跑；每个节点都能看到上次的输入、输出、耗时和错误。导出文件不含日志，密钥默认不导出。[单节点运行](https://docs.dify.ai/en/cloud/use-dify/debug/step-run) · [核心概念](https://docs.dify.ai/en/use-dify/getting-started/key-concepts) · [导出](https://docs.dify.ai/en/cloud/use-dify/workspace/app-management)
  **借鉴**：具名引用、每个节点的“上次运行”、定义与运行数据分离。
- **LangGraph**：图用代码定义，节点读写一份共享状态。可从历史检查点重放或分叉，检查点之前的节点不再执行，之后的会真实重跑，包括模型调用；分叉时原历史保留。[重放与分叉](https://docs.langchain.com/oss/python/langgraph/use-time-travel) · [图接口](https://docs.langchain.com/oss/python/langgraph/graph-api)
  **借鉴**：重跑只追加记录，不改历史。不采用共享状态，因为看不出谁依赖谁。

## 3. 工作流文件格式

```text
workflows/pinode-dev/
  workflow.json        节点、交接、回边、前置条件
  nodes/plan.md        每个节点一份说明，文件名就是节点名
  nodes/approve.md
  ...
```

拷贝整个目录就得到一条新工作流。图结构用 JSON，因为项目已有解析库，程序也要改写它；长文字放 Markdown，便于阅读和比较差异。

### 规则

- **边从 `reads` 得出**，不另写连线，两处就不会互相矛盾。去掉回边后不能成环。
- **内置产出**：`run.requirement` 是本次需求；`writes: true` 的节点自带 `changes`（相对起点的代码差异）；命令节点自带 `log`；人工节点自带 `comment`。
- **通过条件**：命令看退出码；agent 看产出是否齐全，以及可选的 `pass` 字段；人工看选择。`writes` 不为 `true` 的节点如果改动了产品文件，引擎直接判不通过。
- **不通过**：按 `on_fail` 回到指定节点，并带上 `send` 列出的产出作反馈。次数用完或没写 `on_fail`，就停下等人。
- **中断不算不通过**：断网、登录失效、超时会停下等人，不消耗回边次数。
- **回边保留现有代码继续修**；用户主动“从某节点重跑”则把代码还原到该节点开始之前。

### 完整示例：PiNode 自身开发

`workflow.json`：

```json
{
  "format": 1,
  "name": "PiNode 开发",
  "agent": { "executor": "claude", "model": "claude-opus-5-5", "effort": "medium" },
  "env": { "CARGO_TARGET_DIR": "{cache}/target" },
  "requires": [
    {
      "name": "Git 提交身份",
      "run": ["git", "config", "user.email"],
      "fix": "运行 git config 设置 user.name 和 user.email"
    },
    {
      "name": "Rust 工具链",
      "run": ["powershell", "-NoProfile", "-Command", "if (!(Test-Path ~/.cargo/bin/cargo.exe)) { exit 1 }"],
      "fix": "安装 Rust 的 Windows 工具链"
    }
  ],
  "nodes": [
    {
      "id": "plan",
      "title": "方案",
      "kind": "agent",
      "reads": ["run.requirement"],
      "files": ["AGENTS.md", "docs/architecture.md"],
      "tools": ["Read", "Grep", "Glob"],
      "gives": { "plan": "方案正文，含调研结论、改动范围和验收标准" }
    },
    {
      "id": "approve",
      "title": "确认方案",
      "kind": "human",
      "reads": ["run.requirement", "plan.plan"],
      "on_fail": { "goto": "plan", "max": 5, "send": ["plan.plan", "approve.comment"] }
    },
    {
      "id": "implement",
      "title": "实现",
      "kind": "agent",
      "reads": ["run.requirement", "plan.plan", "approve.comment"],
      "files": ["AGENTS.md", "docs/architecture.md"],
      "writes": true,
      "tools": ["Read", "Grep", "Glob", "Edit", "Write", "Bash"],
      "allow": ["Bash(powershell -NoProfile -ExecutionPolicy Bypass -File build.ps1 *)", "Bash(git status *)", "Bash(git diff *)"],
      "timeout_minutes": 90,
      "gives": {
        "summary": "改了什么、没做什么",
        "commit_message": "提交说明，第一行不超过 50 字"
      }
    },
    {
      "id": "check",
      "title": "构建和测试",
      "kind": "command",
      "reads": ["implement.changes"],
      "run": [
        ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "build.ps1"],
        ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "build.ps1", "-Test"]
      ],
      "on_fail": { "goto": "implement", "max": 3, "send": ["check.log"] }
    },
    {
      "id": "review",
      "title": "验收",
      "kind": "agent",
      "reads": ["run.requirement", "plan.plan", "implement.changes", "check.log"],
      "files": ["AGENTS.md"],
      "tools": ["Read", "Grep", "Glob"],
      "gives": {
        "verdict": { "choices": ["pass", "fail"], "about": "是否通过" },
        "report": "问题、依据、验了什么、没验到什么"
      },
      "pass": { "verdict": "pass" },
      "on_fail": { "goto": "implement", "max": 2, "send": ["review.report"] }
    },
    {
      "id": "commit",
      "title": "提交",
      "kind": "command",
      "reads": ["implement.changes", "implement.commit_message", "review.report"],
      "run": [
        ["git", "add", "-A"],
        ["git", "commit", "-F", "{implement.commit_message}"]
      ]
    }
  ]
}
```

本机 PowerShell 默认禁止运行脚本文件，所以构建命令带 `-ExecutionPolicy Bypass`，只对这一个进程生效。

`{cache}` 是引擎为“工作流 + 产品”保留的缓存目录，多次运行共用，避免每次从头编译。它与主仓库的 `target` 分开，否则会去覆盖正在运行引擎的 `pinode-cli.exe`。`{节点.产出}` 在命令里替换成该产出的文件路径。命令按参数数组执行，不拼接成一行。

`nodes/plan.md`：

```markdown
为这次需求写实施方案。先读懂相关代码和调用关系，再写方案。

方案包含：
- 调研结论：现有实现在哪、能复用什么。不确定的写明，不要猜。
- 改动范围：改哪些文件，每处做什么；替换旧实现时写明删什么。
- 验收标准：逐条可检查，能写成自动测试的指明测试放在哪。
- 需要用户决定的事。没有就写“无”。

收到打回意见时，逐条回应并给出完整的新方案，不要只写差异。
```

`nodes/approve.md`：

```markdown
看方案的范围、验收标准和需要你决定的事。
通过时可以写补充要求，实现节点会读到。打回时写明要改什么。
```

`nodes/implement.md`：

```markdown
按已确认的方案修改当前目录的代码，并为验收标准补上自动测试。

- 只改方案范围内的内容；同一件事只保留一处实现，改实现时直接替换旧的。
- 不留调试代码、注释掉的旧代码和未使用的内容。
- 不提交、不推送、不启动桌面程序。
- 收到构建日志或验收报告时，在现有改动上修正；不得删除或放宽测试来通过。
- 方案行不通时停止修改，在 summary 里写明原因。
```

`nodes/check.md`：

```markdown
完整构建，再跑全部离线测试。两条命令都成功才通过。
```

`nodes/review.md`：

```markdown
独立验收。你看不到实现者的说明，只依据需求、方案、代码差异和测试日志判断。

- 逐条核对验收标准，每条给出代码位置或测试名作依据。
- 检查是否超出范围、重复实现、留下旧代码，是否削弱了原有测试。
- 只有违反需求、方案或 AGENTS.md 的问题才判 fail。其他建议写进报告，不影响结论。
- 不得新增方案之外的验收要求。
```

`nodes/commit.md`：

```markdown
把验收通过的改动提交到本次运行的分支。不推送，不合并。
```

### 节点实际收到什么

节点说明、`reads` 的产出、`files` 列出的产品文件、回边带来的反馈、要交出的字段。**没有对话历史，也没有全局规则。** 太长的产出只放结尾部分和文件路径。完整输入会存档，可以查看。

## 4. 数据模型和命令行

### 存在哪

| 内容 | 位置 |
|---|---|
| 工作流定义 | 任意目录；PiNode 自己的放仓库 `workflows/pinode-dev/`，随 Git 管理 |
| 运行状态 | `%LOCALAPPDATA%\PiNode\flow.sqlite`，**所有产品共用一个库**，“等我处理”才能集中在一处 |
| 产出、日志、输入存档、工作副本 | `%LOCALAPPDATA%\PiNode\runs\<编号>\`，数据库只记路径和内容指纹 |
| 代码快照 | 产品仓库内的 `refs/pinode/`，不出现在分支列表 |

运行开始时，引擎把工作流复制一份到运行目录。之后改工作流不影响进行中的运行；“只改本次”就是改这份副本。

### 新表

| 表 | 主要字段 |
|---|---|
| `runs` | 编号、工作流路径、产品路径、需求、起点提交、分支、类型（正式/试跑）、状态、等待原因、是否请求停止、时间 |
| `steps` | 运行、节点、第几次、触发方式（前进/回边/重跑/试跑）、状态、定义指纹、前后代码快照、最近动态、失败原因、被拒命令、时间 |
| `outputs` | 步、名字、文件、内容指纹 |
| `inputs` | 步、读取的产出来自哪一步、内容指纹 |
| `messages` | 工作流、节点、所属对话、角色、正文、修改提案、提案状态 |

- “等我处理”不单独建表，就是查询状态为“等待”的运行，原因分为：确认、回边用完、不通过且无回边、中断、缺前置条件。
- **过期**也不存字段，现算：某节点最近一步的输入指纹或定义指纹与现在不一致，它就过期，读它的下游随之过期。
- 崩溃恢复沿用现有做法：执行进程持有文件锁，锁已释放但状态仍是“运行中”就改为“中断”，不自动重做。
- 旧表（`nodes`、`links`、`release_plan` 等）在各仓库的 `.git/pinode-v1/` 里，新代码不再读写。不迁移数据，也不删除旧文件。

### 命令

统一放在 `flow` 下，避开现有的 `run`、`status`。都支持 `--json`。

```text
flow check WORKFLOW [--product PATH]      检查定义和前置条件，一次列出全部问题
flow start WORKFLOW --product PATH --requirement FILE
flow list                                 所有运行及状态
flow show RUN [NODE]                      各节点状态；指定节点时给出输入、产出、日志
flow todo                                 所有等你处理的事项
flow decide RUN pass|reject [--note TEXT] 处理人工确认，然后继续
flow resume RUN [--more N]                中断后继续；--more 追加回边次数
flow stop RUN
flow rerun RUN NODE [--latest]            从该节点重跑；--latest 改用最新的工作流定义
flow try WORKFLOW NODE --from RUN         用某次运行的产出单独试跑，不影响那次运行
flow chat WORKFLOW NODE TEXT [--run RUN]  与节点讨论定义
flow apply PROPOSAL --to workflow|run     确认提案
```

`WORKFLOW` 是目录路径。`start` 会先做 `check`，有缺项就不开跑。退出码：0 完成，1 出错，3 等人处理。

删除的命令见第 1 节乙类。保留 `status`、`login`、`view`、`focus`、`fit`，其中 `focus` 改为接收节点名。

### 谁在执行

只有命令行进程执行运行。桌面点“开始”等于启动一个后台 `pinode-cli`，自己只读数据库并刷新。这样只有一条执行路径，关掉窗口也不会打断运行。第一版同一时间只执行一个运行，等人期间不占用。

## 5. 节点对话

### 呈现

画布显示整条工作流，包括需求入口、所有节点、边和回边。回边画虚线，标“已用 1 / 3”。顶部可切换看定义还是看某次运行。左栏最上方是“等我处理”，下面是工作流和运行列表。

点一个节点，右栏有三页：

- **定义**：做什么、读什么、交出什么、通过条件、失败去向。人工确认也在这里处理。
- **对话**：只显示与这个节点的当前讨论，底部是输入框。
- **运行记录**：每次执行的输入、产出、日志、被拒命令，以及“试跑”“从这里重跑”。

### 怎么生效

1. 用户说想怎么改。agent 回复，需要改时附一份完整的新定义作为提案。
2. 界面显示新旧差异和受影响的下游，例如“`review` 读取的 `plan.plan` 含义变了”。
3. 用户选**改工作流**、**只改本次运行**或**放弃**。确认前任何文件都不变。
4. 写入前校验格式和引用，并确认定义在讨论期间没被别处改过；改过就要求重新生成。
5. 提案一次只改当前节点。影响到下游时标出来，由用户去对应节点处理。引用断开时允许保存，但 `check` 会拦住开跑。
6. 写入后这段对话结束，下次从干净的上下文开始。定义文件是唯一结论，所以不会越聊越长。旧对话可以翻看，不再发给模型。

改工作流只写文件，不自动提交 Git。进行中的运行要用新定义，须对该节点选择“用最新定义重跑”。

### 上下文包含什么

包含：所有节点的名字和交接关系、本节点的完整定义、上下游交接说明、本节点最近一次运行的输入、产出和失败原因、当前这段讨论。

不包含：其他节点的对话、已结束的讨论、全局规则。对话 agent 只有读权限，只能提出提案，由引擎写入。

## 6. 第一条工作流

```mermaid
flowchart TD
    req([需求]) --> plan[方案<br/>agent · 只读]
    plan --> approve{{确认方案<br/>等人}}
    approve -->|通过| implement[实现<br/>agent · 可写]
    implement --> check[构建和测试<br/>命令]
    check -->|退出码 0| review[验收<br/>agent · 只读]
    review -->|通过| commit[提交到运行分支<br/>命令]
    commit --> done([完成])

    approve -.->|打回，最多 5 次| plan
    check -.->|失败，带日志，最多 3 次| implement
    review -.->|不通过，带报告，最多 2 次| implement

    check -.->|次数用完| human([等我处理])
    review -.->|次数用完| human
    approve -.->|次数用完| human
```

图中省略了跨节点的读取，例如验收还会读需求和方案。任何节点中断也会进入“等我处理”。

## 7. 分卡和顺序

前置：提交一次当前工作区；清理子对话完成甲类（它与卡 1 都改 `runner.rs`，不能同时进行）。

| 卡 | 内容 | 完成标准 |
|---|---|---|
| **1 最小引擎** | 定义读取与校验、`flow.sqlite`、工作副本与快照、agent 节点、命令节点、具名产出；命令 `check`（只查定义）、`start`、`list`、`show` | 在一个临时仓库里，真实 Claude 节点改一个文件，命令节点检查通过，`show` 能看到两步的输入和产出；确认节点没有读到全局规则 |
| **2 循环和等人** | 人工节点、回边和上限、前置条件、`todo`、`decide`、`resume`、`stop`、崩溃恢复 | 自动测试覆盖：回边带上反馈、用完次数停下、杀掉进程后显示中断并可继续、缺两项前置条件时一次列全 |
| **3 PiNode 开发流程** | 加入 `workflows/pinode-dev/`；删除版本计划整套旧实现；更新 README、AGENTS.md、架构文档 | 用命令行真实完成一次 PiNode 小改动，得到提交；仓库里不再有 `cycle`。**从此用它开发后面的卡** |
| **4 重跑和试跑** | `rerun`、`try`、过期标记 | 从“实现”重跑时代码还原、方案不重做；改了方案后下游显示过期；试跑不改变原运行 |
| **5 画布** | 画布、左栏、右栏的定义和运行记录页；桌面发起运行和确认；按决定点 1 删除旧工程图；`view`、`focus` 适配 | 打开窗口能看到整条流程和实时状态，能在“等我处理”里确认方案；关闭窗口后运行继续 |
| **6 节点对话** | 对话页、提案、差异、两级生效；`chat`、`apply` | 在桌面与“验收”节点讨论并改定义，下一次运行用上新定义；“只改本次”不动工作流文件 |

卡 6 合入后，用桌面从需求到提交真实跑完一次 PiNode 改动，第一版即完成。中途发现的流程问题直接改节点定义，不另开卡。

## 8. 风险和决定点

### 需要决定

1. **旧工程图（模块/任务/轮次和代码扫描）是否删除？** 建议删，在卡 5 换画布时一起删。保留就要维护两种画布、两套执行和两个数据库。代价是失去“自动生成架构图”和“从某轮对话分叉”。需要用户确认。
2. **“提交”做到哪一步？** 建议只提交到本次运行的分支 `pinode/run-<编号>`，由用户合并。自动合入 `main` 会动到用户正在用的工作目录。代价是下次运行前要先合并，否则新运行不含上次成果。
3. **版本计划的排队能力不保留。** 现在能排多个目标并自动接着做下一个；新方案一次运行只处理一份需求。建议第一版接受。
4. **第一版只接 Claude Code。** 本机 Pi 未登录，结构化产出也只在 Claude Code 上验证过。Pi、Gemini、Antigravity 建议删，以后按新接口重接；若想留 Pi，需要用户先登录，并另做验证。
5. **需求是入口，不是执行节点。** 简报把“需求”列为一步，本方案让需求文件直接进入“方案”，澄清由方案节点提出、人工节点回答。
6. **当前改动先提交。** 这是开工前提，需要用户同意提交范围。

### 风险

| 风险 | 应对 |
|---|---|
| `--safe-mode` 官方说明是用于排查配置问题，行为可能随版本变化 | 客户端版本保持固定；`flow check` 核对版本，升级时重跑隔离测试 |
| 命令白名单写窄了，agent 反复被拒 | 记录被拒命令并提示可补充的规则；构建和测试由命令节点执行，不依赖 agent 的权限 |
| 工作副本不是沙箱，被允许的命令仍可能影响外部文件 | 白名单默认为空，只跑自己写的工作流；`files` 和产出路径限制在各自目录内 |
| 验收由模型判断，可能误判或层层加码 | 先过构建和测试；验收节点写明不得新增要求；回边最多 2 次 |
| 每次运行都全量构建和测试，耗时未测 | 共用编译缓存；卡 3 实测后再决定是否拆分 |
| 重跑无法撤回已发生的外部影响 | 第一条工作流只在本机提交；以后含推送、发布的节点前应放人工确认 |
| 卡 3 到卡 5 之间，桌面看不到新流程 | 用 `flow show` 和 `flow todo`；这段时间不长期停留 |

### 尚未验证

实现节点在无人值守下调用 `build.ps1` 的白名单写法（只验证过 `git init *`）、`build.ps1` 在独立副本加独立缓存下的表现和耗时。分别在卡 1 和卡 3 验证。
