# PiNode 初始架构

这份说明覆盖当前可以运行的核心循环。节点代表长期职责。架构依赖用于理解代码，版本计划决定何时开工。

## 工程图

从设计文档和源码识别功能模块及引用关系，在已有工程上补全结构，保留人工调整。

入口 `src/bootstrap.rs` 和 `src/bootstrap/`。

## 工程存储

管理 Git 工程、本地 SQLite 节点、上下文、会话恢复与分支快照。

入口 `src/project.rs`。

## 版本计划

按目标核对当前工作区，确认有差距才创建 Issue，记录执行与验收结果，控制下一版本的启动。

入口 `src/cycle.rs`。

## 执行器

为一次工作启动模型客户端、本地工具或 Cargo 测试，收集运行结果并处理取消。

入口 `src/runner.rs` 和 `src/runner/`。

## 文件操作

校验工程内的相对路径，提供单文件读取、创建和精确替换。

入口 `src/files.rs`。

## 桌面工作台

呈现工程画布、节点详情、版本计划和执行状态，接收用户的选择与修改。

入口 `src/ui.rs` 和 `src/ui/`。

## 桌面控制

在 CLI 与已打开的工程窗口之间传递定位、缩放和展开命令。

入口 `src/view_control.rs`。

## 命令行

解析命令、选定工作目录并向脚本输出工程图和验收结果。

入口 `src/bin/pinode-cli.rs`。

## 布局运行时

加载无状态的布局和演示工程规则，支持 Windows 本地热更新。

入口 `src/runtime.rs` 和 `runtime/src/lib.rs`。

## 应用入口

启动原生窗口并装配项目库。

入口 `src/main.rs` 和 `src/lib.rs`。

## Pi 工具扩展

把已配置工具的调用请求交给桌面端执行器。

入口 `assets/pi-configured-tool.mjs`。
