# Weft 架构

Weft 把工作流定义、一次运行和对话分开保存。定义跟随目标 Git 仓库，运行固定代码起点与流程快照，对话先产生提案。桌面和命令行共用 [Rust 业务库](../src/lib.rs)。

## 桌面和 CLI

[原生入口](../src/main.rs) 启动 eframe。[App](../src/ui.rs) 装配工作台，`ui/design.rs` 管理 ONE_DARK、WARM_INK、内嵌字体及控件，`ui/chrome.rs` 管理自绘窗口。`ui/canvas.rs` 对依赖分层布局，实线表示产出依赖，虚线表示失败回边。缩放范围 0.16 到 1.90，低于 0.90 切换概览，聚焦时突出关联路径。

- [工作区](../src/ui/workspace.rs) 管理项目、工作流、运行与提案预览，[模型选择器](../src/ui/models.rs) 按订阅提供方加载可选模型。Claude 的列表来自官方 CLI 启动时对 `initialize` 控制请求的回答（限时，不调用模型），并上 [运行时适配](../src/runtime/claude.rs) 里 CLI 未列出的模型，失败时退回内置列表；没人选过模型时的默认值只有[对话业务层](../src/flow/chat.rs)的 `DEFAULT_MODEL` 一处。
- [左栏](../src/ui/sidebar.rs) 按工程列出对话和待办，中间是[当前对话](../src/ui/chat.rs)，[右侧面板](../src/ui/panel.rs) 只有画布和节点详情：[节点面板](../src/ui/inspector.rs) 一页显示节点做什么（定义）或产出、材料和执行过程（运行），可选的只有模型和强度。面板的打开、占满和宽度存 `%LOCALAPPDATA%\Weft\ui-layout.json`。当前对话只由左栏、新对话、「就此节点对话」和打开工程改变，选节点或切换工作流不影响它。画布上是运行时，[计划视图](../src/ui/plan.rs) 在图上方写当前步骤（或等待原因）、目标和已用过的打回线还剩几次；复核过的运行多一行理由和待验证项。面板展开时状态栏只留运行编号和名称。改过计划的运行可在详情区看理由、依据、改动、预期与实测，也可看旧版本的图；旧版本只读。
- [后台任务](../src/flow/background.rs) 启动同目录下的 `weft-cli`，通过临时文件句柄传递输入和记录执行结果。关闭窗口不终止运行。CLI 持有该运行的执行锁并控制模型与命令的进程树。窗口同时可以有多个后台任务，能不能操作一个运行只看它自己是否有任务或正在执行。
- [CLI 入口](../src/bin/weft-cli.rs) 处理全局选项、版本、认证和窗口命令。[flow 子命令](../src/bin/weft-cli/flow.rs) 调用同一套业务方法并输出文本或 JSON。运行结束时用退出码 3 表示等待，具体原因见 `flow todo`。
- [窗口控制](../src/view_control.rs) 在 `%LOCALAPPDATA%\Weft\view-control` 下按仓库区分端点，以文件锁和原子 JSON 请求支持 `view`、`focus ID` 和 `fit`。节点 ID 是工作流中的字符串。`view` 返回面板状态 `panel`（closed / docked / max）、节点页 `tab`（definition / loop）和当前对话号 `conversation`；`focus` 和 `fit` 会先打开面板。

## 画布编辑

定义视图里的每项改动都经过[编辑会话](../src/ui/edit.rs)：每个工作流目录一个，改动经 `save_checked` 通过全部检查才保存，通不过就整个拒绝。撤销记录改动前后的定义和节点位置，撤销前核对磁盘仍是会话所知的版本。界面只改标题、模型与强度、节点和连线的增删；节点 ID 改名走 CLI（`flow node rename`，引用、位置和节点对话跟随）。[走线](../src/ui/route.rs)把每条线算成一条平滑曲线的点列，绘制、命中和总览范围共用；同一张卡片上的多条线各占一处端点，弯折远近错开。

节点位置存工作流目录的 `layout.json`（[布局模块](../src/flow/layout.rs)），持定义锁按条目合并写入；它不属于定义，不参与指纹、提案校验和运行快照。没有记录的节点按分层算法排列。运行改过计划时沿版本链定位置：已有节点留在原处，新节点放在读取它的节点上方一行附近，用户拖过的位置优先；结果由记录算出，不写回文件。

## 定义与调度

[定义层](../src/flow/definition.rs) 发现 `<repo>/workflows/*/workflow.json`，也可以加载外部目录。[角色模块](../src/flow/role.rs) 发现 `<repo>/roles/<id>/`（含 `role.json`、`role.md` 及归档 `versions/<ver>/`）。节点可通过 `role: "<id>@<ver>"` 引用共享角色，并用 `bind` 映射抽象输入槽位、用 `knowledge` 映射本项目规范文档（未设置 `role` 的旧格式内嵌节点保持完全兼容）。运行开始时将角色引用解析并冻结为当次有效快照，沿用同一套调度器。`WorkflowView` 暴露定义、正文和推导边（每条 `Edge` 携带 `items` 标明实际交接的具名材料）。保存先完整校验，在同一父目录暂存，持锁发布。编辑器检验旧版本以避免覆盖并发修改，并禁止从单条工作流直接覆盖公共角色正文。

[调度器](../src/flow.rs) 从 `reads` 推导拓扑顺序。`run.requirement` 是本次需求，`节点ID.产出名` 是上游材料。Agent 用 `deliver` 提交 `gives`，声明了 `writes` 时另产出代码差异；Command 执行指定参数列表并记录日志；Human 节点分离产出 `constraints`（通过时生效的补充约束，写入并传给下游实现与验收）和 `comment`（普通备注或打回意见，打回时带回上游，不参与验收判定）。输入装配（[prompt.rs](../src/flow/prompt.rs)）和 `flow show` 均保留来源尝试（如 `approve#1`、`implement#2`）与 40 位内容指纹。失败时 `on_fail` 指定回到哪个节点、允许次数和要带回的材料。

Command 节点里任一命令以退出码 75 结束表示“没测成”（如测试用的浏览器崩溃）：步骤记为中断，运行停下等人处理，不打回、不计打回次数，`flow resume` 重跑这一步。其他非零退出码是没通过。

每一步有一个放已完成部分的目录 `steps/<步骤号>/partial/`（[阶段成果模块](../src/flow/partial.rs)），写进去就在磁盘上，步骤超时、进程被杀都不影响。路径写在 Agent 节点的提示词里，也放在 Agent 和 Command 节点的环境变量 `WEFT_PARTIAL_DIR` 里。`flow resume` 接手中断的步骤时，新的一次执行沿用同一个目录（`step_start` 事件的 `continues` 记着接的是哪一步，连断几次都指回第一次的目录），提示词里另给上次的任务清单和目录里的文件名。`flow rerun` 和打回后重做从空目录开始。引擎不判断 Command 节点里哪些命令可以跳过，续跑仍从第一条开始，由脚本自己看目录里已有什么。

`gives` 里写成 `{"image":"说明"}` 的字段交出一张图片（PNG、JPEG、WebP，按内容识别，原样保存，[图片模块](../src/flow/picture.rs)）。Agent 节点填图片文件的路径（绝对或相对产品副本），引擎复制进本步 `outputs/`；缺失或不是图片算没通过。Command 节点只能声明图片和数值产出，命令参数里的 `{本节点.产出}` 是要写图的路径；命令全部成功但图不合格按中断处理，命令没通过时只登记已写好的。图片进提示词和对话上下文时只给类型与路径，由 agent 用看图工具打开；`flow show` 不输出图片内容。桌面的节点面板把图片排成缩略图，点开可放大和并排对比（[图片视图](../src/ui/gallery.rs)）。

Command 节点还可以交出数值（`{"number":"说明"}`，脚本把一个有限数字写到 `{本节点.产出}`；缺失处理同图片）。打回线可加 `"keep_best":{"by":"score","better":"higher"}`（`lower` 则越低越好）：本步没通过且分数差于上次通过之后最好的一轮时（并列取最近），引擎在本步收尾时把文件、暂存区和分支提交还原到那一轮开始前（[分数模块](../src/flow/score.rs)，与重跑共用还原代码），次数用完停下时分支上就是最好的一轮。步骤原因和 `restored` 事件记下还原到第几次，打回说明带上这几轮的分数。被 git 忽略的文件不还原。重跑、复核后放回和按分数退回共用一个还原函数：还原后快照核对，有文件被别的进程占住、没能改写或删除时整个退回原状并报错；连退回也做不到时步骤记 `mixed` 事件，`resume`、确认和重跑先补做还原，做不到就不继续。AI 改计划不能动 `keep_best` 和命令节点的 `gives`。

Agent 节点可以用 `end` 让运行提前以某个结论正常结束，例如 `{"when":"decision","is":["搁置","不做"],"reason":"why"}`：`when` 是本节点的选项类产出，`is` 是其中结束运行的取值，`reason` 是本节点的文字类产出。命中时本步通过（先于 `pass` 判断），运行状态为完成，后续步骤不执行。结论和理由记成该步骤的 `run_end` 事件，运行的结论从未被作废的步骤读出；列表和详情用结论代替“完成”。结束后的运行不能 `resume`；从结束步或更早处重跑会作废该记录，结论随之消失。AI 改计划不能增删改 `end`，带 `end` 的节点和检查步骤一样不能改正文和读取。

### 按清单逐项循环

`gives` 里写成 `{"list":"说明"}` 的字段交出一份清单：Agent 节点交字符串数组，Command 节点把清单写到 `{本节点.产出}`，落盘一行一项、忽略空行。清单为空或缺失的处理同图片。一轮最后一步写 `"each":{"list":"plan.items","goto":"make"}`：它通过后清单还有下一项就从 `goto` 做下一项，全做完才往后走。循环体是 `goto` 下游且在本步上游的节点（含两端）；`goto` 节点必须读 `run.item`（当前项的文字，对清单节点构成依赖），命令参数 `{run.item}` 是它的文件路径。校验拒绝嵌套或交叉的循环、跨循环边界的打回、体外读 `run.item`。`order()` 让体内节点连续执行，且排在体的全部体外来源之后。

做到第几项不入表，由记录推出（[循环模块](../src/flow/each.rs)）：步骤开始时记 `item` 事件（循环、`since`、第几项、共几项、内容），`since` 是体的体外来源里最新的步骤号；结束节点在同一 `since` 下通过过的最大项号加一就是当前项。体内节点的结果只在同一项内有效；打回次数、`keep_best` 的历轮分数、体内节点之间传的材料和打回材料也只看当前项。体外来源重做后 `since` 改变，整个清单从头来。`flow rerun` 体内节点只重做当前项（清单做完后是最后一项），当前项还没执行过的节点会被拒绝。体外节点读体内产出拿到最后一项的。AI 改计划不能增删改 `each` 和清单产出，也不能让循环依赖体外的新来源。画布用长虚线画「下一项」，运行中标出第几项。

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

### 运行中改计划

工作流顶层的 `replan: true`（需要默认 `agent`）让调度器在一处多做一步：非人工节点打回过至少一次、又不通过且还有次数时，先复核计划（[复核模块](../src/flow/replan.rs)），再走回边。结论是沿用、改计划或求助（运行进入「求助」等待，`flow resume` 后直接打回），都要带理由、真实存在的具名产出和预期。步骤正文或需求写明的禁止事项，复核提示词要求不能绕开，需要突破时求助；这一条靠模型遵守，引擎不校验。改法由引擎校验：定义检查沿用提案模块，另外只允许增加取证步骤、改打回目标和带回材料、给原打回目标及下游的 AI 步骤增加读取和改正文；删步骤、打乱原有步骤的执行顺序、动人工节点、改上限或工作流级字段、新步骤用失败节点及上游没用过的命令都被拒绝，退回模型改一次，仍不过就按原计划走。改道后原来负责修复的节点仍收到这次失败的说明和材料。

复核用默认 agent，以完整权限运行；结束时把运行副本的代码、HEAD 和暂存区还原到这次复核开始时的状态；进程被强杀的，下次复核前按那次开始时的记录还原。还原前的现场存在 `refs/weft/` 下，引用名记在 `review_reverted` 事件里。过程记在失败步骤的事件里，用量计入运行总量。新计划只用于本次运行，`flow versions RUN [VERSION]` 查看各版本、复核、理由和差异。改出版本的复核还带实测结果（待验证、通过、仍不通过），取失败节点在复核之后第一个有结论的尝试，读取时推导、不入库，桌面和 CLI 共用。

## 节点 Loop 与认证

[认证服务](../src/auth.rs) 负责登录、状态查询、模型列表查询（`auth models`）和复检，并向 CLI、流程预检与模型选择器暴露统一的能力矩阵（文本、图片、工具、命令、结构化交付、取消、用量事件、限流、登录过期、额外用量的 `verified` / `declared` / `unsupported` / `untested` 状态，名称与字段只在运行时适配的一张表里定义）。Codex 的 `exec --json` 不给额度信号，额外用量固定为 `unsupported`。[运行时适配](../src/runtime/mod.rs) 按节点的 `executor` 与模型解析出实际运行时（`claude-cli`、`codex-cli`、`antigravity-cli` 或过渡期的 `pi`），`flow check` 按解析结果报告。`verified` 只来自 [实测记录](../src/runtime/verified.json)：记录含运行时、CLI 版本、日期和通过项，与本机 `--version` 一致才生效，否则为 `untested`。OAuth 准备就绪并不保证请求有剩余额度。

[推理强度](../src/runtime/effort.rs) 是强度档位和各模型可选值的唯一定义，界面、CLI、校验和 `flow check` 共用；三个官方 CLI 按原值接收（Claude、Antigravity 用 `--effort`，Codex 用 `model_reasoning_effort`），`off` 不传。不受支持的值在启动节点和对话前报错，不做降级。

[Codex 服务档](../src/runtime/service_tier.rs) 的取值、中文名、可用模型和校验也只定义在一处。`follow` 不写进定义、不传参数；`standard` 传 `service_tier="default"`，`fast` 传 `service_tier="priority"` 并打开 `features.fast_mode`。模型不支持快速档时 Codex 丢掉该字段照常执行，Weft 记一条 `notice` 事件。

[执行器](../src/runner.rs) 在工作流环境覆盖之后移除 `ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`GEMINI_API_KEY` 等变量，处理超时、停止和进程树回收。[节点执行](../src/flow/agent.rs) 每次新起无会话的官方 CLI，节点、对话和试跑都以完整权限启动，不按节点声明收紧：

- Claude 用 `--dangerously-skip-permissions`；Codex 用 `--dangerously-bypass-approvals-and-sandbox` 并加载用户配置和规则；Antigravity 用 `--dangerously-skip-permissions`。终端、联网、任意路径、子代理、MCP、技能、插件和用户的 CLI 设置都可用。单条终端命令默认等 10 分钟（`COMMAND_WAIT`，不超过节点超时），一条挂住的命令耗不掉整步：Claude 到时把命令转到后台、交回控制权，后台再跑 10 分钟仍没完才结束它，模型可以给单条命令显式设更长时限，上限是节点超时（`BASH_DEFAULT_TIMEOUT_MS`、`BASH_MAX_TIMEOUT_MS`）；Codex 限的是每次等待的时长（`background_terminal_max_timeout`），命令继续跑；Antigravity 没有对应的设置，只在提示词里要求。对话超时 60 分钟，单条命令同样默认 10 分钟。Command 节点的 `timeout_minutes` 按 `run` 里的每条命令单独计时。
- 工作流声明的 `commands` 展开后写进提示词的「项目常用命令」，agent 用自己的终端运行。`writes` 只表示这一步产出 `changes`；没声明的节点（含命令节点）改了产品文件时改动留在副本里，步骤事件记 `unexpected_changes`。
- 订阅计费不随用户设置改变：Claude 经 `--settings` 把改认证和端点的变量置空、清掉 `apiKeyHelper`，并检查 `apiKeySource` 和额外用量；Codex 用 `-c` 固定 `openai` 提供方、ChatGPT 登录和订阅端点；Antigravity 关闭 G1 credits。
- `CLAUDE.md`、`AGENTS.md` 和自动记忆不自动注入，每一步只看交给它的材料；agent 仍可自己读这些文件。

过渡期的 `pi` 执行器仍按节点声明限制工具：[Pi 扩展](../assets/weft-node.mjs) 限制文件路径与工具，没有 `writes` 的节点拦截控制文件。工作流命令使用本机用户权限，运行前必须审阅命令及其输入。

[提示词装配](../src/flow/prompt.rs) 将送入模型的上下文拆分为引擎约束（`system`）、角色正文与本次材料绑定三层，支持 `flow preview` 无调用预览。[独立试跑](../src/flow/trial.rs) 支持通过 `flow export-case` 从步骤前 Git 树快照导出含产品快照、输入原件指纹与基准产出的可复验样例，并用 `flow try` 在临时隔离目录替换单一变量（`--body` / `--model`）对比验证，试跑里的 agent 权限与正式运行相同，写的是临时副本，不改动原运行；发布类命令不写进试跑的常用命令。

每个 Agent 节点为纯单 Loop 执行（节点内编排留待未来白盒子流程方向）。节点级 `agent` 完整替代工作流默认配置。

## 持久化、观测与重跑

[存储层](../src/flow/store.rs) 默认使用 `%LOCALAPPDATA%\Weft\flow.sqlite`。`WEFT_FLOW_HOME` 可指定隔离的运行库目录。执行锁每个运行一把（`runs/<编号>.lock`），执行、确认、重跑、提交和修改都持有它，等待用户时释放，所以不同运行互不阻塞；状态为运行中而锁空着的运行是进程异常退出留下的，打开运行库时只把这些标为中断。全库锁 `flow.lock` 只在分配运行号到记下运行之间（含建工作副本）持有。构建缓存 `cache/<指纹>` 由执行中的运行独占（锁在旁边的 `.lock`），被占用时依次换用 `<指纹>-2`、`-3`。先读后写的事务从开始就取写锁（`Store::write`），否则并发写入时直接报 `database is locked` 而不等待。锁的位置和含义随版本变过，不同版本不能同时用一个运行库：升级前先关掉旧窗口和常驻进程。

| 表 | 保存内容 |
| --- | --- |
| `runs`、`steps` | 运行、节点尝试、状态、用量和活动 |
| `inputs`、`outputs` | 输入来源与产出文件路径 |
| `step_events` | 每步按序记录文本增量、思考摘要、工具活动和错误 |
| `conversations` | 对话的范围、标题、模型、强度、更新时间和删除标记 |
| `messages`、`chat_proposals` | 按对话（`messages.conversation`）保存历史及经过引擎校验的提案标识 |
| `turn_events` | 对话里每个提问下按序记录的中间说明、工具调用与结果、停止标记 |
| `revisions`、`superseded` | 本次运行的计划版本与复核记录（启动时的快照是 v1，不另存）；被重跑替代的步骤 |

工作区轮询 SQLite `data_version`，按步骤序号增量加载事件。[时间线](../src/ui/timeline.rs) 合并连续片段，工具调用和结果按[过程模块](../src/flow/process.rs)的写法并成一行，点开看全文。`flow show RUN NODE --events` 可独立检查同一批事件。[进展模块](../src/flow/progress.rs) 给节点面板和 `flow show RUN NODE` 同一份进展：时间、任务清单（Claude 的 `TodoWrite`、Codex 的 `todo_list`，记为 `tasks` 事件）和这一步新增、修改的文件。文件按开始时的快照比对，被忽略的文件按写入时间认定，依赖和构建目录除外；读取只用私有索引的副本，不写任何索引。

[系统工具](../src/sys.rs) 负责创建 Git worktree。每次运行从产品 HEAD 建立 `weft/run-<编号>` 分支，`runs/<编号>/` 下保存需求、初始工作流、`product` 副本与 `steps` 文件。[代码快照](../src/flow/code.rs) 用独立 Git 索引和 `refs/weft/` 保留树。重跑前校验分支、工作副本和复用材料，恢复目标步骤前的代码与索引，保留此前产出，重新执行后续步骤。重跑起点之后 AI 做的计划版本一并撤回（保留记录），用户「应用到本次运行」的版本不撤。外部系统的变更无法由 Git 撤销。升级前的 `run_definitions` 在打开运行库时搬进 `revisions` 并删表。

`flow commit` 把停着的运行里现有的改动提交到运行分支（[手动提交](../src/flow/commit.rs)），在最后一步记 `committed` 事件（提交、之前的 HEAD 和暂存区）。`resume`、`decide` 和重跑继续前，HEAD 仍是这样的提交时退回到之前的 HEAD 和暂存区，文件不动，所以工作流自带的提交步骤照常有东西可提交，快照和还原也不必区别对待；继续运行后这个提交就不在运行分支上了。HEAD 是别的提交时不动它，按原有校验处理。

`flow edit --run` 改停着的运行的节点正文或需求（[手动修改](../src/flow/revise.rs)），持该运行的执行锁，不执行也不碰产品副本，返回生效要用的命令。正文记成一个来源为用户的计划版本，和「应用到本次运行」一样不随重跑撤回；不套用 AI 改计划的限制，只拒绝命令节点、共享角色节点和空正文。需求不覆写：依次另写 `requirement-2.md`、`requirement-3.md`，编号最大的是当前需求，读它只经 `requirement_file` 一处；已执行步骤记录的输入路径和指纹因此仍然有效，重跑校验照旧通过。`runs.requirement` 是当前需求的首行摘要，列表、详情和桌面显示它。

## 对话与提案

[对话存储](../src/flow/conversation.rs) 中每个对话有自己的编号和范围（建图，或工作流、运行号加节点 ID），同一范围可以有多个。打开旧库时，没有归属的消息按范围并入对话。删除只写标记：对话不再能读取、发送或应用提案，行仍保留。没有存模型或强度的对话跟随节点，建图对话用默认模型。节点对话不按首条消息起名：没有用户起的名字时，[对话业务层](../src/flow/chat.rs)读出时给节点标题（运行里的对话取该次运行的定义），旧版本存下的首条消息标题同样按未命名处理。

[对话业务层](../src/flow/chat.rs) 回复期间持有 `chats/<id>.lock` 文件锁，同一对话一次只回复一条，不同对话可同时回复。桌面端每条回复起一个 `weft-cli flow conversation send` 子进程。模型与节点一样有官方 CLI 的完整权限，定义的修改走结构化提案。每次发送都附带项目顶层结构、共享节点清单、工程里的工作流清单，以及“当前工作流”的完整定义和正文：建图对话是画布上打开的那条（`--workflow`），节点对话是节点所在的那条，另带该节点、上游材料和最近结果。系统提示里给出 `weft-cli` 的实际路径，预览、导出样例、试跑和共享节点由模型直接用命令做。

提问在请求模型前入库。执行器事件经[过程模块](../src/flow/process.rs)转成 `turn_events` 记录（相邻文本合并，参数和结果截断，交付回复的工具不记），同一模块生成对话、执行过程、节点卡片进度和 CLI 显示的行；回复写完后，最后一次工具调用之后的文本即回复本身，不再列出。停止通过 `chats/<id>.stop` 文件通知写回复的进程，它置取消标志、结束模型进程树并给这一轮记 `stopped`；失败的一轮连提问一起撤销。[Markdown 显示](../src/ui/markdown.rs)是对话、节点正文、需求以及点开的产出和材料共用的唯一实现。

- 新建和修改是同一种提案（[提案模块](../src/flow/proposal.rs)，`propose_workflow`）：模型交完整的 `workflow.json`，正文只交新增和改动的节点，改 ID 另给 `renames`。引擎据此拼出结果、做全部校验，算出按节点标题写的改动清单和完整差异。校验不过时把错误发回模型改一次，仍不过就用人话告诉用户，不生成提案。
- 提案记下基线指纹。应用时基线变过、提案已被替换或忽略都会拒绝；改 ID 时节点对话和画布位置跟着走。桌面端应用的修改记进该工作流的编辑会话，可以撤销。
- 旧版存下的节点提案（`propose_node`）仍能显示，只能忽略；旧版建图提案仍可应用。
- 写回源定义影响新运行。只应用到一次运行时，运行库记录有效定义并从该节点重跑，初始快照和源文件保持不变。

## 触发器

[触发器模块](../src/flow/trigger.rs) 管理规则、排队和常驻进程。规则只存本机运行库（`triggers`），带产品仓库、工作流、固定的需求文字，以及五段 cron 表达式（本机时间）或 webhook 口令，不写进工作流定义。开始运行仍走 `start_text` 的同一段代码，运行的来源记在 `run_origins`，`flow show`、`flow list --json` 和左栏的运行行读它。旧库只是多了几张表。

`flow trigger serve` 是常驻进程，同一运行库只有一个（`trigger.lock`）。它每秒两次匹配当前本机分钟，命中就入队（`trigger_queue`，每条规则最多一项）；`trigger-run.lock` 空着时起 `flow trigger dispatch` 子进程执行最早的一项，不等它。子进程在这次执行期间持有该锁，所以触发出来的运行一次一个，手动的运行不受它限制也不挡它。没被看到的分钟不补跑，时钟回拨重复的一小时不重复触发。没开始成运行的排队项丢掉，原因记在规则的 `last_error`，子进程的错误输出进 `trigger.log`。没有启用的规则且队列为空时进程退出。

[webhook 模块](../src/flow/webhook.rs) 是常驻进程的 HTTP 部分，只在有启用的 webhook 时监听 `127.0.0.1`（默认端口 8737，`flow trigger port` 改），端口被占记在 `trigger_server.error`，定时照常。唯一接口是 `POST /hooks/{编号}`，口令放在 `Authorization: Bearer`，固定时间比较；口令 32 字节随机，库里存明文，只在创建时输出。收下回 202（此时还没有运行号），口令错或缺、规则不存在或停用回 401，已有一个在排队回 429，另有 404、405、411、413、400。请求头上限 8 KiB，正文 64 KiB 且须为 UTF-8，整个请求限时 5 秒，同时最多 8 个连接。正文排在固定需求之后，用围栏括起并标明来自外部、不可信；节点有完整权限，标注只能降低提示注入的风险。外网访问由用户自己转发。

打开的桌面窗口每 10 秒查一次，需要而没有常驻进程时启动它；进程比窗口活得久。节点和对话里起的进程可能随它们结束被回收，所以 CLI 的 `add` 和 `enable` 不启动它。常驻进程占着 `weft-cli`，`build.ps1` 构建前先 `flow trigger stop`。

## 验证入口

`./build.ps1` 构建发布程序，`./build.ps1 -Test` 跑完整离线套件。[集成测试](../tests/flow.rs) 使用临时 Git 仓库、回环模型与模拟官方 CLI，断言三家的启动参数。[官方 CLI 实测](../tests/real_cli/mod.rs) 是忽略测试，按需运行 `cargo test --release --test flow -- --ignored real_cli::claude`（或 `real_cli::codex`），分三类，只有第一类能写进实测记录：

- **实测**：订阅账号跑终端与目录外写入、对话里运行命令、停止和小工作流。启动前清掉会改变登录方式的继承变量并确认是订阅登录；遇限流即停。
- **模拟**（`_simulated_`）：真实 CLI、假登录或空的隔离登录目录，请求指向本机假服务，验证限流、登录过期的识别，以及用户或产品的 CLI 设置改不了请求去向。假服务同时充当代理并记录请求。
- **未登录**（`_not_logged_in`）：真实 CLI 加空目录，验证提示 `auth login`，不等于登录过期。

桌面测试覆盖双主题、画布布局、工作区刷新、审批、对话预览、多对话和面板布局；点击与键盘操作通过[事件注入](../src/ui/probe.rs)走通，不操作真实鼠标。真实 OAuth 请求另行验证，使用 `flow show` 检查节点状态、事件和产出，使用 Git 审阅运行分支。
