# PiNode

Windows 原生 Rust 游戏开发工作台。双击 `target/release/pinode.exe` 进入上次打开的工程，首次启动会打开演示工程。可通过「打开工程」切换项目，也可以把工程目录作为启动参数。工程需至少有一次 Git 提交。

首次使用 GPT 订阅时，从顶部「连接」点击「在 Pi 中登录 ChatGPT」，在 Pi 打开的授权流程中完成登录。回到「连接」即可查看授权状态。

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
