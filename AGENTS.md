# 在 Weft 工程中工作

优先用 `./target/release/weft-cli.exe --project . --json` 操作和验证 Weft。缺少命令或修改了实现时，先运行 `./build.ps1`。完整命令见 `--help` 和 [README](README.md)，实现入口见[架构文档](docs/architecture.md)。

## 工作流与运行

- 用 `flow workflows` 发现仓库中的工作流，`flow view DIR` 查看定义、正文和边，`flow check DIR --product .` 检查定义与前置条件。新工作流放在 `workflows/<name>/`，保留外部目录支持。
- `flow start DIR --product . --requirement FILE` 从产品仓库 HEAD 新建独立工作副本及 `weft/run-<编号>` 分支。未提交的产品代码不会进入副本。只运行可信的命令和工作流。审阅分支差异后再按授权合并。
- 运行号、步骤号、消息号和字符串节点 ID 均取自实际返回值。检查退出码和 JSON。运行命令退出码 3 表示等用户处理，先用 `flow todo` 和 `flow show RUN [NODE] --events` 查原因及材料。**不要替用户执行 `flow decide`**。不要自动放宽用量或回边限制。
- `flow stop RUN` 请求停止，`flow resume RUN` 继续中断的运行。`flow rerun RUN NODE` 会还原本次运行的分支、暂存区与工作副本，复用此前产出并从指定节点往后执行。先核对目标运行及手动改动，重跑不会撤回外部副作用。
- 对话使用 `flow architect` 或 `flow chat DIR NODE [--run RUN]` 加 `--message TEXT`，接着该范围最近的对话；对话里没有存过模型时须给 `--model PROVIDER/MODEL`。一个范围可有多个对话，用 `flow conversations` 查号，`flow conversation send ID --message TEXT` 指定对话（另有 `new`、`rename`、`delete`）。先审阅结构化提案和受影响节点，按授权使用 `flow apply MESSAGE_ID workflow|rerun|ignore`。写回源定义和只改变一次运行是不同操作。

## 开发与验证

- Claude、GPT、Gemini 只用订阅 OAuth。用 `auth status` 复检，交互登录由用户完成。禁止配置或回退到按量 API Key，保留子进程环境过滤与 Anthropic 额外用量熔断。每个 Agent 节点采用单 Loop 执行，节点级 `agent` 完整替代工作流默认配置。
- 功能先落在共享业务层，同步提供 CLI 和离线自动化测试。测试界面一律用 `weft.exe --background` 测试窗口（`WEFT_FLOW_HOME` 指向临时目录）和 `weft-cli` 的 `snapshot`、`click`、`type`、`key`、`scroll`、`drag`、`screenshot`，不碰鼠标键盘（见 README「用命令测试界面」）。保留双主题、内嵌字体、自绘窗口、画布缩放和聚焦手感。
- 交付前运行 `./build.ps1` 和 `./build.ps1 -Test`。用离线假模型覆盖正常和失败路径，将真实账号验证与离线测试结果分开报告。
