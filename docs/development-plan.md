# Weft 分阶段开发计划与进度

2026-12-21。本文档是 [整体架构与工作线规划](weft-roadmap.md) 的落地执行台账，记录战略边界、关键架构取舍、阶段任务与实际交付状态。每完成一个阶段即更新本文档并同步 [架构文档](architecture.md)。

## 核心定位与关键取舍

1. **核心产品命题与铁三角**：Weft 是面向通用软件开发的跨平台、围绕节点图的工作流工作台。通过清晰展示工作在节点上的流转与单节点输入输出，把优化拆为**「优化节点流转（图）」**与**「优化单个节点（岗位）」**，并让团队共建的共享节点直接在软件内可见、可试跑、可组合复用。按顺序打透 **① 透明可追溯的产物交接** → **② 固定快照的单节点独立试跑** → **③ 共享节点/角色与流程解耦复用** → **④ 跨平台官方 CLI 执行与桌面端显性化闭环** → **⑤ 通用多模态验收**。
2. **纯单 Loop 优先，放弃黑盒派活**：已移除早期跨 8 个文件的 `agent.worker` / `dispatch` 支线。节点内部编排未来只按「白盒嵌套子流程（与单角色共享同一输入/产出合同）」方向演进，避免把交接依据藏进黑盒对话。
3. **执行器架构转向（从 Pi 1.6.1 转向跨平台官方 CLI 无会话直连）**：
   - Weft 的核心价值在于**「围绕节点图看清流转与输入输出 + 无跨轮记忆 + 结论落具名文件 + 固定快照独立试跑 + 团队共享节点版本化组合复用」**（与 Archon / Orca 等竞品的对比分析见[竞品对比与方向评估](competitive-analysis.md)）；
   - 底层执行不再长期绑死第三方 Pi 1.6.1，而是改为**跨平台直接驱动官方 CLI（Claude Code / Codex CLI / Antigravity CLI）的无会话 Headless JSON 模式**，统一采用 `--json-schema` / `--output-schema` 结构化交付，由 Weft Rust 引擎统一完成文件落盘、校验、指纹入库、只读 Git 快照兜底与跨平台进程树回收；
   - 详见专门的可用版本冲刺规划：[v0.2 尽快可用版本计划](v0.2-usable-plan.md)。
4. **显式克制范围**：暂不自建重型向量知识库（先用 Git 文件 + 版本指纹）；暂不做条件分支、并行编排与服务端；UI 聚焦「看清交接证据」与「试跑对比」，不做画布炫技。

---

## 阶段台账

### 阶段 0：重命名 Weft 与代码轻装 — 已完成（`2e3d62b`）
- 全仓由 `PiNode / pinode` 重命名为 `Weft / weft`（`weft.exe`、`weft-cli.exe`、`%LOCALAPPDATA%\Weft`、`WEFT_FLOW_HOME`、`weft/run-`、`workflows/weft-dev/`、`assets/weft-node.mjs`）。
- 清理历史过时文档（`graph-engine.md`、`refactor-plan.md`）、UI 死代码、旧兼容分支、`Conversation::Architect` 死字段，并将 `store::Role` 重命名为 `Speaker` 为共享角色 `Role` 腾出命名空间。
- 彻底移除 `agent.worker` / `dispatch` 主管派活模块，引擎收敛为纯单 Loop。

### 阶段 1：先看清交接（路线图顺序 1）— 已完成（`2e3e604`）
- **审批约束与备注分离**：Human 节点拆出 `constraints`（通过时生效的新增要求）与 `comment`（普通备注 / 打回意见）；打回时拒绝传入 `--constraints`；通过时始终落盘本次尝试的 `constraints`（空值显式标明，不回退取旧值）。
- **边携带具体材料**：`Edge` 新增 `items`，由 `reads` 与 `on_fail.send` 单一推导；画布聚焦节点时在连线上直接显示传递的具名产出。
- **交接溯源与指纹**：`Input` / `Output` 公开 40 位 Git blob 指纹；`prompt.rs` 在 `<input>` 上附带 `from="节点#尝试"` 与短指纹；`flow show RUN NODE` 与桌面检查器同步展示来源尝试、打回标记与指纹。
- **自举流程修正**：[workflows/weft-dev/workflow.json](../workflows/weft-dev/workflow.json) 中 `implement` 与 `review` 均显式读取 `approve.constraints`，消除审批补充要求漏传验收的风险。
- **验收结果**：发布构建 0 warning，59/59 离线测试全部通过（含新增约束透传、备注隔离与新旧尝试指纹对比测试）。

### 阶段 2：单节点独立试跑、隔离边界与能力矩阵（路线图顺序 2）— 已完成（`d23e01e`）
- **隔离边界加固**：在 [assets/weft-node.mjs](../assets/weft-node.mjs) 与 [src/flow/agent.rs](../src/flow/agent.rs) 区分产品源码与工作流控制文件，只读节点与试跑默认拦截主动读取 `workflows/*/nodes/*` 控制文件并在 `denied` 中留痕。
- **分层上下文与预览（`flow preview`）**：[src/flow/prompt.rs](../src/flow/prompt.rs) 拆分 `system` / 角色正文 / 输入绑定三层，CLI `flow preview WORKFLOW NODE [--run RUN]` 与桌面「定义与产出」页签「预览发送上下文」按钮可直接查看实际送入内容（不调模型）。
- **运行时能力矩阵（工作线 A）**：[src/runtime/mod.rs](../src/runtime/mod.rs) 与 [src/auth.rs](../src/auth.rs) 按提供方与调用路径诚实标注文本、图片、工具、结构化交付、取消、用量事件四态（`verified` / `declared` / `unsupported` / `untested`），由 `auth status`、`flow check` 与桌面模型选择器共用。
- **固定快照样例导出与独立试跑（[src/flow/trial.rs](../src/flow/trial.rs) + [src/flow/code.rs](../src/flow/code.rs)）**：
  - `flow export-case RUN NODE [--attempt N] --out DIR`：通过 `git read-tree` + `checkout-index` 无侵入导出步骤前产品快照、输入原件指纹与基准产出。
  - `flow try --case DIR [--body FILE] [--model PROVIDER/MODEL]`：校验全部输入原件指纹后，在隔离临时目录还原快照并单变量试跑，强制禁写、屏蔽提交/发布类副作用命令、强制隔离工作流控制文件，绝不改动原运行分支、工作副本与数据库，输出含 `failure_layer` 与 `comparison` 的结构化对比报告。
- **验收结果**：发布构建 0 warning，62/62 离线测试全部通过（新增金丝雀隔离拦截测试与完整导出→改方法试跑→越权拦截→故障分层→指纹篡改拒跑端到端测试）。

### 阶段 3：角色与流程解耦（路线图顺序 3）— 已完成
- **共享角色仓库与多版本解析（[src/flow/role.rs](../src/flow/role.rs)）**：建立 `<repo>/roles/<role-id>/`（`role.json` + `role.md` + 归档 `versions/<ver>/`），支持按 `<id>@<ver>` 固定版本引用与独立升级/回退。
- **槽位绑定与知识指纹（[src/flow/definition.rs](../src/flow/definition.rs) & [src/flow/prompt.rs](../src/flow/prompt.rs)）**：`Node` 新增可选 `role`、`bind`、`knowledge`（完全兼容旧内嵌节点）；校验必填/未知槽位，缺必填输入槽位直接拒跑；`<input>` 携带 `slot` 属性，`<file>` 携带 `knowledge` 与内容指纹；运行开始时冻结解析结果，禁止从单条工作流直接覆盖公共角色正文。
- **双流程共用「独立验收」落地**：建立 [roles/independent-review/role.json](../roles/independent-review/role.json)（`1.0.0`），将 [workflows/weft-dev/workflow.json](../workflows/weft-dev/workflow.json) 的 `review` 节点切换为共享角色引用（移除重复 `nodes/review.md`），并新增第二条工作流 [workflows/cli-check/workflow.json](../workflows/cli-check/workflow.json)（用 `spec.criteria` 绑定 `criteria`、不绑可选 `constraints`、未通过时停下等待处理）。
- **CLI 与 UI**：新增 `flow roles`（列出角色与引用反查）与 `flow extract-role`；桌面检查器展示共享角色引用、输入与知识绑定，并将公共角色正文标为只读。
- **验收结果**：发布构建 0 warning，64/64 离线测试全部通过（新增仓库双流程角色反查单测与跨流程复用、单流程升级/旧版保持、缺必填槽位拦截、提取角色端到端测试）。

### 阶段 4：多模态交接与真实场景落地（路线图顺序 4）— 下一阶段
- 统一文本/JSON/文件/图片/视频交接资产模型（原件、MIME、大小、指纹、派生与时间码），命令和工具直接登记具名文件。
- 按能力矩阵诚实处理图片与录屏（先走通界面截图 PNG 交接与指纹一致校验，再扩展至录屏抽帧与时间码定位），能力不足时明确报错或标明未验证。
