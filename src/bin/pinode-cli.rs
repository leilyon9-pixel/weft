use anyhow::{Context, Result, bail, ensure};
use pinode::{
    project::{self, ContextSourceKind, DecisionScope, Node, Project},
    runner::{self, Route, acp, external::Invocation},
    view_control,
};
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, OsString},
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, atomic::AtomicBool, mpsc},
    time::Duration,
};

const HELP: &str = "PiNode 命令行

用法  pinode-cli [--project PATH] [--json] COMMAND

工程图
  graph                          查看节点及模块连接
  show ID                        查看节点、执行记录和产物
  context ID                     查看该轮实际收到的上下文和来源
  diff FROM TO                   比较两节点对应的 Git 版本
  module TITLE                   新建模块
  task PARENT TITLE              从模块或任务创建子任务
  adopt ID task|module TEXT       保存结论，空字符串可清除

执行
  run PARENT PROMPT [--route ROUTE] [--model PROVIDER/MODEL]
  test PARENT                    在独立工作副本中运行 cargo test
  web PARENT URL                 读取网页
  mcp PARENT PROGRAM [--args JSON] [--tool NAME] [--input JSON]
  blender PARENT SOURCE OUTPUT [--program PATH]
  status [--route ROUTE]          查看执行器连接状态
  login [--route ROUTE]           运行执行器的官方登录流程

已打开的桌面窗口
  view                           查看窗口选择及画布状态
  focus ID                       定位节点
  fit                            将可见节点调整至画布中
  expand ID                      展开节点
  collapse ID                    折叠节点

执行器 ROUTE  pi-chatgpt（默认）、pi、claude、gemini、antigravity
MCP 的 --args 接受 JSON 字符串数组，--input 接受 JSON 对象。不填 --tool 时列出工具。
省略 --project 时使用桌面上次打开的工程，或演示工程。
包含空格的路径和文本请加引号。使用 -- 结束选项。\n";

struct Output {
    json: Value,
    text: String,
    success: bool,
}

impl Output {
    fn new(json: Value, text: String) -> Self {
        Self {
            json,
            text,
            success: true,
        }
    }
}

struct Args {
    project: Option<PathBuf>,
    json: bool,
    command: Vec<OsString>,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self> {
        let mut args = args.into_iter();
        let mut result = Self {
            project: None,
            json: false,
            command: Vec::new(),
        };
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--project") => {
                    ensure!(result.project.is_none(), "--project 只能使用一次");
                    result.project = Some(args.next().context("--project 需要工程路径")?.into());
                }
                Some("--json") => result.json = true,
                Some("--") => {
                    result.command.push(arg);
                    result.command.extend(args);
                    break;
                }
                _ => result.command.push(arg),
            }
        }
        Ok(result)
    }
}

fn parse_command_args<'a, const N: usize>(
    args: &'a [OsString],
    flags: [&str; N],
) -> Result<(Vec<&'a OsStr>, [Option<&'a OsStr>; N])> {
    let mut options = [None; N];
    let mut positional = Vec::new();
    let mut args = args.iter().map(OsString::as_os_str);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--") => {
                positional.extend(args);
                break;
            }
            Some(option) if option.starts_with("--") => {
                let index = flags
                    .iter()
                    .position(|flag| *flag == option)
                    .with_context(|| format!("此命令不支持 {option}"))?;
                ensure!(options[index].is_none(), "{option} 只能使用一次");
                options[index] = Some(args.next().with_context(|| format!("{option} 需要参数"))?);
            }
            _ => positional.push(arg),
        }
    }
    Ok((positional, options))
}

fn positionals<'a, const N: usize>(args: &'a [OsString], usage: &str) -> Result<[&'a OsStr; N]> {
    exact(parse_command_args(args, [])?.0, usage)
}

fn exact<'a, const N: usize>(args: Vec<&'a OsStr>, usage: &str) -> Result<[&'a OsStr; N]> {
    args.try_into()
        .map_err(|_| anyhow::anyhow!("用法  pinode-cli {usage}"))
}

fn utf8(arg: &OsStr) -> Result<&str> {
    arg.to_str().context("命令参数需要有效的 Unicode 文本")
}

fn node_id(arg: &OsStr) -> Result<i64> {
    let text = utf8(arg)?;
    let id = text
        .strip_prefix('#')
        .unwrap_or(text)
        .parse()
        .context("节点 ID 需要正整数")?;
    ensure!(id > 0, "节点 ID 需要正整数");
    Ok(id)
}

fn parse_route(option: Option<&OsStr>) -> Result<Route> {
    Ok(
        match option.map(utf8).transpose()?.unwrap_or("pi-chatgpt") {
            "pi-chatgpt" => Route::PiChatGpt,
            "pi" => Route::Pi,
            "claude" => Route::Claude,
            "gemini" => Route::Gemini,
            "antigravity" => Route::Antigravity,
            route => bail!("未知执行器 {route}，请查阅 pinode-cli --help"),
        },
    )
}

fn last_project() -> Option<PathBuf> {
    std::fs::read_to_string(project::data_dir().ok()?.join("last-project.txt"))
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
}

fn project_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    explicit
        .map(Path::to_owned)
        .or_else(last_project)
        .map(Ok)
        .unwrap_or_else(project::demo)
}

fn find_node(project: &Project, id: i64) -> Result<Node> {
    project
        .nodes()?
        .into_iter()
        .find(|node| node.id == id)
        .with_context(|| format!("找不到节点 #{id}"))
}

fn scope_label(scope: DecisionScope) -> &'static str {
    match scope {
        DecisionScope::Task => "task",
        DecisionScope::Module => "module",
    }
}

fn node_data(node: &Node) -> Value {
    json!({
        "id": node.id, "parent": node.parent, "kind": node.kind, "title": node.title,
        "x": node.x, "y": node.y, "base": node.base, "snapshot": node.snapshot,
        "route": node.route, "status": node.status, "reply": node.reply,
        "decision": node.decision, "decision_scope": scope_label(node.decision_scope),
    })
}

fn node_label(node: &Node) -> String {
    let title = node.title.lines().next().unwrap_or_default();
    let parent = node.parent.map_or(String::new(), |id| format!(" ← #{id}"));
    let status = if node.status.is_empty() {
        String::new()
    } else {
        format!(" · {}", node.status)
    };
    format!("#{} {} · {title}{status}{parent}", node.id, node.kind)
}

fn graph(project: &Project) -> Result<Output> {
    let nodes = project.nodes()?;
    let links: Vec<(i64, i64)> = project
        .db
        .prepare("SELECT src,dst FROM links ORDER BY src,dst")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut text = format!("{}\n", project.root.display());
    for node in &nodes {
        text.push_str(&node_label(node));
        text.push('\n');
    }
    for (source, target) in &links {
        text.push_str(&format!("模块连接 #{source} → #{target}\n"));
    }
    Ok(Output::new(
        json!({
            "project": project.root, "nodes": nodes.iter().map(node_data).collect::<Vec<_>>(),
            "links": links.iter().map(|(src, dst)| json!({"src":src,"dst":dst})).collect::<Vec<_>>(),
        }),
        text,
    ))
}

fn turn_events(project: &Project, id: i64) -> Result<Vec<String>> {
    Ok(project
        .db
        .prepare("SELECT body FROM events WHERE node=? ORDER BY rowid")?
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn show(project: &Project, node: &Node) -> Result<Output> {
    let mut data = node_data(node);
    let mut lines = vec![node_label(node), format!("基准 {}", node.base)];
    if !node.snapshot.is_empty() {
        lines.push(format!("快照 {}", node.snapshot));
    }
    if !node.decision.is_empty() {
        lines.push(format!(
            "结论（{}）\n{}",
            scope_label(node.decision_scope),
            node.decision
        ));
    }
    if node.kind == "Turn" {
        let worktree = project.runs.join(node.id.to_string());
        let events = turn_events(project, node.id)?;
        let records = runner::external::records(&worktree)?;
        lines.extend([
            format!("执行器 {}", node.route),
            format!("工作副本 {}", worktree.display()),
        ]);
        lines.extend(events.iter().cloned());
        for (dir, record) in &records {
            for file in &record.files {
                if let Ok(path) = file.resolve(&worktree, dir) {
                    lines.push(format!("{} {}", file.label, path.display()));
                }
            }
        }
        if !node.reply.is_empty() {
            lines.push(format!("\n{}", node.reply));
        }
        data["worktree"] = json!(worktree);
        data["events"] = json!(events);
        data["tool_results"] = json!(
            records
                .iter()
                .map(|(dir, record)| json!({
                    "directory": dir, "record": record
                }))
                .collect::<Vec<_>>()
        );
    }
    Ok(Output::new(data, lines.join("\n")))
}

fn context(project: &Project, node: &Node) -> Result<Output> {
    ensure!(node.kind == "Turn", "请指定执行轮次的节点 ID");
    let recorded = project.turn_context(node.id)?;
    let sources = recorded.sources.map(|sources| {
        sources.into_iter().map(|source| {
        let kind = match source.kind {
            ContextSourceKind::Ancestor => "ancestor",
            ContextSourceKind::TaskDecision => "task_decision",
            ContextSourceKind::ModuleDecision => "module_decision",
            ContextSourceKind::ModuleRule => "module_rule",
            ContextSourceKind::BudgetNotice => "budget_notice",
        };
        json!({"kind": kind, "node_id": source.node_id, "title": source.title, "text": source.text})
    }).collect::<Vec<_>>()
    });
    let mut text = recorded.input.clone();
    if let Some(sources) = &sources {
        text.push_str("\n\n来源");
        for source in sources {
            text.push_str(&format!(
                "\n#{} · {} · {}",
                source["node_id"],
                source["kind"].as_str().unwrap_or_default(),
                source["title"].as_str().unwrap_or_default()
            ));
        }
    }
    Ok(Output::new(
        json!({"id": node.id, "input": recorded.input, "sources": sources}),
        text,
    ))
}

fn revision(node: &Node) -> Result<&str> {
    if node.kind == "Turn" {
        ensure!(
            !node.snapshot.is_empty(),
            "执行轮次 #{} 没有已保存的快照",
            node.id
        );
        Ok(&node.snapshot)
    } else {
        Ok(&node.base)
    }
}

fn status(route: Route, explicit: Option<&Path>) -> Result<Output> {
    let path = explicit.map(Path::to_owned).or_else(last_project);
    let (state, detail) = match route {
        Route::PiChatGpt => match runner::require_pi_chatgpt() {
            Ok(()) => ("ready", "已读取 Pi 中的 ChatGPT 订阅授权".into()),
            Err(error) => (
                "login_required",
                format!("{error:#}\n使用 pinode-cli login 完成登录"),
            ),
        },
        Route::Gemini
            if std::env::var("GEMINI_API_KEY").is_ok_and(|key| !key.trim().is_empty()) =>
        {
            ("ready", "已设置 GEMINI_API_KEY".into())
        }
        Route::Gemini => ("configuration_required", "请设置 GEMINI_API_KEY".into()),
        Route::Claude => match runner::require_claude() {
            Ok(()) => ("ready", "已登录 Claude 订阅账号".into()),
            Err(error) => (
                "login_required",
                format!("{error:#}\n使用 pinode-cli login --route claude 完成登录"),
            ),
        },
        Route::Antigravity => (
            "check_in_client",
            "使用 pinode-cli login --route antigravity 在官方客户端登录".into(),
        ),
        Route::Pi => (
            "check_in_client",
            "使用 Pi 查看所选 provider 的授权状态".into(),
        ),
        _ => unreachable!(),
    };
    let project = path
        .as_ref()
        .map(|path| format!("\n工程 {}", path.display()))
        .unwrap_or_default();
    Ok(Output::new(
        json!({"route": route.name(), "status": state, "detail": detail, "project": path}),
        format!("{} · {detail}{project}", route.name()),
    ))
}

fn choose_permission(permission: acp::Permission, interactive: bool) -> String {
    let mut selected = None;
    let mut description = "取消";
    if interactive {
        eprintln!("\n{}\n{}", permission.title, permission.details);
        eprintln!("[0] 取消");
        for (index, (_, name)) in permission.options.iter().enumerate() {
            eprintln!("[{}] {name}", index + 1);
        }
        eprint!("请选择编号：");
        let _ = io::stderr().flush();
        let mut response = String::new();
        if io::stdin().read_line(&mut response).is_ok() {
            if let Some((id, name)) = response
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|index| index.checked_sub(1))
                .and_then(|index| permission.options.get(index))
            {
                selected = Some(id.clone());
                description = name;
            }
        }
    }
    let _ = permission.decision.send(selected);
    format!("权限 · {} · {description}", permission.title)
}

fn run_turn(
    project: &Project,
    parent: i64,
    prompt: &str,
    route: Route,
    model: &str,
    invocation: Option<Invocation>,
    json: bool,
) -> Result<Output> {
    let label = match route {
        Route::PiChatGpt => format!("Pi · ChatGPT 订阅 · {}", runner::GPT_MODEL),
        Route::Pi => format!("Pi · {model}"),
        _ => route.name().into(),
    };
    let parent = find_node(project, parent)?;
    let (id, base, input) = project.start(&parent, prompt, &label)?;
    let dir = project.runs.join(id.to_string());
    let root = &project.root;
    let worktree = &dir;
    let cancel = Arc::new(AtomicBool::new(false));
    let (send_event, events) = mpsc::channel();
    let (send_ui, ui) = mpsc::channel();
    let interactive = !json && io::stdin().is_terminal() && io::stderr().is_terminal();
    let mut event_log = vec![format!("开始 · {label}")];
    if !json {
        eprintln!("执行轮次 #{id} · {label}");
    }
    let result = std::thread::scope(|scope| {
        let worker = scope.spawn(move || -> Result<(String, String)> {
            if route == Route::PiChatGpt {
                runner::require_pi_chatgpt().context("使用 pinode-cli login 完成登录")?;
            }
            project::create_worktree(root, worktree, &base)?;
            let reply = match invocation {
                Some(tool) => tool.run(worktree, cancel, &send_event)?,
                None => runner::execute(
                    route,
                    worktree,
                    &input,
                    model,
                    cancel,
                    &send_event,
                    &send_ui,
                )?,
            };
            Ok((reply, project::snapshot(worktree)?))
        });
        loop {
            for event in ui.try_iter() {
                if let acp::Event::Permission(permission) = event {
                    event_log.push(choose_permission(permission, interactive));
                }
            }
            for event in events.try_iter() {
                if !json {
                    eprintln!("{event}");
                }
                event_log.push(event);
            }
            if worker.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        // The executor may have sent its last events between polling and finishing.
        event_log.extend(events.try_iter());
        worker
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("执行线程已停止")))
    });
    let success = result.is_ok();
    event_log.push(if success {
        "结束 · 已完成".into()
    } else {
        "结束 · 失败".into()
    });
    let transaction = project.db.unchecked_transaction()?;
    project.finish(id, result)?;
    {
        let mut insert = transaction.prepare("INSERT INTO events(node,body) VALUES(?,?)")?;
        for event in event_log {
            insert.execute(rusqlite::params![id, event])?;
        }
    }
    transaction.commit()?;
    let mut output = show(project, &find_node(project, id)?)?;
    output.success = success;
    Ok(output)
}

fn execute(args: &Args) -> Result<Output> {
    let Some((name, command_args)) = args.command.split_first() else {
        return Ok(Output::new(json!({"help": HELP}), HELP.into()));
    };
    let end_options = command_args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(command_args.len());
    if matches!(utf8(name)?, "help" | "--help" | "-h")
        || command_args[..end_options]
            .iter()
            .any(|arg| arg == "--help" || arg == "-h")
    {
        return Ok(Output::new(json!({"help": HELP}), HELP.into()));
    }
    let name = utf8(name)?;
    let explicit = args.project.as_deref();
    match name {
        "status" | "login" => {
            let (positional, [route]) = parse_command_args(command_args, ["--route"])?;
            let [] = exact(positional, &format!("{name} [--route ROUTE]"))?;
            let route = parse_route(route)?;
            if name == "status" {
                return status(route, explicit);
            }
            runner::login_console(route, args.json)?;
            return Ok(Output::new(
                json!({"route": route.name(), "status": "completed"}),
                format!("{} · 已完成登录流程", route.name()),
            ));
        }
        "view" | "focus" | "fit" | "expand" | "collapse" => {
            use view_control::Command;
            let command = match name {
                "view" | "fit" => {
                    let [] = positionals(command_args, name)?;
                    if name == "view" {
                        Command::Inspect
                    } else {
                        Command::Fit
                    }
                }
                _ => {
                    let [id] = positionals(command_args, &format!("{name} ID"))?;
                    let id = node_id(id)?;
                    match name {
                        "focus" => Command::Focus(id),
                        "expand" => Command::Expand(id),
                        _ => Command::Collapse(id),
                    }
                }
            };
            let state = view_control::request(&project_dir(explicit)?, command)?;
            let data = serde_json::to_value(&state)?;
            let text = format!(
                "选中 {}\n可见 {:?}\n在屏幕内 {:?}\n已折叠 {:?}\n缩放 {:.0}%\n平移 {:?}",
                state
                    .selected_id
                    .map_or_else(|| "无".into(), |id| format!("#{id}")),
                state.visible_ids,
                state.on_screen_ids,
                state.collapsed_ids,
                state.zoom * 100.,
                state.pan
            );
            return Ok(Output::new(data, text));
        }
        "graph" | "show" | "context" | "diff" | "module" | "task" | "adopt" | "run" | "test"
        | "web" | "mcp" | "blender" => {}
        _ => bail!("未知命令 {name}，请查阅 pinode-cli --help"),
    }

    let project = Project::open_cli(&project_dir(explicit)?)?;
    match name {
        "graph" => {
            let [] = positionals(command_args, "graph")?;
            graph(&project)
        }
        "show" | "context" => {
            let [id] = positionals(command_args, &format!("{name} ID"))?;
            let node = find_node(&project, node_id(id)?)?;
            if name == "show" {
                show(&project, &node)
            } else {
                context(&project, &node)
            }
        }
        "diff" => {
            let [from, to] = positionals(command_args, "diff FROM TO")?;
            let from = find_node(&project, node_id(from)?)?;
            let to = find_node(&project, node_id(to)?)?;
            let diff = project::git(
                &project.root,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    revision(&from)?,
                    revision(&to)?,
                    "--",
                ],
            )?;
            let data = json!({"from": from.id, "to": to.id, "diff": diff});
            Ok(Output::new(
                data,
                if diff.is_empty() {
                    "两个版本的文件内容相同".into()
                } else {
                    diff
                },
            ))
        }
        "module" | "task" => {
            let (parent, title) = if name == "module" {
                let [title] = positionals(command_args, "module TITLE")?;
                (None, utf8(title)?)
            } else {
                let [parent, title] = positionals(command_args, "task PARENT TITLE")?;
                (Some(find_node(&project, node_id(parent)?)?), utf8(title)?)
            };
            let id = project.add(parent.as_ref(), title)?;
            show(&project, &find_node(&project, id)?)
        }
        "adopt" => {
            let [id, scope, decision] = positionals(command_args, "adopt ID task|module TEXT")?;
            let scope = match utf8(scope)? {
                "task" => DecisionScope::Task,
                "module" => DecisionScope::Module,
                _ => bail!("结论范围需为 task 或 module"),
            };
            let id = node_id(id)?;
            project.save_decision(id, utf8(decision)?, scope)?;
            show(&project, &find_node(&project, id)?)
        }
        "run" => {
            let (positional, [route, model]) =
                parse_command_args(command_args, ["--route", "--model"])?;
            let [parent, prompt] = exact(
                positional,
                "run PARENT PROMPT [--route ROUTE] [--model PROVIDER/MODEL]",
            )?;
            let route = parse_route(route)?;
            let model = model.map(utf8).transpose()?.map(str::trim);
            ensure!(
                route == Route::Pi || model.is_none(),
                "--model 需要与 --route pi 一起使用"
            );
            ensure!(
                route != Route::Pi
                    || model.is_some_and(|model| {
                        model
                            .split_once('/')
                            .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty())
                    }),
                "--route pi 需要 --model PROVIDER/MODEL"
            );
            run_turn(
                &project,
                node_id(parent)?,
                utf8(prompt)?,
                route,
                model.unwrap_or_default(),
                None,
                args.json,
            )
        }
        "test" => {
            let [parent] = positionals(command_args, "test PARENT")?;
            run_turn(
                &project,
                node_id(parent)?,
                "运行 cargo test",
                Route::RustTests,
                "",
                None,
                args.json,
            )
        }
        "web" | "mcp" | "blender" => {
            let (parent, route, tool) = tool_invocation(name, command_args)?;
            run_turn(
                &project,
                parent,
                &tool.title(),
                route,
                "",
                Some(tool),
                args.json,
            )
        }
        _ => unreachable!(),
    }
}

fn tool_invocation(name: &str, args: &[OsString]) -> Result<(i64, Route, Invocation)> {
    match name {
        "web" => {
            let [parent, url] = positionals(args, "web PARENT URL")?;
            Ok((
                node_id(parent)?,
                Route::WebRead,
                Invocation::web(utf8(url)?)?,
            ))
        }
        "mcp" => {
            let (positional, [args, name, input]) =
                parse_command_args(args, ["--args", "--tool", "--input"])?;
            let [parent, program] = exact(
                positional,
                "mcp PARENT PROGRAM [--args JSON] [--tool NAME] [--input JSON]",
            )?;
            let args = serde_json::from_str(args.map(utf8).transpose()?.unwrap_or("[]"))
                .context("--args 需要 JSON 字符串数组")?;
            let name = name
                .map(utf8)
                .transpose()?
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
            ensure!(
                input.is_none() || name.is_some(),
                "--input 需要与 --tool 一起使用"
            );
            let arguments: Value =
                serde_json::from_str(input.map(utf8).transpose()?.unwrap_or("{}"))
                    .context("--input 需要 JSON 对象")?;
            ensure!(arguments.is_object(), "--input 需要 JSON 对象");
            let program = utf8(program)?.trim().to_owned();
            ensure!(!program.is_empty(), "请填写 MCP 服务程序");
            Ok((
                node_id(parent)?,
                Route::Mcp,
                Invocation::Mcp {
                    program,
                    args,
                    name,
                    arguments,
                },
            ))
        }
        "blender" => {
            let (positional, [program]) = parse_command_args(args, ["--program"])?;
            let [parent, source, output] =
                exact(positional, "blender PARENT SOURCE OUTPUT [--program PATH]")?;
            let source = utf8(source)?.to_owned();
            let output = utf8(output)?.to_owned();
            ensure!(
                source.to_ascii_lowercase().ends_with(".blend"),
                "请填写 .blend 源文件路径"
            );
            ensure!(
                output.to_ascii_lowercase().ends_with(".glb"),
                "请填写 .glb 输出路径"
            );
            Ok((
                node_id(parent)?,
                Route::Blender,
                Invocation::Blender {
                    source,
                    output,
                    program: program.map(PathBuf::from),
                },
            ))
        }
        _ => unreachable!(),
    }
}

fn emit(result: Result<Output>, json: bool) -> Result<bool> {
    match result {
        Ok(output) => {
            let mut stdout = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut stdout, &output.json)?;
                writeln!(stdout)?;
            } else {
                writeln!(stdout, "{}", output.text.trim_end())?;
            }
            Ok(output.success)
        }
        Err(error) => {
            if json {
                let mut stdout = io::stdout().lock();
                serde_json::to_writer_pretty(&mut stdout, &json!({"error": format!("{error:#}")}))?;
                writeln!(stdout)?;
            } else {
                writeln!(io::stderr().lock(), "{error:#}")?;
            }
            Ok(false)
        }
    }
}

fn main() -> ExitCode {
    let raw_args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = Args::parse(raw_args.iter().cloned());
    let json = match &parsed {
        Ok(args) => args.json,
        Err(_) => raw_args
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--json"),
    };
    match emit(parsed.and_then(|args| execute(&args)), json) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{error:#}");
            ExitCode::FAILURE
        }
    }
}
