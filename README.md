# PiNode

Windows 原生 Rust 游戏开发工作台。双击 `target/release/pinode.exe` 进入上次打开的工程，首次启动会打开演示工程。可通过「打开工程」切换项目，也可以把工程目录作为启动参数。工程需至少有一次 Git 提交。

首次使用 GPT 订阅时，从顶部「连接」点击「在 Pi 中登录 ChatGPT」，在 Pi 打开的授权流程中完成登录。回到「连接」即可查看授权状态。

## 首次打开已有工程

如果工程图为空，PiNode 会在后台扫描本地工作区并保存初始图。模块之间的虚线箭头从使用方指向被引用方。选中一个模块，切到右侧「模块详情」即可在「建图依据」查看文档位置、部分源码路径、主要类型和引用行。扫描结果和手写的模块约束分开保存。建图不会运行项目代码、调用模型、上传文件或自动新建 Issue。

建议在 [架构文档](docs/architecture.md) 中用二级标题写模块名，在下面写职责和相对仓库根目录的源码路径。比如在 `docs/architecture.md` 中写一节 `## 背包`，正文写“管理道具容量。入口 `src/bag.rs`。” 同一节可以列出多个文件或目录。缺少文档时根据源码目录、文件名和类型推断，只有文档时从有说明的章节起步。两者都无法识别时保留空图。

重新打开已有图会沿用原有布局和历史。点左侧「扫描补全工程图」可更新来源、补入新模块和引用。补全保留手工约束、节点位置及历史连线，过时的模块和依赖需要自行核对。引用来自静态匹配，可能漏掉动态调用，也可能误判同名类型。

扫描范围包括 Git 已跟踪的文件及未忽略的新文件，跳过常见构建产物、测试和第三方目录。优先读取架构与设计文档、README 和文档目录，最多 48 份文档、4,000 个源码文件、32 MiB。每份文档最多读前 256 KiB，每个源文件最多读前 96 KiB。首图最多展示 24 个推断模块。

```powershell
$cli = './target/release/pinode-cli.exe'
& $cli --project . init --preview  # 只读预览，查看拟生成的模块与引用
& $cli --project . init            # 补全并保存
& $cli --project . open            # 无窗口打开，空图会自动初始化
& $cli --project . graph           # 查看已保存的图，不触发扫描
& $cli --project . show 1          # 按实际节点 ID 查看依据
```

## 模块 Issue 看板

单击画布或左侧导航中的模块，右侧默认打开「Issue 看板」。看板按验收状态分组，已交付的排在最后。点击卡片进入对应版本，查看记录、修改或复验。从版本详情点击 Issue 编号可回到所属模块并高亮该卡片。

模块卡片显示已交付 Issue 数和总数。没有建单的版本不计入。展开模块只展示普通任务和执行分支，Issue 不再单独占用画布位置。切到「模块详情」可新建普通任务、编辑模块约束或调整依赖。

## 用 PiNode 开发自身

在仓库根目录运行 `./dev.ps1 -Build`，会编译并用 `target/preview` 下的副本打开这个仓库。这样 Windows 上运行中的窗口不会占用发布文件。已有构建时可用 `./dev.ps1`。要体验新编译的桌面功能，关闭旧预览，再运行 `./dev.ps1 -Build`。

打开左上角「版本计划」。每个版本描述一个用户可验证的行为，关联一个功能节点和一个**预先编写的 Rust 单元测试**。按希望交付的顺序添加目标，远期目标可以稍后再加。模块名完全匹配时复用已有节点。首次使用可选 `cycle::tests::progress` 验证交付计数。

1. 点「检查并推进」。引擎按顺序在当前工作区运行 `cargo test --release --offline --locked --lib --bins -- <完整测试名> --exact --color never`。使用本机已有依赖和 Cargo.lock。集成测试和文档测试不在该命令范围内。
2. 已满足就保留证据并继续。目标测试明确失败才建 Issue，多次复验沿用同一张。测试名错误、编译失败或运行环境有问题都会暂停，不会误报为功能缺陷。可在建单前更正测试名。
3. 对待修改项选择「用 Pi 修改并复验」或「选择本地补丁」，也可以在编辑器修改后再检查。Pi 需要登录，会收到目标、模块约定、近期交付摘要和测试失败记录。每次调用使用新会话。补丁采用 Git 统一差异格式。**两种执行方式都直接作用于当前工作目录**，包含未提交文件，不自动提交或推送。仅运行可信测试和补丁，检查改动时也要核对验收测试本身。中断后先检查工作区再复验，不自动重放写入。
4. 验收通过后自动检查下一版，遇到需要修改的版本会等待选择执行方式。预先勾选「通过后等我体验」的版本还需要体验确认。工作区改变时先复验。后移版本需要记录原因并自行确认后续目标能独立交付。

计划、运行记录和验收日志保存在本机 Git 公共目录的 `pinode-v1/graph.sqlite`。从版本详情可定位工程图中的模块和 Issue。版本记录表示该次测试时的结果，工作区指纹不保存文件内容。跨版本、跨模块的完整回归仍需执行 `./build.ps1 -Test`。下面的分叉画布仍使用独立 Git 副本，未提交的自身改动只在「版本计划」中可见。

桌面与 CLI 共享同一份计划。命令行示例中的「检查」会实际运行测试，`status` 只读计划。使用具体版本编号执行 `loop patch ID FILE`、`loop pi ID` 或 `loop confirm ID`。检查遇到失败或阻塞时返回非零退出码。

```powershell
$cli = './target/release/pinode-cli.exe'
& $cli --project . loop status
& $cli --project . loop add '版本计划' '查看已交付版本数量' 'cycle::tests::progress'
& $cli --project . loop check
& $cli --project . --json loop status
```

## 体验一次分叉

1. 在画布上选中「比较两种重击停顿」。如果「战斗系统」的子节点已收起，先点模块卡片上的「+」。在左侧输入「读取 src/lib.rs，告诉我重击停顿几帧」，保留默认的「Pi · GPT 订阅（本地会话）」，点击「创建并执行」。
2. 选中已完成的执行轮次，点「继续从此节点派生」。确认输入框上方显示的起点编号，先执行「把重击停顿改为 6 帧」，等完成后从同一起点执行「把重击停顿改为 8 帧」。两条分支保留在同一张画布上。完成后可以取消固定起点。
3. 在一个方案上点「设为比较起点」，选中另一方案，再点「查看版本差异」。若要验证某个方案，从对应节点选择「运行 Rust 测试 · 本地」。测试结果会保存在新节点中。
4. 在成功轮次展开「保存执行结论」，选择「本任务」或「整个模块」。后续轮次的「查看本轮上下文」列出实际传入的分支历史、结论和约束，点击来源可定位到画布中的节点。

单击卡片打开详情，卡片上的「+」和「−」展开或折叠子节点。拖动模块卡片可以调整架构布局。拖动空白平移，滚轮缩放。左侧详情中的祖先链接可以定位到对应节点。

画布工具栏提供「总览全部节点」与「聚焦选中节点」。缩小时节点自动简化为短标题，双击节点或按 `Ctrl+0` 回到 100% 阅读大小。右侧详情可拖动边界调整宽度；窄窗口中导航与详情共用侧栏空间。`Ctrl+B` 切换工程导航，`Ctrl+J` 切换详情，`Ctrl+Enter` 执行当前输入。执行详情先显示结果，测试日志可展开或复制；「更多」中可以设置比较起点、打开工作副本。

每轮从派生起点对应的 Git 提交创建独立工作副本。模块下新建任务时以当前 HEAD 为基准，子任务继承上级任务的基准。使用「手动修改 · 本地」可以在编辑器里修改工作副本，回到 PiNode 保存快照。集成改动时，可在自己的开发分支按顺序挑选所需提交。

## 每轮工具

- 「网页读取 · HTTP」保存正文和页面来源。
- 「MCP 工具 · 本地 stdio」使用指定的服务程序。填写工具名称和 JSON 参数即可调用，留空工具名称可查看服务提供的工具。
- 「Blender · 导出 GLB」读取本轮工作副本内的 `.blend`，导出 `.glb`，并在执行轮次中显示生成的预览和产物。

也可以在 Pi 执行轮次中通过「授权 Pi 调用一次工具（可选）」选定其中一项并填写参数。MCP 需要指定工具名，Blender 需要填写可执行文件的完整路径。工具结果和来源记录保存在该轮详情中。

## 执行器与额度

| 执行器 | 设置 |
|---|---|
| Pi · GPT 订阅（本地会话） | Pi 通过 ChatGPT 登录调用 OpenAI Responses，模型为 `openai/gpt-6.2-sol`。PiNode 从所选分支组装上下文，Pi 在本机执行工具。每个 Turn 启动独立的 `pi --mode rpc --no-session`，回复、分叉和快照保存在本地工程中。该入口要求 Pi 自己的 OpenAI 订阅授权。 |
| Antigravity · Google 账号 | 选择该入口后，点击「打开官方登录」，按官方终端提示登录个人 Google 账号。随后在 Task 内发起交互，模型和可用额度取决于 Google 账号。操作需要授权时，节点窗口显示工具请求和可选决定。 |
| Pi · 自选模型 | 模型字段接受 `provider/model`，额度取决于该 provider 在 Pi 中配置的认证。Pi 加载自身的扩展和 MCP 配置。 |
| Claude Code | 通过官方客户端执行，登录按钮启动其官方流程。先检查订阅登录身份，再发起请求。也可以在 Pi 中自行配置调用官方客户端的兼容扩展。 |
| Gemini CLI | 使用 Google AI Studio 的 `GEMINI_API_KEY` 环境变量。设置后重启应用。PiNode 为这个 CLI 单独指定 API key 认证配置，按 Gemini API 账户配额计量。 |
| 本地 | 手动修改和 Rust 测试均可离线使用；测试项目如有未缓存依赖，Cargo 可能需要联网。 |

### Google AI Pro 与 Antigravity

Google AI Pro 可以为交互式 Antigravity 编码会话提供套餐额度。Google 支持编辑器通过 ACP 启动官方 Agent，由 Google 客户端完成登录、模型调用和工具执行，编辑器展示回复、文件差异和权限请求。Google 对以个人订阅为第三方 Agent 提供模型后端另有限制。[官方 ACP 文档](https://antigravity.google/docs/ide/extensions/acp/) · [Google 对两种集成方式的说明](https://discuss.ai.google.dev/t/an-acp-service-compliance-question/200200/2)

Pi 社区的 `pi-antigravity-acp-provider` 把官方 ACP 运行时注册成 Pi provider，并桥接 Pi 工具。`@specode/pi-antigravity` 则由 Pi 管理凭据并直接请求 Google 的 Cloud Code 端点。这两条社区路线的实现和支持范围不同。[ACP 插件](https://github.com/zacbemis/pi-antigravity-acp-provider) · [HTTP 插件](https://github.com/specode/pi-antigravity)

PiNode 作为 ACP 编辑器直接启动官方 Antigravity CLI。每轮由用户从 Task 或已有 Turn 发起，分配独立工作副本，并在新 ACP 会话中传入所选分支的上下文。回复、工具记录和 Git 快照关联到本轮。登录和运行共用本机的 PiNode 专属 Google 配置目录。使用个人套餐时选「Antigravity · Google 账号」，使用开发者 API 额度时选「Gemini CLI · API key」。

本机构建已准备好 Pi、Claude Code 和 Gemini CLI。迁移到另一台 Windows x64 机器时，先安装 Git 和 Node 22.19+，然后运行以下命令安装执行器。

```powershell
npm.cmd install --prefix "$env:LOCALAPPDATA\PiNode\runtime" @earendil-works/pi-coding-agent@1.6.1 @google/gemini-cli@0.71.1 @anthropic-ai/claude-code@2.1.332
```

PiNode 会查找该目录的客户端，或查找 PATH 上的相应可执行文件。

本机已安装并验证官方 Antigravity CLI 1.5.18。迁移时可从 [Google 官方发布页](https://github.com/google-antigravity/antigravity-cli/releases) 下载 Windows x64 版本，将 `antigravity.exe` 放到 `%LOCALAPPDATA%\PiNode\runtime\antigravity\`，也可以在 PATH 上安装支持 `agy acp` 的版本。

## 数据和构建

节点、模块坐标、模块依赖、上下文及其来源、事件和快照引用保存在 Git 公共目录下的 `pinode-v1/graph.sqlite`。工作副本与工具记录保存在 `%LOCALAPPDATA%\PiNode\worktrees`，可从节点直接打开。图属于本机工程，普通 Git 克隆不会同步节点数据库。演示项目位于 `%LOCALAPPDATA%\PiNode\demo-game`。

使用标准 Rust Windows 工具链可运行 `cargo build --release`。这台电脑已准备 GCC 工具链，可在工程目录执行 `.\build.ps1` 构建，或 `.\build.ps1 -Test` 运行离线测试。需消耗订阅额度的 Codex 联调测试默认跳过。

PiNode 同一时间执行一轮。

## 从命令行操作

构建后使用 `target/release/pinode-cli.exe`。命令行和桌面共享 Git 工程里的节点、执行记录和快照。可用 `--project PATH` 指定工程，省略时沿用桌面上次打开的工程；首次使用会打开演示工程。用于脚本时加 `--json`，命令出错或执行失败时返回非零退出码。

### Agent 调用

Agent 可以直接使用命令行完成工程初始化、检查和修改，无需启动窗口。始终传入工程路径。标准输出为一份 JSON，失败时检查退出码和 `error`，执行类命令还应检查返回的任务状态。通过 `--json --help` 查阅命令。下面的例子用实际返回的 ID 读取第一条依赖的来源。

```powershell
$cli = './target/release/pinode-cli.exe'
$graph = & $cli --project . --json open | ConvertFrom-Json
if ($LASTEXITCODE) { throw $graph.error }
if ($graph.links.Count) {
    $edge = $graph.links[0]
    $node = & $cli --project . --json show $edge.src | ConvertFrom-Json
    $node.source
}
```

* `open` 返回 `nodes`、`links`、按节点 ID 索引的 `sources` 和本次 `added` 统计。若只核对当前图，使用 `graph`。如需检查初始化会读取哪些模块，用 `init --preview`。预览只报告推断结果，实际补全统计见 `init`。
* `move ID X Y` 设置模块的画布坐标。`link SRC DST` 表示 SRC 依赖 DST，`unlink SRC DST` 移除该依赖。两条命令反复调用都能保留目标状态，`changed` 表示这次是否真的改动。调整后用 `graph` 复核。
* `board ID` 无需窗口即可查看模块的 Issue 分组和交付进度。模块 ID 取自 `graph`，其中仍保留原始 Issue 节点和父子关系。
* 只在检查运行中窗口时使用 `view`、`focus ID` 等命令。`view` 返回 `page`、`scanning`、`status`。工程图页面还提供可见卡片的 `cards[].bounds`（相对画布的左、上、右、下）、`links`（起点与终点 ID 对）、`on_screen_ids` 和 `selected_source`。启动时等 `scanning` 为 false 后再核对结果。`focus` 指定模块或 Issue 时，`selected_id` 指向模块，`issue_board` 返回当前看板分组，`focused_issue` 标明高亮的 Issue。

### 任务和执行

```powershell
$cli = 'target/release/pinode-cli.exe'
& $cli --help
& $cli --project C:/Games/MyGame graph
& $cli --project C:/Games/MyGame --json module '战斗系统'
& $cli --project C:/Games/MyGame --json task 2 '确认重击停顿'
& $cli status
& $cli login
& $cli --project C:/Games/MyGame run 3 '读取项目代码并报告重击停顿帧数'
& $cli --project C:/Games/MyGame test 4
& $cli --project C:/Games/MyGame show 5
& $cli --project C:/Games/MyGame context 5
& $cli --project C:/Games/MyGame diff 4 5
& $cli --project C:/Games/MyGame adopt 5 task '已用 Rust 测试验证'
```

示例里的编号以各条命令返回的实际节点 ID 为准。`run` 从叶子任务或已完成轮次派生，默认使用 Pi 的 ChatGPT 订阅。其他执行器使用 `--route pi|claude|gemini|antigravity`，其中自选 Pi 模型还需传 `--model PROVIDER/MODEL`。`adopt` 支持 `task` 和 `module` 两种范围。`show` 会列出本轮的工作副本、执行事件及工具产物。

直接执行工具可用 `web PARENT URL`、`mcp PARENT PROGRAM [--args JSON] [--tool NAME] [--input JSON]` 或 `blender PARENT SOURCE OUTPUT [--program PATH]`。MCP 的启动参数是 JSON 字符串数组，工具参数是 JSON 对象，省略工具名则列出可用工具。Blender 的源文件和导出文件使用相对工作副本的路径。

桌面已打开同一工程时，`view` 查看画布状态，`focus ID` 选中并定位节点，`expand ID` 和 `collapse ID` 控制子节点显示，`fit` 把可见节点调整至画布中。

### Windows DLL 热更新

先运行一次 `./build.ps1`，然后打开 `target/release/pinode.exe`。开发时在另一个 PowerShell 窗口运行 `./build.ps1 -Watch`，保存 `runtime/src/lib.rs` 后会自动编译并发布 DLL。也可用 `./build.ps1 -Runtime` 单次发布。编译失败时继续使用上次成功的版本。

运行中的窗口每 400 毫秒检查同目录的 `pinode_live.dll`。画布间距的改动会在当前画布生效，项目初始化规则在下一次打开项目时执行。选中节点、视角、输入草稿、数据库连接和执行任务由主程序持有。修改窗口组件、执行器或 DLL 接口布局时需要重新构建并启动主程序。发布时把 `pinode_live.dll` 放在 exe 旁边。
