# PiNode 初始架构

每节写一个模块的长期职责和入口。核心是工作流，其余模块为它服务或等待替换，计划见 `docs/graph-engine.md`。

## 工作流

读取并校验工作流定义，按读取关系执行节点，记录每步的输入、产出和费用，处理打回、等人和中断恢复。

入口 `src/flow.rs` 和 `src/flow/`。节点的主管 agent 通过 `dispatch` 把具体的活交给工人，派活和工人的启动在 `src/flow/agent.rs`。agent 的权限、交付和派活工具由 `assets/pi-node.mjs` 落实，PiNode 自身的开发流程在 `workflows/pinode-dev/`。

## 工程图

从设计文档和源码识别功能模块及引用关系，在已有工程上补全结构，保留人工调整。

入口 `src/bootstrap.rs` 和 `src/bootstrap/`。

## 工程存储

管理 Git 工程、本地 SQLite 节点、上下文、会话恢复与分支快照。

入口 `src/project.rs`。

## 执行器

启动 Pi、命令和 Cargo 测试，收集输出，处理取消和超时，结束整棵进程树。

入口 `src/runner.rs`。

## 文件操作

校验工程内的相对路径，拒绝越界、符号链接和系统保留名。

入口 `src/files.rs`。

## 桌面工作台

呈现工程画布、节点详情和执行状态，接收用户的选择与修改。

入口 `src/ui.rs` 和 `src/ui/`。

## 桌面控制

在 CLI 与已打开的工程窗口之间传递定位、缩放和展开命令。

入口 `src/view_control.rs`。

## 命令行

解析命令、选定工作目录，以文本或 JSON 输出工程图和工作流的结果。

入口 `src/bin/pinode-cli.rs`，工作流命令在 `src/bin/pinode-cli/flow.rs`。

## 应用入口

启动原生窗口并装配项目库。

入口 `src/main.rs` 和 `src/lib.rs`。
