# 在 PiNode 工程中工作

优先用 `./target/release/pinode-cli.exe --project . --json` 操作和验证 PiNode。缺少命令或修改了实现时，先运行 `./build.ps1`。完整命令见 `--help` 和 [README](README.md)。

- 工作流用 `flow` 命令操作：`flow check` 查定义和前置条件，`flow start` 开始运行，`flow show` 看进度和产出，`flow todo` 看等用户处理的事。退出码 3 表示等用户处理，不要替用户执行 `flow decide`。
- 只读预览用 `init --preview`，无窗口打开并初始化空图用 `open`，补全已有图用 `init`。用 `graph` 检查已保存的结果，`show ID` 查看来源。ID 取自返回值。
- 用 `module`、`task`、`move`、`link`、`unlink` 和 `adopt` 操作工程图。检查进程退出码和 JSON 结果。
- 需要确认窗口状态时，使用 `view`、`focus ID`、`fit`、`expand ID`、`collapse ID`。功能验证优先使用 CLI 和自动化测试。缺少接口时补充共用的业务方法、CLI 命令和测试，避免通过模拟鼠标操作验证功能。
