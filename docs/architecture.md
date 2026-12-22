# Weft 架构

Weft 把工作流定义、一次运行和对话分开保存。定义跟随目标 Git 仓库，运行固定代码起点与流程快照，对话先产生提案。桌面和命令行共用 [Rust 业务库](../src/lib.rs)。

## 桌面和 CLI

[原生入口](../src/main.rs) 启动 eframe。[App](../src/ui.rs) 装配工作台，`ui/design.rs` 管理 ONE_DARK、WARM_INK、内嵌字体及控件，`ui/chrome.rs` 管理自绘窗口。`ui/canvas.rs` 对依赖分层布局，实线表示产出依赖，虚线表示失败回边。缩放范围 0.16 到 1.90，低于 0.90 切换概览，聚焦时突出关联路径。

- [工作区](../src/ui/workspace.rs) 管理项目、工作流、运行与提案预览，[模型选择器](../src/ui/models.rs) 按订阅提供方加载可选模型。Claude 的列表来自官方 CLI 启动时对 `initialize` 控制请求的回答（限时，不调用模型），并上 [运行时适配](../src/runtime/claude.rs) 里 CLI 未列出的模型，失败时退回内置列表；没人选过模型时的默认值只有[对话业务层](../src/flow/chat.rs)的 `DEFAULT_MODEL` 一处。
- [左栏](../src/ui/sidebar.rs) 按工程列出对话和待办，中间是[当前对话](../src/ui/chat.rs)，[右侧面板](../src/ui/panel.rs) 有工作流、运行记录、共享节点三个页签，节点详情（Loop 过程、定义与产出）在工作流页签内。面板的打开、占满、页签和宽度存 `%LOCALAPPDATA%\Weft\ui-layout.json`。当前对话只由左栏、新对话、「就此节点对话」和打开工程改变，选节点或切换工作流不影响它。
- [后台任务](../src/flow/background.rs) 启动同目录下的 `weft-cli`，通过临时文件句柄传递输入和记录执行结果。关闭窗口不终止运行。CLI 持有执行锁并控制模型与命令的进程树。
- [CLI 入口](../src/bin/weft-cli.rs) 处理全局选项、版本、认证和窗口命令。[flow 子命令](../src/bin/weft-cli/flow.rs) 调用同一套业务方法并输出文本或 JSON。运行结束时用退出码 3 表示等待，具体原因见 `flow todo`。
- [窗口控制](../src/view_control.rs) 在 `%LOCALAPPDATA%\Weft\view-control` 下按仓库区分端点，以文件锁和原子 JSON 请求支持 `view`、`focus ID` 和 `fit`。节点 ID 是工作流中的字符串。`view` 返回面板状态 `panel`（closed / docked / max）、页签 `tab` 和当前对话号 `conversation`；`focus` 和 `fit` 会先打开面板的工作流页签。

## 画布编辑

定义视图里的每项改动都经过[编辑会话](../src/ui/edit.rs)：每个工作流目录一个，改动通过全部检查就立即保存；只是没填完的留在会话里，磁盘保持上一个完整版本；结构性错误直接拒绝。`Workflow::issues` 是保存和界面共用的检查，每项注明节点和设置。撤销记录改动前后的定义、节点位置和 ID 改名，撤销前核对磁盘仍是会话所知的版本。改名落盘后，`finish_rename`（CLI 与桌面共用）让节点位置和节点对话跟随。[详情区表单](../src/ui/form.rs)负责节点的全部设置，[走线](../src/ui/route.rs)为绘制和命中算同一组点。

节点位置存工作流目录的 `layout.json`（[布局模块](../src/flow/layout.rs)），持定义锁按条目合并写入；它不属于定义，不参与指纹、提案校验和运行快照。没有记录的节点按分层算法排列。

## 定义与调度

[定义层](../src/flow/definition.rs) 发现 `<repo>/workflows/*/workflow.json`，也可以加载外部目录。[角色模块](../src/flow/role.rs) 发现 `<repo>/roles/<id>/`（含 `role.json`、`role.md` 及归档 `versions/<ver>/`）。节点可通过 `role: "<id>@<ver>"` 引用共享角色，并用 `bind` 映射抽象输入槽位、用 `knowledge` 映射本项目规范文档（未设置 `role` 的旧格式内嵌节点保持完全兼容）。运行开始时将角色引用解析并冻结为当次有效快照，沿用同一套调度器。`WorkflowView` 暴露定义、正文和推导边（每条 `Edge` 携带 `items` 标明实际交接的具名材料）。保存先完整校验，在同一父目录暂存，持锁发布。编辑器检验旧版本以避免覆盖并发修改，并禁止从单条工作流直接覆盖公共角色正文。

[调度器](../src/flow.rs) 从 `reads` 推导拓扑顺序。`run.requirement` 是本次需求，`节点ID.产出名` 是上游材料。Agent 用 `deliver` 提交 `gives`，有写权限时另产出代码差异；Command 执行指定参数列表并记录日志；Human 节点分离产出 `constraints`（通过时生效的补充约束，写入并传给下游实现与验收）和 `comment`（普通备注或打回意见，打回时带回上游，不参与验收判定）。输入装配（[prompt.rs](../src/flow/prompt.rs)）和 `flow show` 均保留来源尝试（如 `approve#1`、`implement#2`）与 40 位内容指纹。失败时 `on_fail` 指定回到哪个节点、允许次数和要带回的材料。

[自举流程](../workflows/weft-dev/workflow.json) 的主路径如下。

```mermaid
flowchart LR
  plan[方案] --> approve{人工确认}
  approve -->|constraints| implement[实现]
  approve -->|constraints| review[验收]
  implement --> check[构建和测试]
  check --> review
  review --> commit[提交到运行分支]
  approve -. 打回/comment .-> plan
  check -. 失败/log .-> implement
  review -. 失败/report .-> implement
```

## 节点 Loop 与认证

[认证服务](../src/auth.rs) 负责登录、状态查询、模型列表查询（`auth models`）和复检，并向 CLI、流程预检与模型选择器暴露统一的能力矩阵（文本、图片、工具、只读、命令、结构化交付、取消、用量事件、限流、登录过期、额外用量的 `verified` / `declared` / `unsupported` / `untested` 状态，名称与字段只在运行时适配的一张表里定义）。Codex 的 `exec --json` 不给额度信号，额外用量固定为 `unsupported`。[运行时适配](../src/runtime/mod.rs) 按节点的 `executor` 与模型解析出实际运行时（`claude-cli`、`codex-cli`、`antigravity-cli` 或过渡期的 `pi`），`flow check` 按解析结果报告。`verified` 只来自 [实测记录](../src/runtime/verified.json)：记录含运行时、CLI 版本、日期和通过项，与本机 `--version` 一致才生效，否则为 `untested`。OAuth 准备就绪并不保证请求有剩余额度。

[推理强度](../src/runtime/effort.rs) 是强度档位和各模型可选值的唯一定义，界面、CLI、校验和 `flow check` 共用；三个官方 CLI 按原值接收（Claude、Antigravity 用 `--effort`，Codex 用 `model_reasoning_effort`），`off` 不传。不受支持的值在启动节点和对话前报错，不做降级。

[执行器](../src/runner.rs) 在工作流环境覆盖之后移除 `ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`GEMINI_API_KEY` 等变量，处理超时、停止和进程树回收。[节点执行](../src/flow/agent.rs) 每次新起无会话的官方 CLI，权限按节点声明收紧：

- 命令只经 Weft 自己的 MCP 服务器 [node-tools](../src/runtime/tools.rs)（`weft-cli node-tools CONFIG`）按名称运行，argv 由引擎展开、不可改，输出写入步骤的 `commands/`，未声明的名字被拒。Claude 用 `--restricted`，内置工具只有 Read/Glob/Grep（写入节点加 Edit/Write），没有 Bash；Codex 关闭 shell、连接器、插件和网页工具，读文件也走 node-tools；子代理会绕开 node-tools，所以除关闭相关特性外，还传入去掉 `multi_agent_version` 的模型目录。
- 只读节点用只读工具或 `read-only` 沙箱；写入节点只能写产品副本（Codex 的 `workspace-write` 排除系统临时目录）。引擎另在快照比对后还原只读节点对产品副本的改动。
- 输入材料复制到步骤的 `materials/`，提示词指向副本；Claude 只额外加入这个目录和命令日志目录，不加入运行目录，读不到工作流快照和其他步骤的文件。
- 其他节点和共享角色的正文（`workflows/*/nodes/**`、`roles/**/*.md`，`files` 列出的除外）留在磁盘上供声明命令使用，Agent 的工具读不到：Claude 用逐文件的 deny 规则，Codex 由 node-tools 拦截，且这些文件一旦被改动、删除或移走，node-tools 拒绝之后的所有读取。步骤结束时引擎还原这些文件；被动过时，这一步对产品副本的改动全部还原，步骤判为越权不通过。拒绝记在 `denied`。
- Antigravity 无法把写入、命令和读取限定在声明范围内，只用于只读、没有命令且产品副本不含这些正文的节点：`flow check` 拒绝写入和带命令的节点，运行时再拒绝含正文的产品副本。

过渡期的 `pi` 执行器保持原样：[Pi 扩展](../assets/weft-node.mjs) 限制文件路径与工具，只读节点与试跑拦截控制文件。工作流命令使用本机用户权限，运行前必须审阅命令及其输入。

[提示词装配](../src/flow/prompt.rs) 将送入模型的上下文拆分为引擎约束（`system`）、角色正文与本次材料绑定三层，支持 `flow preview` 与桌面端无调用预览。[独立试跑](../src/flow/trial.rs) 支持通过 `flow export-case` 从步骤前 Git 树快照导出含产品快照、输入原件指纹与基准产出的可复验样例，并用 `flow try` 在临时隔离目录替换单一变量（`--body` / `--model`）对比验证，试跑强制禁写、禁用副作用命令且绝不改动原运行。

每个 Agent 节点为纯单 Loop 执行（节点内编排留待未来白盒子流程方向）。节点级 `agent` 完整替代工作流默认配置。

## 持久化、观测与重跑

[存储层](../src/flow/store.rs) 默认使用 `%LOCALAPPDATA%\Weft\flow.sqlite`。`WEFT_FLOW_HOME` 可指定隔离的运行库目录。单库执行锁 `flow.lock` 在等待时释放，异常退出后可识别遗留的运行状态。

| 表 | 保存内容 |
| --- | --- |
| `runs`、`steps` | 运行、节点尝试、状态、用量和活动 |
| `inputs`、`outputs` | 输入来源与产出文件路径 |
| `step_events` | 每步按序记录文本增量、思考摘要、工具活动和错误 |
| `conversations` | 对话的范围、标题、模型、强度、更新时间和删除标记 |
| `messages`、`chat_proposals` | 按对话（`messages.conversation`）保存历史及经过引擎校验的提案标识 |
| `run_definitions`、`superseded` | 仅本次生效的定义和被重跑替代的步骤 |

工作区轮询 SQLite `data_version`，按步骤序号增量加载事件。[时间线](../src/ui/timeline.rs) 合并连续片段。`flow show RUN NODE --events` 可独立检查同一批事件。

[系统工具](../src/sys.rs) 负责创建 Git worktree。每次运行从产品 HEAD 建立 `weft/run-<编号>` 分支，`runs/<编号>/` 下保存需求、初始工作流、`product` 副本与 `steps` 文件。[代码快照](../src/flow/code.rs) 用独立 Git 索引和 `refs/weft/` 保留树。重跑前校验分支、工作副本和复用材料，恢复目标步骤前的代码与索引，保留此前产出，重新执行后续步骤。外部系统的变更无法由 Git 撤销。

## 对话与提案

[对话存储](../src/flow/conversation.rs) 中每个对话有自己的编号和范围（建图，或工作流、运行号加节点 ID），同一范围可以有多个。打开旧库时，没有归属的消息按范围并入对话。删除只写标记：对话不再能读取、发送或应用提案，行仍保留。没有存模型或强度的对话跟随节点，建图对话用默认模型。节点对话不按首条消息起名：没有用户起的名字时，[对话业务层](../src/flow/chat.rs)读出时给节点标题（运行里的对话取该次运行的定义），旧版本存下的首条消息标题同样按未命名处理。

[对话业务层](../src/flow/chat.rs) 回复期间持有 `chats/<id>.lock` 文件锁，同一对话一次只回复一条，不同对话可同时回复。桌面端每条回复起一个 `weft-cli flow conversation send` 子进程。模型只能列目录、读仓库文件、回复或提出变更。节点对话附带定义、上游材料和最近结果，建图对话附带项目顶层结构。

- `propose_node` 只允许变更选定节点的受支持字段。界面展示差异和下游影响。应用时复查范围、版本及步骤状态，过期或忽略的提案不能执行。
- `propose_workflow` 提交完整定义和正文，经校验后用于画布预览。确认后才新建目录，已有同名工作流不会被覆盖。
- 写回源定义影响新运行。只应用到一次运行时，运行库记录有效定义并从该节点重跑，初始快照和源文件保持不变。

## 验证入口

`./build.ps1` 构建发布程序，`./build.ps1 -Test` 跑完整离线套件。[集成测试](../tests/flow.rs) 使用临时 Git 仓库、回环模型与模拟官方 CLI，模拟 CLI 通过真实的 node-tools 调用命令和读文件。[官方 CLI 实测](../tests/real_cli/mod.rs) 是忽略测试，按需运行 `cargo test --release --test flow -- --ignored real_cli::claude`（或 `real_cli::codex`），分三类，只有第一类能写进实测记录：

- **实测**：订阅账号跑越权、只读、停止和小工作流。启动前清掉会改变登录方式的继承变量并确认是订阅登录；断言被拦住时同时要求模型确实尝试过（或工具表里没有这项能力），没试记为失败；遇限流即停。
- **模拟**（`_simulated_`）：真实 CLI、空的隔离登录目录，模型请求指向本机假服务，验证限流、登录过期的识别，以及 Codex 只读沙箱拒绝 `apply_patch`。假服务同时充当代理并记录请求，断言没有外连。
- **未登录**（`_not_logged_in`）：真实 CLI 加空目录，验证提示 `auth login`，不等于登录过期。

桌面测试覆盖双主题、画布布局、工作区刷新、审批、对话预览、多对话和面板布局；点击与键盘操作通过[事件注入](../src/ui/probe.rs)走通，不操作真实鼠标。真实 OAuth 请求另行验证，使用 `flow show` 检查节点状态、事件和产出，使用 Git 审阅运行分支。
