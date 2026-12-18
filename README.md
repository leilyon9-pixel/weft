# PiNode

自用实验项目，核心目标是 graph engine：在画布上定义工作流节点，定义好后反复运行。当前是 Windows 原生 Rust 桌面程序加命令行。双击 `target/release/pinode.exe` 进入上次打开的工程，首次启动会打开演示工程。可通过「打开工程」切换项目，也可以把工程目录作为启动参数。工程需至少有一次 Git 提交。

首次使用 GPT 订阅时，从顶部「连接」点击「在 Pi 中登录 ChatGPT」，在 Pi 打开的授权流程中完成登录。回到「连接」即可查看授权状态。

## 首次打开已有工程

如果工程图为空，PiNode 会在后台扫描本地工作区并保存初始图。模块之间的虚线箭头从使用方指向被引用方。选中一个模块，切到右侧「模块详情」即可在「建图依据」查看文档位置、部分源码路径、主要类型和引用行。扫描结果和手写的模块约束分开保存。建图不会运行项目代码、调用模型或上传文件。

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

## 工作流

桌面端打开 Git 工程后，左侧会列出待办、工程内工作流和运行记录，也可以选择共享工作流目录。点击标题栏中间的工程名可切换工程、工作流或运行。

* 在画布底部输入需求，按 Ctrl+Enter 或点击「执行」发起新运行。后台 CLI 独立执行，关闭桌面窗口后仍可继续。发布或复制程序时，请把同版本的 `pinode.exe` 和 `pinode-cli.exe` 放在一起。
* 点击节点查看「Loop 过程」和「定义与产出」。在「等我处理」中选择待办可打开审批材料。打回时需填写意见。
* 在工作流定义中可编辑节点正文及订阅模型。查看历史运行时显示当时的快照，「编辑源工作流」会切回原目录，改动在新运行中生效。重跑使用当次运行保存的定义。
* 拖动画布空白处平移，滚轮围绕指针缩放。双击节点聚焦，Ctrl+0 聚焦选中节点，Ctrl+B 和 Ctrl+J 切换两侧面板。

### 节点对话和对话建图

点击节点默认打开「对话」。可以切换本轮对话使用的订阅模型，模型选择不会直接修改工作流。对话会参考节点定义、上游资料、运行结果和日志。运行记录中的对话可以只读查看对应工作副本。提案展示修改前后差异及下游影响，工作流修改需要确认。选择「仅应用到本次并重跑本节点」会更新该运行的有效定义，保留原始快照和源工作流。

没有工作流时，右侧直接显示「对话建图」。也可点击左侧「+ 对话新建工作流」。模型只读查看项目，在画布上生成提案预览。核对命令、权限和节点正文后确认保存。已存在的同名目录不会被覆盖，保存后可在画布底部单独发起运行。

以下是 CLI 示例。把运行编号和提案编号换成实际返回值，使用已登录的订阅模型。对话返回的 `id` 是助手消息编号，只有带待处理提案的回复可以应用。

```powershell
$cli = './target/release/pinode-cli.exe'
& $cli --project . --json flow architect --model anthropic/claude-opus-5-5 --message '设计一个三步检查流程，先和我确认需求'
& $cli --project . --json flow chat workflows/pinode-dev implement --run 1 --model openai-codex/gpt-6.2-sol --message '解释上次失败原因，提出节点修改建议'
& $cli --project . --json flow apply 12 workflow    # 写入工作流
& $cli --project . --json flow apply 14 rerun       # 仅用于对应运行并重跑
& $cli --project . --json flow apply 16 ignore      # 忽略
```

### 工作流执行

一条工作流是一个目录：`workflow.json` 写有哪些节点、怎么交接，`nodes/` 下每个节点一份说明。节点分三种：调用 agent、运行命令、等你确认。一次运行把一份需求交给工作流，在产品仓库的独立副本里执行，提交留在 `pinode/run-<编号>` 分支，由你决定是否合并。格式见[方案](docs/graph-engine.md)。

PiNode 用 [workflows/pinode-dev](workflows/pinode-dev/workflow.json) 开发自身：写方案 → 你确认 → 实现 → 构建和测试 → 验收 → 提交。agent 由 Pi 用 Claude 订阅执行，首次使用先运行 `pi auth login anthropic`。

每个 agent 节点由一位“主管”负责，默认 Opus 5.5。需要思考的事它自己做，定好具体要写的代码、要查的资料后，用 `dispatch` 交给“工人”（默认 Sonnet 5.5）。`workflow.json` 的 `agent` 里用 `worker` 写工人的模型和强度；节点自己写 `agent` 时整组覆盖，不写 `worker` 就是单一模型，也没有 `dispatch`。工人一次只做一件事，权限不超过节点：不能改文件的节点，工人也不能改；命令只能是节点授权过的。工人的用量计入这一步，`flow show RUN NODE` 把主管和每个工人分开列出，工人的任务、结果和日志在该步目录的 `workers/` 下。工人出错或超时，主管会收到原因；工人用到额外用量则整步中断。

```powershell
$cli = './target/release/pinode-cli.exe'
& $cli flow check workflows/pinode-dev --product .
& $cli flow start workflows/pinode-dev --product . --requirement 需求.md
& $cli flow todo                                  # 等你处理的事，附要看的文件和命令
& $cli flow decide 1 pass --note '补充要求'
& $cli flow decide 1 reject --note '要改什么'
& $cli flow show 1 implement                      # 某个节点的输入、产出、费用和被拦的调用
& $cli flow show 1 implement --events             # 按尝试和序号查看增量、工具结果与错误
& $cli flow rerun 1 implement                     # 从最近一次有效的实现步骤开始重跑
& $cli flow resume 1                              # 中断或停止后继续
```

用 `--project . --json flow view workflows/pinode-dev` 导出可编辑的 JSON。`workflow` 是定义，`bodies` 按节点 ID 存正文，`edges` 由读取关系和回边推导。编辑后用 `--project . --json flow save FILE` 校验并保存到 `workflows/<工作流名称>/`。要写回原目录或外部共享目录，显式加 `--dir PATH`。保存不会自动提交 Git。

`flow messages SCOPE [--append FILE]` 读写本地对话记录。两个文件都用 UTF-8 JSON。建图会话可用 `{"scope":"architect","project":"."}`，节点会话可用 `{"scope":"node","project":".","workflow":"workflows/pinode-dev","node_id":"implement","run_id":1}`。省略运行编号时记录单独保存。消息示例为 `{"role":"user","content":"解释这次改动"}`，可选 `proposal_json` 保存提案。此命令只操作历史记录。

* 重跑沿用该次运行保存的工作流和需求，复用检查点之前的产出。它还原独立副本的代码、暂存区和运行分支，再顺序执行目标及其后的步骤。旧记录仍可查看，已发生的外部操作不会撤销。工作副本或复用的输入被手动修改时重跑会停止。
* 运行从产品仓库的最近一次提交开始，看不到未提交的改动。下一次运行前先合并上一次的成果。
* 同一时间只执行一个运行，等你确认时不占用。执行中的命令行窗口被关掉，运行会标为中断，可用 `resume` 继续。
* 用到套餐之外的额外用量时运行会停下。等额度恢复后 `resume`，或加 `--allow-extra-usage` 允许扣费。
* 运行记录和副本在 `%LOCALAPPDATA%\PiNode` 的 `flow.sqlite`、`runs` 和 `cache` 中。桌面和 CLI 共用这些记录。

要查看新编译的桌面程序，运行 `./dev.ps1 -Build`。它打开 `target/preview` 下的副本，不占用发布文件。

## 体验一次分叉

1. 在画布上选中「比较两种重击停顿」。如果「战斗系统」的子节点已收起，先点模块卡片上的「+」。在画布底部的输入框填写「读取 src/lib.rs，告诉我重击停顿几帧」，保留默认的「Pi · GPT 订阅（本地会话）」，点击「执行」。
2. 选中已完成的执行轮次，点「继续派生」。确认输入框上方显示的起点编号，先执行「把重击停顿改为 6 帧」，等完成后从同一起点执行「把重击停顿改为 8 帧」。两条分支保留在同一张画布上。完成后可以取消固定起点。
3. 在一个方案上点「设为比较起点」，选中另一方案，再点「查看差异」。若要验证某个方案，从对应节点选择「运行 Rust 测试 · 本地」。测试结果会保存在新节点中。
4. 在成功轮次展开「保存执行结论」，选择「本任务」或「整个模块」。后续轮次的「上下文」页列出实际传入的分支历史、结论和约束，点击来源可定位到画布中的节点。

单击卡片打开详情，卡片上的「+」和「−」展开或折叠子节点。拖动模块卡片可以调整架构布局。拖动空白平移，滚轮缩放。右侧详情中的祖先链接可以定位到对应节点。

画布工具栏提供「总览全部节点」与「聚焦选中节点」。缩小时节点自动简化为短标题，双击节点或按 `Ctrl+0` 回到 100% 阅读大小。右侧详情可拖动边界调整宽度；窄窗口中导航与详情共用侧栏空间。`Ctrl+B` 切换工程导航，`Ctrl+J` 切换详情，`Ctrl+Enter` 执行当前输入。执行详情先显示结果，测试日志可展开或复制；「更多」中可以设置比较起点、打开工作副本。

每轮从派生起点对应的 Git 提交创建独立工作副本。模块下新建任务时以当前 HEAD 为基准，子任务继承上级任务的基准。使用「手动修改 · 本地」可以在编辑器里修改工作副本，回到 PiNode 点「保存工作副本为快照」。集成改动时，可在自己的开发分支按顺序挑选所需提交。

## 执行器与额度

| 执行器 | 设置 |
|---|---|
| Pi · GPT 订阅（本地会话） | Pi 通过 ChatGPT 登录调用 OpenAI Responses，模型为 `openai/gpt-6.2-sol`。PiNode 从所选分支组装上下文，Pi 在本机执行工具。每个 Turn 启动独立的 `pi --mode rpc --no-session`，回复、分叉和快照保存在本地工程中。该入口要求 Pi 自己的 OpenAI 订阅授权。 |
| Pi · 自选模型 | 模型字段接受 `provider/model`，额度取决于该 provider 在 Pi 中配置的认证。Pi 加载自身的扩展和 MCP 配置。 |
| 本地 | 手动修改和 Rust 测试均可离线使用；测试项目如有未缓存依赖，Cargo 可能需要联网。 |

本机构建已准备好 Pi。迁移到另一台 Windows x64 机器时，先安装 Git 和 Node 22.19+，然后运行以下命令安装执行器。

```powershell
npm.cmd install --prefix "$env:LOCALAPPDATA\PiNode\runtime" @earendil-works/pi-coding-agent@1.6.1
```

PiNode 会查找该目录的客户端，或查找 PATH 上的相应可执行文件。

## 数据和构建

节点、模块坐标、模块依赖、上下文及其来源、事件和快照引用保存在 Git 公共目录下的 `pinode-v1/graph.sqlite`。工作副本保存在 `%LOCALAPPDATA%\PiNode\worktrees`，可从节点直接打开。图属于本机工程，普通 Git 克隆不会同步节点数据库。演示项目位于 `%LOCALAPPDATA%\PiNode\demo-game`。

使用标准 Rust Windows 工具链可运行 `cargo build --release`。这台电脑已准备 GCC 工具链，可在工程目录执行 `.\build.ps1` 构建，或 `.\build.ps1 -Test` 运行离线测试。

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
* 只在检查运行中窗口时使用 `view`、`focus ID` 等命令。`view` 返回 `page`、`scanning`、`status`。工程图页面还提供可见卡片的 `cards[].bounds`（相对画布的左、上、右、下）、`links`（起点与终点 ID 对）、`on_screen_ids` 和 `selected_source`。启动时等 `scanning` 为 false 后再核对结果。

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

示例里的编号以各条命令返回的实际节点 ID 为准。`run` 从叶子任务或已完成轮次派生，默认使用 Pi 的 ChatGPT 订阅。自选 Pi 模型使用 `--route pi --model PROVIDER/MODEL`。`adopt` 支持 `task` 和 `module` 两种范围。`show` 会列出本轮的工作副本和执行事件。

桌面已打开同一工程时，`view` 查看画布状态，`focus ID` 选中并定位节点，`expand ID` 和 `collapse ID` 控制子节点显示，`fit` 把可见节点调整至画布中。
