# Weft

**[产品设计](docs/product-design.md) · 人给目标，AI 根据结果调整计划，人随时从图上看懂进展。** 自主改图是设计目标。当前版本由 AI 提出修改，人确认后应用。

Weft 是 Windows 原生工作流工作台。你可以在 Git 仓库中通过对话建图、点击节点修改流程、观察每轮工具调用，并在独立工作副本里运行、审批和重跑。桌面端和 `weft-cli` 使用同一个 Rust 引擎。

[当前架构](docs/architecture.md)说明已实现的行为。[整体架构与工作线规划（讨论稿）](docs/weft-roadmap.md)梳理角色节点、知识库、工具与工作流的关系，[版本计划](docs/version-plan.md)说明接下来做什么，[分阶段开发计划与进度](docs/development-plan.md)记录实施阶段、架构决策与交付台账。

## 构建与启动

准备 Git、Rust stable（支持 2024 edition）和 Node.js 22.19+。模型节点默认由官方 Claude Code 和 Codex CLI 执行；离线假模型测试和过渡期的 `"executor": "pi"` 仍需要 Pi 1.6.1。推荐按以下方式安装到 Weft 的本地运行时目录。

```powershell
npm.cmd install --prefix "$env:LOCALAPPDATA\Weft\runtime" @anthropic-ai/claude-code @openai/codex @earendil-works/pi-coding-agent@1.6.1
./build.ps1
./build.ps1 -Test
$cli = './target/release/weft-cli.exe'
& $cli --version
& $cli --help
./target/release/weft.exe .
```

首次安装依赖可能需要联网。离线模型测试使用回环服务器和模拟客户端，无需真实订阅。桌面程序与同版本的 `weft-cli.exe` 要放在一起。开发时可用 `./dev.ps1 -Build` 启动预览副本，避免占用发布文件。

打开至少有一次提交的本地 Git 仓库。省略路径时先尝试当前目录，也可在欢迎页打开最近项目。

## 连接订阅账号

在顶栏「连接」中选择账号并登录，在独立终端和浏览器中完成 OAuth 后返回复检。只需连接本次使用的提供方。不要配置付费 API Key。

| 账号 | 执行路径 | 工作流模型示例 |
| --- | --- | --- |
| Claude | Claude Code CLI 的 claude.ai 订阅 OAuth | `anthropic/claude-opus-5-6` |
| GPT | Codex CLI 的 ChatGPT OAuth | `openai-codex/gpt-6.2-sol` |
| Gemini | Antigravity CLI 的 Google OAuth | `google/gemini-4-neon-low` |

**官方 CLI 以完整权限运行。** 节点、对话和试跑里的 agent 能用终端、联网、读写本机任意路径，也能用子代理、MCP、技能、插件和你自己的 CLI 设置，不会逐项询问。对话直接在你的项目目录里运行。只运行可信的工作流和需求。工作流的 `commands` 是写进提示词的项目常用命令，agent 也可以运行别的命令；`writes` 表示这一步交付代码改动（`changes`）。没声明 `writes` 的节点改了产品文件时，改动保留，步骤事件里记 `unexpected_changes`。人工确认、用量和回边上限、停止与超时照旧。订阅计费保护也照旧：API Key 等变量被清除，Claude 和 Codex 设置里改端点或提供方的项不生效，Claude 开始使用额外用量即中断。为了让每一步只看交给它的材料，`CLAUDE.md`、`AGENTS.md` 和自动记忆不自动注入，agent 可以自己读。过渡期的 `pi` 执行器仍按节点声明限制工具。`auth status` 和 `flow check` 中的能力状态只在 `src/runtime/verified.json` 有本机 CLI 版本的真实账号记录时才显示「已实测」，否则显示「待验证」。

Gemini 还需要支持 `login --status` 的 Antigravity CLI 1.5.32 或更高版本。可使用 PATH 上的 `agy`、`%LOCALAPPDATA%\agy\bin\agy.exe` 或 `%LOCALAPPDATA%\Weft\runtime\antigravity\antigravity.exe`。模型 ID 以该账号的 `agy models` 输出为准；模型选择器去掉其中的强度后缀，强度单独选。带后缀的 ID 仍可用，强度固定为后缀那一档。

```powershell
& $cli --project . --json auth status
& $cli auth login claude
& $cli auth login gpt
& $cli auth login gemini
```

已实测的范围（2026-12-22）：Claude Code 2.1.332 和 Codex CLI 0.172.0 的文本、工具、终端命令、交付、取消和用量；Antigravity CLI 1.6.2 的文本、工具、终端命令、交付和用量（取消没验）。限流、登录过期和 Claude 的额外用量熔断只做过模拟或脚本测试，显示待验证；Codex 不提供额度信号，额外用量显示未支持。CLI 版本一变，记录即失效。

重跑真实账号测试（默认忽略，需要订阅登录并消耗额度；一次只跑一家）：

```powershell
cargo test --release --test flow -- --ignored real_cli::claude
cargo test --release --test flow -- --ignored real_cli::codex
```

其中 `_simulated_`（真实 CLI 对本机假服务）和 `_not_logged_in` 不耗额度。通过后把版本、日期、通过项和测试名写入 `src/runtime/verified.json`，重新构建。

## 推理强度

对话输入区和节点面板用同一个控件：一个按 Claude、GPT、Gemini 分组的模型下拉，旁边选强度（模型只有一档时不显示）；CLI 的 `flow edit`、`flow chat`、`flow architect`、`flow try` 用 `--effort LEVEL`。可选值随模型而定：

| 模型 | 可选值 |
| --- | --- |
| Claude | `low` `medium` `high` `xhigh` `max`；Opus / Sonnet 4.6 没有 `xhigh`；Haiku 4.5 及更早的模型只有 `off` |
| GPT（Codex） | `low` `medium` `high` `xhigh` `max` |
| Gemini（Antigravity） | 按模型族给 `low` 到 `high` 或 `xhigh`；带后缀的 ID 固定为后缀值；Orchestrator 只有 `off` |

Claude 的模型列表以官方 CLI 启动时报告的账号可用模型为准（不调用模型），另加订阅可用但 CLI 还没列出的 `claude-opus-5-6` 和 `claude-sonnet-5-6`；查询失败时用内置列表。没人选过模型的新对话和新建工作流用 `anthropic/claude-opus-5-6`。

`off` 表示不传参数，沿用客户端自己的设置。省略 `--effort` 时：`edit` 和 `try` 保留原值，节点对话跟随节点（换了不支持该强度的模型时取默认值），建图对话用 `medium`。换模型不会改写已保存的强度；不受支持时 `flow check` 和界面会指出，改选后才能运行。

## Codex 服务档

由 Codex 运行的模型可以选服务档：`follow`（默认，跟随我的设置）、`standard`（普通）、`fast`（快速）。跟随时不给 Codex 传参数；普通和快速盖过你在 Codex 里的设置。CLI 的 `flow edit`、`flow chat`、`flow architect`、`flow conversation new|send`、`flow try` 用 `--service-tier`；节点定义和工作流默认配置写在 `workflow.json` 的 `agent.service_tier`，跟随时不写。界面暂无选择框。

省略时 `edit` 和 `try` 保留原值，对话先用自己记住的值，节点对话再跟随节点。其他模型设 `standard` 或 `fast` 会报错；只换模型而新模型不由 Codex 运行时自动回到跟随。Codex 模型不支持快速档时照常按普通档运行，并在步骤事件和进度、对话回复或试跑结果里注明。旧版 Weft 读不了带 `service_tier` 的定义、运行快照和试跑样例。

`ready` 表示通过凭据检查。模型可用性和剩余额度仍以实际请求为准。若出现 HTTP 429，查看节点「执行过程」中的错误，等额度恢复后再继续。模型进程和工作流命令拿不到能改走按量计费或别的服务商的环境变量（密钥、令牌、服务商开关、接口地址），Claude 报告额外用量时默认中断。用量和估算费用供排查，实际扣费以提供方为准。

## 从画布开始

窗口分三栏。左栏按最近工程列出对话，可新建、切换、改名和删除（行尾「…」或右键），下面是「等我处理」。中间是当前对话。右侧面板是画布，顶部切换工作流和运行，可以停靠在对话右侧、占满主区或收起，状态和宽度重启后保留。设置菜单只有主题。

一个工程可以有多个对话，也可以同时回复。删除只是从列表移除，内容仍留在本机运行库；回复中的对话不能删。

发消息按 Enter，Shift+Enter 换行，输入法选词的 Enter 不发送。回复和节点正文按 Markdown 排版并全文显示，代码块可一键复制。回复期间按发生顺序列出模型的中间说明和工具调用（一行一条，点开看参数和结果），回复写完后收成「用了 N 次工具」，点开仍可看，重启后保留。此时发送按钮变成停止按钮，Esc 也能停：模型进程树结束，你的消息和已有过程留下并标「已停止」，之后接着说即可。

1. **说话建图和改图。** 直接在对话里说要什么：“帮我做一个写周报的流程”“验收不过最多打回 3 次”“实现那步换成 Codex”“在构建后面加一步截图检查”。对话知道画布上打开的是哪条工作流，自己判断是改它还是新建。回复带提案时，卡片按节点标题逐条列出改了什么（完整差异折叠在下面），画布同时预览改后的样子；点「应用」生效，点「忽略」放弃。改现有工作流可以按 Ctrl+Z 撤销（节点对话的归属不随撤销退回）；新建保存到 `workflows/<name>/`，不会覆盖同名目录。应用前会核对定义没在别处变过，变过就请你让它重新提。面板顶部的选择器用于切换工作流和运行、打开外部共享目录；其中的「新建工作流」开一个新对话，由你说想要什么。
2. **微调节点。** 单击画布节点，详情区显示它做什么、做得怎样（见下节），中间的对话不变；点「就此节点对话」打开该节点的对话：标题默认就是节点标题（改名后用新名字），下面一行写明工作流、节点 ID 和定义或运行号，输入框上方的「正在讨论节点」标记点一下在画布上定位该节点，旁边的 × 回到之前的对话，画布上该节点带对话记号。对话可以选模型和强度，模型浏览项目，参考上游产出、运行结果和日志。它的提案和上面是同一种；从运行里打开的节点对话还可以「只用于这次并重跑」。选择对话模型本身不会修改节点。
3. **运行与审批。** 在面板的画布底部填写需求，按 Enter 执行（Shift+Enter 换行；面板停靠且选中节点或连线时不显示输入框，按 Esc 取消选中）。运行里的节点依次显示产出、收到的材料和执行过程（事件、工具调用），正文折叠在最下面；点开产出和材料，文本按 Markdown 排版，代码差异和日志保持等宽，差异按增删上色。点「等我处理」中的待办查看材料，人工节点由你在详情区底部通过或打回：通过时框里的文字是后续步骤要遵守的补充要求（可留空），打回时是修改意见（必填）。关闭桌面窗口不会停止后台运行和回复。
4. **审阅结果。** 运行从产品仓库 HEAD 开始，未提交的产品改动不会带入。产物留在独立工作副本中。含提交步骤的工作流将成果提交到 `weft/run-<编号>`，审阅后再合并。运行前确保你信任工作流中的命令。

拖动画布空白处平移，滚轮围绕指针缩放，双击节点或按 Ctrl+0 聚焦。Ctrl+B 切换左栏，Ctrl+J 打开或收起右侧面板。顶栏中间切换工程。

## 直接编辑工作流

在定义视图里直接改画布；运行视图只读（仍可移动节点），提案确认保存后才能改。

| 操作 | 结果 |
| --- | --- |
| 右键空白处，或工具栏「+ 节点」 | 新建 AI 步骤、人工确认，或不需要另填内容的共享节点；菜单里还有自动排列 |
| 拖节点 | 摆放位置 |
| 从节点底部端口拖到另一个节点 | 连线，自动选用上游的产出；拖向上游则建打回线（失败回边）。缩放低于 0.5 时没有端口，用节点菜单「连线到」 |
| 右键节点 | 就此节点对话、改标题、连线到、复制、删除 |
| 单击线 / 右键线 | 查看从哪到哪、传什么，可删除 / 删除、改类型 |
| Delete | 删除选中的节点或线 |
| Ctrl+Z，Ctrl+Y 或 Ctrl+Shift+Z | 撤销、重做（标题框里只撤销文字） |
| 双击节点、F 或 Ctrl+0 | 聚焦 |
| Esc | 取消拖动、连线或改标题，取消选中 |

节点面板里能选的只有 AI 步骤的模型和强度，选了就是给这个节点单独设。下面是正文全文；命令节点显示它会运行的命令，人工节点显示要确认什么、看哪些材料。其他设置通过对话修改，或用下面的 `flow` 命令。

每次改动直接存盘。会让定义不完整或让图出错的改动（删掉别的节点还要用的节点、成环等）直接拒绝，磁盘不变。

撤销按工作流分别记录，关窗即清空；重新读取时发现文件被别处改过也会清空。节点位置单独存在工作流目录的 `layout.json`，不改定义，也不进运行快照；「自动排列」清除它。

## 用 Weft 开发自身

[weft-dev](workflows/weft-dev/workflow.json) 依次执行方案、人工确认、实现、构建和测试、验收、提交。每个 Agent 节点为纯单 Loop 执行，默认使用 Claude，也可为不同节点选择不同订阅模型。工作流由 `workflow.json` 和 `nodes/<id>.md` 组成，`reads` 声明输入并形成连线，`on_fail` 指定打回目标与次数，节点级 `agent` 整组覆盖默认配置。

```powershell
& $cli --project . --json flow workflows
& $cli --project . --json flow check workflows/weft-dev --product .
& $cli --project . --json flow start workflows/weft-dev --product . --requirement 需求.md
& $cli --project . --json flow todo
```

`--requirement -` 可从标准输入读取。运行退出码 0 表示完成，1 表示失败或停止，3 表示需要处理。查看 `flow todo` 指示的材料，在桌面处理审批，或由审批人使用 `flow decide RUN pass|reject [--note TEXT] [--constraints TEXT]`（通过时用 `--constraints` 写入实现与验收共同核对的生效约束，普通备注写 `--note` 不参与验收判定；打回时必填 `--note`）。以下示例中的数字要换成实际返回的运行号。执行前逐条选择适用的命令。

```powershell
& $cli --project . --json flow list
& $cli --project . --json flow show 1
& $cli --project . --json flow show 1 implement --events
& $cli --project . --json flow stop 1
& $cli --project . --json flow resume 1
& $cli --project . --json flow rerun 1 implement
```

多个运行可以同时执行，同一个运行同一时间只由一个进程执行或修改。同一工作流和产品的运行同时执行时，后来的换用带 `-2`、`-3` 后缀的构建缓存目录，第一次要冷编译并多占磁盘。中断后可继续：Claude 和 Codex 的模型步骤在原来的会话里接着做，不从头来；命令步骤重新执行，写在运行副本里的文件都还在。重跑会还原运行分支、暂存区和工作副本，复用目标步骤之前的产出，再顺序执行该节点及后续步骤。旧记录保留，外部副作用无法撤销。不要在运行副本里混入手工修改。

运行停在提交步骤之前时，改动只在运行副本里。`flow commit RUN [--message TEXT]` 把现有改动提交到它的运行分支，被 git 忽略的文件除外；没有改动时不提交，运行正在执行时拒绝。提交身份和钩子用你的 git 配置。

```powershell
& $cli --project . --json flow commit 1 --message '先保存这一版'
```

这个提交只在运行停着时留在分支上。继续运行（`resume`、`decide`、`rerun`）后它会从运行分支上退回，改动仍在副本里，由工作流自己的提交步骤提交；工作流没有提交步骤时，跑完后再执行一次 `flow commit`。

停着的运行可以直接改某个节点的正文或本次的需求，再从受影响的那一步接着跑，不用新开运行。只改这次运行，源工作流不变；运行正在执行时拒绝。

```powershell
& $cli --project . --json flow edit implement --run 1 --body 新正文.md
& $cli --project . --json flow edit --run 1 --requirement 新需求.md
```

这两条命令只做修改，不执行。输出的 `next` 是让改动生效要用的命令：节点执行过给 `flow rerun`，还没执行过给 `flow resume`（停在人工确认时给 `flow decide`）。改需求时给出最早读过需求的节点；清单循环里已做完的项不会重做。需求是整篇替换，`-` 从标准输入读取，旧文本留在 `runs\<编号>\requirement*.md`。改过的正文记成一个计划版本，用 `flow versions` 查看。命令节点和引用共享角色的节点不能改正文。

## 对话与定义的命令行接口

```powershell
& $cli --project . --json flow architect --model google/gemini-4-neon --effort high --message '设计三步检查流程，先和我确认需求'
& $cli --project . --json flow chat workflows/weft-dev implement --run 1 --model openai-codex/gpt-6.2-sol --message '解释上次失败原因，提出节点修改建议'
```

`architect` 和 `chat` 接着该范围最近的对话，没有则新建。对话里存过模型后可省略 `--model`。`architect` 和建图对话的 `conversation send` 用 `--workflow DIR` 指定正在看的工作流，提案就能直接修改它（桌面端自动传画布上的那条）。要指定对话时用下面的命令：

```powershell
& $cli --project . --json flow conversations
& $cli --project . --json flow conversation new --title '登录页验证码' --model anthropic/claude-opus-5-6
& $cli --project . --json flow conversation send 1 --message '继续'
& $cli --project . --json flow conversation stop 1
& $cli --project . --json flow conversation rename 1 '验证码'
& $cli --project . --json flow conversation delete 1
```

`conversations --all` 列出所有工程的对话；`conversation new WORKFLOW NODE [--run RUN]` 建节点对话。`conversation send` 省略 `--model` 时依次用对话里存的、节点的、默认的 `anthropic/claude-opus-5-6`。

`conversation send` 回复时把每次工具调用逐行写到标准错误，结果里的 `process` 是整个过程；`flow messages --conversation ID` 在提问的那条消息上带 `process`，被停止的另带 `stopped`。`conversation stop` 让正在写回复的进程（桌面端起的也一样）结束模型并保留过程，等它停下才返回。

对话返回的 `id` 是助手消息号，`conversation` 是对话号。只有待处理提案可以应用。同一提案的三种处理方式互斥。

| 命令 | 作用 |
| --- | --- |
| `flow apply ID workflow` | 保存工作流，供新运行使用 |
| `flow apply ID rerun` | 仅替换指定运行的有效定义并局部重跑，保留源文件和初始快照 |
| `flow apply ID ignore` | 忽略提案，之后不可再应用 |

`flow workflows` 列出工程工作流；`flow roles` 列出 `roles/` 下的共享角色、版本及引用它的工作流；`flow extract-role DIR NODE --as ROLE_ID` 可从已有内嵌节点提取共享角色。`flow view DIR` 导出 `workflow`、`bodies` 和推导的 `edges`，移动过节点时另有 `layout`（节点 ID 到坐标）。`flow preview DIR NODE [--run RUN]` 展开预览实际送入模型的三层上下文（引擎约束、角色正文、输入绑定）且不调用模型。`flow export-case RUN NODE --out DIR` 从指定步骤导出含步骤前代码快照、输入原件指纹与基准产出的可复验样例目录；`flow try --case DIR [--body FILE] [--model PROVIDER/MODEL] [--effort LEVEL]` 在临时隔离目录单变量独立试跑并输出基准对比报告，强制禁写与禁用提交类副作用命令，不触碰原运行。`flow save FILE` 校验后保存至项目工作流目录，用 `--dir PATH` 指定原目录或共享目录。`flow edit DIR NODE` 支持 `--body FILE`、`--model PROVIDER/MODEL` 和 `--effort LEVEL`。

`flow node add|remove|detach-role|connect|disconnect|on-fail` 增删节点和连线。`flow node rename WORKFLOW ID NEW_ID` 改节点 ID，引用、位置和节点对话跟随；`flow node copy WORKFLOW ID NEW_ID` 复制节点；`flow node move WORKFLOW ID X Y` 设置画布位置，`flow layout clear WORKFLOW` 清除全部位置。

`flow messages SCOPE [--append FILE]` 读写该范围最近对话的历史（`flow messages --conversation ID` 指定对话），文件为 UTF-8 JSON。建图范围示例为 `{"scope":"architect","project":"."}`，节点范围示例为 `{"scope":"node","project":".","workflow":"workflows/weft-dev","node_id":"implement","run_id":1}`。省略 `run_id` 时单独保存。手动追加的记录不能用作可执行提案。

## 定时和 webhook

除了手动开始，工作流可以按时间开始，或在收到本机 HTTP 请求时开始。可以在对话里直接说什么时候跑，也可以用命令：

```powershell
& $cli --project . flow trigger add workflows/weft-dev --product . --requirement 需求.md --cron '0 9 * * 1-5' --name 每日检查
& $cli --project . flow trigger add workflows/weft-dev --product . --requirement 需求.md --webhook --name 来单
& $cli --project . flow trigger list
```

`trigger list` 列出触发器、上次没能开始的原因，以及后台进程和监听的状态。`trigger enable|disable|delete ID` 启用、停用或删除，`trigger fire ID` 立即试一次，`trigger port [N]` 查看或设置 webhook 端口（默认 8737）。触发器只存在本机运行库，不写进工作流定义。

- 触发由后台进程负责。有启用的触发器时，打开的 Weft 窗口会启动它，关掉窗口后它继续运行。重启电脑后要打开一次 Weft 才恢复。
- 要停掉某条触发器，用 `trigger disable ID`。`trigger stop` 停掉整个后台进程，但窗口开着时约 10 秒后会重新启动它。`./build.ps1` 构建前也会停掉它。
- `--cron` 是五段表达式（分 时 日 月 周），按本机时间。后台进程没开或电脑休眠时错过的不补跑。
- 触发出来的运行一次执行一个，撞上会排队，每条触发器最多排一个。手动开始的运行和它们互不阻塞。
- 含人工确认的工作流每次触发都会新建一个运行，不处理会越积越多。

webhook 的编号和口令由 `add` 输出。口令只显示这一次，忘了就删掉重建；在对话里创建时，它会留在那条对话记录里。发请求：

```powershell
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:8737/hooks/1 -Headers @{Authorization='Bearer 换成口令'} -ContentType 'text/plain; charset=utf-8' -Body '订单 42'
```

`charset=utf-8` 不能省，否则 Windows PowerShell 5.1 会把中文变成问号。正文附在固定需求后面，并标明来自外部。

| 状态 | 含义 |
| --- | --- |
| 202 | 已排队 |
| 401 | 口令错或没带，触发器不存在或已停用 |
| 429 | 已有一个在排队，本次没有收下 |
| 404 / 405 | 路径不对 / 不是 POST |
| 411 / 413 / 400 | 没有 `Content-Length` / 正文超过 64 KiB / 请求不完整或不是 UTF-8 |

没有启用的 webhook 时不监听端口。只接收本机请求，外网访问要自己做转发；只会给正文签名的服务（如 GitHub 自带的 webhook）需要在转发时补上口令。节点有完整权限，正文即使标明来自外部仍可能左右 AI，不要转发陌生人能写的内容。

## 本地数据与诊断

运行记录和对话在 `%LOCALAPPDATA%\Weft\flow.sqlite`，工作副本与步骤文件在 `runs\<编号>\`，构建缓存位于 `cache`。记录可能含代码和日志，按项目敏感数据保管。工作流源文件随仓库进行 Git 版本管理。

不同版本的 Weft 不要同时用同一个运行库，否则会把对方正在执行的运行当成中断。升级前先等运行停下，关掉旧窗口，用旧版执行 `flow trigger stop` 停掉常驻进程。

桌面打开同一工程时，使用 `& $cli --project . --json view` 查询画布，用 `focus implement` 聚焦节点，用 `fit` 显示全图。更多实现细节见[架构文档](docs/architecture.md)和[开发约定](AGENTS.md)。

## 用命令测试界面

测试界面一律用 `weft-cli` 和测试窗口，不碰鼠标键盘。测试窗口开在屏幕外、不抢焦点，数据全部在 `WEFT_FLOW_HOME` 指定的临时目录，官方 CLI 的登录和运行时照常可用。

```powershell
$env:WEFT_FLOW_HOME = "$env:TEMP\weft-ui-test"
.\target\release\weft.exe --background <Git 工程>
.\target\release\weft-cli.exe --project <Git 工程> snapshot
```

在同一环境下用 `snapshot` 取编号和文字，再用 `click`、`type`、`key`、`scroll`、`drag` 操作，用 `screenshot FILE` 存图（参数见 `--help`）。输入直接注入窗口内部。这些命令也能驱动已打开的普通窗口，期间不要同时操作它。系统文件对话框在命令操作下不会弹出。
