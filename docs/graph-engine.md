# Graph Engine 第一版方案

状态：已放行（2026-12-16），卡 1、卡 2 已完成，卡 3 未开工。

## 结论

- **做什么**：一条工作流是一个文本目录，一次运行是“工作流 + 需求 + 产品仓库”。引擎按图执行，进度和等你处理的事在画布和命令行里都能查到。
- **怎么做**：新建 `src/flow/` 模块。复用现有的进程管理、Pi 调用、Git 工作副本、画布绘制和桌面控制通道，替换掉 `src/cycle.rs` 里写死的循环。agent 节点由 Pi 执行，PiNode 给它加一个小扩展来限权和收产出。
- **先后**：分 6 张卡。第 1 张做完能用命令行跑通“agent → 命令”，第 3 张做完就能用它开发 PiNode，第 5、6 张补上画布和节点对话。
- **费用**：Pi 用 Claude 订阅直连，目前走套餐额度。引擎每次请求都看响应头，一旦开始用额外用量就停下等人，见第 8 节。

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

在临时目录用 PiNode 自带的 Pi 1.6.1 和 Claude Haiku 5.5 测得：

1. **不读外部规则：要三个设置一起用。** 默认会读到用户目录、上级目录和项目里的规则文件。`--no-context-files` 能关掉这些 `AGENTS.md`/`CLAUDE.md`，但用户目录的 `SYSTEM.md` 和 `APPEND_SYSTEM.md` **仍会生效**。再用 `--system-prompt` 给出节点自己的系统提示、用空的 `--append-system-prompt` 覆盖追加内容后，系统提示里只剩我们写的文字和当前目录。扩展、技能、模板、项目配置也分别关掉。
2. **权限：Pi 自己不拦，由我们的扩展拦。** Pi 官方说明它不会在调用工具前征求同意。扩展可以在工具执行前阻止它：测试中读、写工作目录以外的文件都被拦下，文件没有生成。命令不给通用终端，只给一个“按名字运行”的工具，可用的名字由定义列出，不经过 shell 解析，所以不存在拼接命令绕过白名单的问题。没给终端时，agent 会在产出里说明做不到。
3. **产出：用一个“交付”工具。** 工具的参数格式由节点的 `gives` 生成，Pi 会校验。漏填字段时返回错误，agent 会补全重交；忘了交付时扩展提醒一次，随后正常交出。交付后立即结束，不多花一轮。
4. **失败：从事件流读，不能看退出码。** 每次工具调用结束都带“是否出错”和原因，被拦下的、命令失败的、格式不对的都能区分。模型出错时（如模型名写错）Pi 的退出码仍是 0，错误只在事件里。扩展加载失败时 Pi 直接退出，码为 1，不会在没有限制的情况下继续跑。

`pi auth check` 能查登录：`anthropic` 已就绪（退出码 0），`openai` 未就绪（退出码 1）。

### 沿用 rpc 模式

Pi 有两种适合程序调用的方式。一次性的 json 模式也测通了，两者事件格式相同，限权和交付效果一样。建议**沿用现在的 rpc**：

- 现有代码已按它写好，包括等待“全部结束”的信号，改动最小。
- 可以先确认扩展已就绪，再发任务；也能发停止指令，不必直接杀进程。
- 任务从标准输入以 JSON 发送，不受命令行长度和转义影响。

代价是要自己判断何时结束并关闭进程，现有代码已经做到。每个节点仍启动一个新进程、不存会话。

### 直接复用

| 现有代码 | 用途 |
|---|---|
| `runner.rs` 的 `Pipe` | 启动外部程序、逐行读输出、取消时结束整棵进程树 |
| `runner.rs` 的 `packaged`、`pi()` 的事件循环、`login` | 找到 Pi、收发 rpc 消息、发起登录 |
| `project.rs` 的 `command`、`git`、`data_dir`、`create_worktree` | 无窗口启动程序、调 Git、数据目录、独立工作副本 |
| `files.rs` 的 `target` | 校验定义里的文件路径没有越出产品目录 |
| `canvas.rs` 的平移、缩放、适配、聚焦、卡片绘制 | 画布骨架 |
| `ui/design.rs`、`title_bar.rs`、`chrome.rs` | 主题和控件 |
| `view_control.rs` 的命令通道 | 命令行操作已打开的窗口 |
| 命令行的参数解析、`--json` 输出和退出码约定 | 新命令沿用 |

### 要改

| 现有代码 | 改什么 |
|---|---|
| `runner.rs` 的 `pi()` | 事件循环抽出来共用。节点执行加上隔离设置、模型、强度和扩展，从事件读出产出、被拦和失败的调用；登录用 `pi auth check` 核对。旧轮次自己的 ChatGPT 登录检查随旧工程图删 |
| `runner.rs` 的 `Route::Claude`、`claude()`、`claude_command`、`require_claude` | 卡 1 删除。`Route` 的其余路线还在给旧工程图用，随卡 5 一起删 |
| 新增 `assets/pi-node.mjs` | 唯一的 Pi 扩展：路径限制、按名字运行命令、交付产出、忘记交付时提醒、发现额外用量时中止 |
| `runner.rs` 的 `Pipe` | 超时由调用方指定（现写死 1 小时） |
| 命令节点的日志 | 直接写进文件，保留全部内容。旧的 `cargo_tests` 超 64000 字节就清空，不沿用 |
| 代码快照 | `project.rs` 的 `snapshot` 每次都在当前分支产生提交，不沿用。新快照只存文件树，不污染要交付的提交历史 |
| `canvas.rs` | 数据从“模块/任务/轮次”换成“节点/边/回边/状态”，位置由依赖关系自动排 |
| `inspector.rs` | 页签换成“定义、对话、运行记录” |
| `ui.rs` | 去掉桌面自己的执行线程，改为启动命令行进程并读数据库 |
| `view_control.rs` | 节点编号由数字改为名字，去掉 Issue 看板字段 |

### 新方向下不再需要

Codex、Gemini、Antigravity 执行器，网页、MCP、Blender 组件，工具预设，DLL 热更新和 `Discuss/` 已在 `graph-engine` 分支清理完。剩下的由各卡删除：

| 内容 | 由谁删 |
|---|---|
| `src/cycle.rs`（含提示词和指纹函数里残留的 `Discuss`）、`src/cycle/`、`ui/releases.rs`、`release_plan` 表、命令 `loop`、`board`、Issue 看板及 `IssueBoards` | 卡 3 |
| 工程图：`src/bootstrap.rs`、`src/bootstrap/`、模块/任务/轮次相关的表和代码、`ui/composer.rs` 的派生逻辑、演示工程、命令 `open`、`init`、`graph`、`module`、`task`、`move`、`link`、`unlink`、`adopt`、`context`、`diff`、`run`、`test`、`show`，以及 `Route` 和 ChatGPT 登录检查 | 卡 5 |
| Claude Code 执行器 | 卡 1 |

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
- **通过条件**：命令看退出码；agent 看产出是否齐全，以及可选的 `pass` 字段；人工看选择。`writes` 不为 `true` 的节点如果改动了产品文件，引擎还原改动并判不通过。命令节点要改文件时同样写 `writes: true`。
- **agent 的权限只有三项**，不写任何执行器的工具名或参数名：都能读和搜索产品目录；`writes: true` 才能改文件；`commands` 列出它能按名字运行的命令。命令统一定义在顶层 `commands`，命令节点和 agent 引用同一份。
- **换执行器不用改节点**：`agent` 里只有执行器名、模型（`提供方/模型`）和强度，怎么落实由引擎负责。节点也可以单独写 `agent` 覆盖默认值。
- **不通过**：按 `on_fail` 回到指定节点，并带上 `send` 列出的产出作反馈。次数用完或没写 `on_fail`，就停下等人。
- **中断不算不通过**：断网、登录失效、超时、开始使用额外用量，都会停下等人，不消耗回边次数。
- **回边保留现有代码继续修**；用户主动“从某节点重跑”则把代码还原到该节点开始之前。

### 完整示例：PiNode 自身开发

`workflow.json`：

```json
{
  "format": 1,
  "name": "PiNode 开发",
  "agent": { "executor": "pi", "model": "anthropic/claude-opus-5-5", "effort": "medium" },
  "env": { "CARGO_TARGET_DIR": "{cache}/target" },
  "commands": {
    "build": ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "build.ps1"],
    "test": ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "build.ps1", "-Test"],
    "stage": ["git", "add", "-A"],
    "commit": ["git", "commit", "-F", "{implement.commit_message}"]
  },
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
      "commands": ["build", "test"],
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
      "run": ["build", "test"],
      "on_fail": { "goto": "implement", "max": 3, "send": ["check.log"] }
    },
    {
      "id": "review",
      "title": "验收",
      "kind": "agent",
      "reads": ["run.requirement", "plan.plan", "implement.changes", "check.log"],
      "files": ["AGENTS.md"],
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
      "run": ["stage", "commit"]
    }
  ]
}
```

本机 PowerShell 默认禁止运行脚本文件，所以构建命令带 `-ExecutionPolicy Bypass`，只对这一个进程生效。

`{cache}` 是引擎为“工作流 + 产品”保留的缓存目录，多次运行共用，避免每次从头编译。它与主仓库的 `target` 分开，否则会去覆盖正在运行引擎的 `pinode-cli.exe`。`{节点.产出}` 在命令里替换成该产出的文件路径。命令按参数数组执行，不拼接成一行。引用了节点产出的命令（如 `commit`）只能由命令节点使用，不能授权给 agent。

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
- 交付前先运行 build 和 test，自己修到通过。
- 需要的命令没有提供时，不要绕过，在 summary 里写明缺什么。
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
| `steps` | 运行、节点、第几次、触发方式（前进/回边/重跑/试跑）、状态、定义指纹、前后代码快照、最近动态、失败原因、被拦的调用、用量和费用、时间 |
| `outputs` | 步、名字、文件、内容指纹 |
| `inputs` | 步、读取的产出来自哪一步、内容指纹 |
| `messages` | 工作流、节点、所属对话、角色、正文、修改提案、提案状态 |

- “等我处理”不单独建表，就是查询状态为“等待”的运行，原因分为：确认、回边用完、不通过且无回边、中断、额外用量。缺前置条件时不开跑，不产生运行。
- **过期**也不存字段，现算：某节点最近一步的输入指纹或定义指纹与现在不一致，它就过期，读它的下游随之过期。
- 崩溃恢复沿用现有做法：执行进程持有文件锁，锁已释放但状态仍是“运行中”就改为“中断”，不自动重做。执行进程被杀时，它启动的 Pi 和命令由 Windows 一并结束。
- `resume` 重做中断的那一步。可写节点保留已有改动，并告诉 agent 上次没做完；已停止的运行也用 `resume` 继续。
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
flow resume RUN [--more N] [--allow-extra-usage]
                                          中断后继续；--more 追加回边次数；
                                          --allow-extra-usage 允许本次运行使用额外用量
flow stop RUN
flow rerun RUN NODE [--latest]            从该节点重跑；--latest 改用最新的工作流定义
flow try WORKFLOW NODE --from RUN         用某次运行的产出单独试跑，不影响那次运行
flow chat WORKFLOW NODE TEXT [--run RUN]  与节点讨论定义
flow apply PROPOSAL --to workflow|run     确认提案
```

`WORKFLOW` 是目录路径。`check` 不带 `--product` 时只查定义、Pi 版本和登录。`start` 会先做完整的 `check`，有缺项就不开跑。打回必须用 `--note` 写明要改什么。退出码：0 完成，1 出错，3 等人处理。

删除的命令见第 1 节乙类。保留 `status`、`login`、`view`、`focus`、`fit`，其中 `focus` 改为接收节点名。

### 谁在执行

只有命令行进程执行运行。桌面点“开始”等于启动一个后台 `pinode-cli`，自己只读数据库并刷新。这样只有一条执行路径，关掉窗口也不会打断运行。第一版同一时间只执行一个运行，等人期间不占用。

## 5. 节点对话

### 呈现

画布显示整条工作流，包括需求入口、所有节点、边和回边。回边画虚线，标“已用 1 / 3”。顶部可切换看定义还是看某次运行。左栏最上方是“等我处理”，下面是工作流和运行列表。

点一个节点，右栏有三页：

- **定义**：做什么、读什么、交出什么、通过条件、失败去向。人工确认也在这里处理。
- **对话**：只显示与这个节点的当前讨论，底部是输入框。
- **运行记录**：每次执行的输入、产出、日志、被拦的调用和费用，以及“试跑”“从这里重跑”。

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

不包含：其他节点的对话、已结束的讨论、全局规则。对话 agent 用同一个 Pi 扩展，只有读权限，“交付”的内容就是回复和提案，由引擎写入。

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

前置的清理已在 `graph-engine` 分支完成，各卡都在这条分支上做。

| 卡 | 内容 | 完成标准 |
|---|---|---|
| **1 最小引擎** | 定义读取与校验、`flow.sqlite`、工作副本与快照、Pi 执行器和 `assets/pi-node.mjs`、命令节点、具名产出；命令 `check`（只查定义）、`start`、`list`、`show`；响应头的额外用量检查；删除 Claude Code 执行器 | ① 在临时仓库里，真实 Pi 节点改一个文件并交出产出，命令节点检查通过，`show` 能看到两步的输入、产出和费用。② 自动测试覆盖：用户目录、上级目录和项目里放标记规则，节点的系统提示里都没有；读写越界被拦并有记录；缺字段不算交付；模型报错记为中断；扩展没加载就不发任务 |
| **2 循环和等人** | 人工节点、回边和上限、前置条件、`todo`、`decide`、`resume`、`stop`、崩溃恢复 | 自动测试覆盖：回边带上反馈、用完次数停下、杀掉进程后显示中断并可继续、缺两项前置条件时一次列全 |
| **3 PiNode 开发流程** | 加入 `workflows/pinode-dev/`；删除版本计划整套旧实现；更新 README、AGENTS.md、架构文档 | 用命令行真实完成一次 PiNode 小改动，得到提交；仓库里不再有 `cycle`。**从此用它开发后面的卡** |
| **4 重跑和试跑** | `rerun`、`try`、过期标记 | 从“实现”重跑时代码还原、方案不重做；改了方案后下游显示过期；试跑不改变原运行 |
| **5 画布** | 画布、左栏、右栏的定义和运行记录页；桌面发起运行和确认；删除旧工程图；`view`、`focus` 适配 | 打开窗口能看到整条流程和实时状态，能在“等我处理”里确认方案；关闭窗口后运行继续 |
| **6 节点对话** | 对话页、提案、差异、两级生效；`chat`、`apply` | 在桌面与“验收”节点讨论并改定义，下一次运行用上新定义；“只改本次”不动工作流文件 |

卡 6 合入后，用桌面从需求到提交真实跑完一次 PiNode 改动，第一版即完成。中途发现的流程问题直接改节点定义，不另开卡。

## 8. 已定的事和风险

### 已定

- 主执行器是 Pi，用 Claude 订阅直连 `anthropic`，不装中间的桥接扩展。
- Claude Code 执行器在卡 1 删除，只留 Pi 一处实现。需要时从 Git 历史重接。
- 旧工程图（模块/任务/轮次和代码扫描）在卡 5 一并删除。
- “提交”只到本次运行的分支 `pinode/run-<编号>`，由用户合并。下次运行前要先合并，否则新运行不含上次成果。
- 不保留版本计划的排队能力，一次运行只处理一份需求。
- 需求是入口，不是执行节点。

### 费用

- **现在走套餐额度。** Pi 内置的提示说第三方工具按 token 另外计费，但 Anthropic 的[帮助文章](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan)（2026-10-30）写明这项变更已暂停，第三方应用目前仍用订阅额度。两次 Haiku 直连的响应头也显示计入 5 小时窗口。
- **可能变成额外用量。** 一是套餐额度用完；二是 Anthropic 会检查系统提示，Pi 1.4 的默认提示就触发过额外用量（[记录](https://github.com/elidickinson/pi-claude-bridge/blob/main/diag/EXTRA-USAGE-400.md)）。本账号开着额外用量，触发后不会报错，会直接扣费。
- **引擎的做法。** 扩展检查每次模型请求的响应头。出现额外用量标记就中止这一步，运行停下，原因写“额外用量”。你可以等额度恢复后继续，也可以用 `--allow-extra-usage` 放行。发现时那一次请求已经计费，所以账号侧仍应在[用量设置](https://claude.ai/settings/usage)里设上限。

**备查：Claude Code 2.1.332 的测试结论。** 隔离规则用 `--safe-mode`（`--setting-sources project` 仍会读到全局规则）；命令要用 `--allowedTools` 放行；产出用 `--json-schema`；被拒的调用在结果的 `permission_denials` 里。

### 风险

| 风险 | 应对 |
|---|---|
| 自动循环的费用失控 | 出现额外用量就停下；每步记录用量和费用（按 API 价折算，不等于实际扣费），`flow show` 显示合计；回边有上限。各节点可单独换便宜的模型 |
| 订阅登录是为官方应用设计的，Anthropic 可能随时限制第三方工具 | 换成其他模型账号只改 `model` 一处，但要重新验证 |
| 隔离和限权依赖 Pi 的参数和扩展接口，升级可能改变行为 | 固定 Pi 版本，`flow check` 核对；卡 1 的隔离和越界测试在升级时必跑 |
| 扩展的限制不是沙箱。agent 能改代码和测试，再通过 `build`、`test` 执行它们 | 不给通用终端；命令默认为空；只跑自己写的工作流和需求。真正的隔离要靠容器，第一版不做 |
| 没有通用终端，agent 可能缺命令而做不完 | 要求它在说明里写明缺什么；用户在节点对话里把命令加进定义 |
| 用户目录的 Pi 设置（如命令前缀、重试次数）仍会读取 | 模型、工具、提示都在启动时明确指定；现在这份设置里没有影响执行的内容 |
| 验收由模型判断，可能误判或层层加码 | 先过构建和测试；验收节点写明不得新增要求；回边最多 2 次 |
| 每次运行都全量构建和测试，耗时未测 | 共用编译缓存；卡 3 实测后再决定是否拆分 |
| 重跑无法撤回已发生的外部影响 | 第一条工作流只在本机提交；以后含推送、发布的节点前应放人工确认 |
| 卡 3 到卡 5 之间，桌面看不到新流程 | 用 `flow show` 和 `flow todo`；这段时间不长期停留 |

### 尚未验证

- 真的触发额外用量时的响应头。标记名来自上面的公开记录，本机只见过正常情况，自动测试用模拟的响应头。
- 正式模型 Opus 5.5 在 Pi 里的长任务表现，以及自动压缩上下文后是否仍会正常交付。测试只用了 Haiku 的短任务。卡 3 验证。
- agent 通过具名命令运行 `build.ps1` 这类几分钟长的命令，包括超长输出怎么截取；`build.ps1` 在独立副本加独立缓存下的表现和耗时。卡 3 验证。
