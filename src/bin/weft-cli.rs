use anyhow::{Context, Result, bail, ensure};
use weft::{
    auth::{self, Provider},
    view_control::{self, Command, Element},
};
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

// Kept out of src/bin itself, where Cargo would build it as another program.
#[path = "weft-cli/flow.rs"]
mod flow;
#[path = "weft-cli/trigger.rs"]
mod trigger;

const HELP: &str = "Weft 命令行

用法  weft-cli [--project PATH] [--json] COMMAND
      weft-cli [--json] --version  显示包版本，无需工程或模型

工作流 · WORKFLOW 是工作流目录，退出码 0 完成，1 出错，3 等你处理
  flow check WORKFLOW [--product PATH]  检查定义和前置条件，一次列出全部问题
  flow start WORKFLOW --product PATH --requirement FILE
                                 为产品仓库开始一次运行，FILE 为 - 时读取标准输入
  flow list                        所有运行及状态、累计用量和费用
  flow show RUN [NODE] [--events]  节点状态、输入产出和按步骤排列的事件
  flow versions RUN [VERSION]      运行的计划版本和复核记录；带 VERSION 时给出差异和完整定义
  flow rerun RUN NODE              还原到节点开始前，从这里重跑
  flow chat WORKFLOW NODE [--run RUN] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER] --message TEXT
  flow architect [--workflow DIR] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER] --message TEXT
                                 对话，接着最近一个，没有则新建；TEXT 为 - 时读取标准输入
                                 对话里没有存过模型时须给 --model
                                 LEVEL 为推理强度，可选值随模型而定；省略时节点对话
                                 跟随节点，建图对话用 medium；给过的值随对话保存
                                 TIER 为 Codex 服务档 follow（默认，跟随用户设置）、standard
                                 或 fast，只有 Codex 模型能选后两个
  flow conversations [--all]       当前工程（--all 为全部）的对话
  flow conversation new [WORKFLOW NODE [--run RUN]] [--title T] [--model M] [--effort LEVEL] [--service-tier TIER]
  flow conversation rename ID TITLE
  flow conversation delete ID      从列表移除，内容仍留在本机运行库
  flow conversation send ID [--workflow DIR] [--model M] [--effort LEVEL] [--service-tier TIER] --message TEXT
                                 在指定对话里发消息
                                 --workflow 指定建图对话正在看的工作流，可以直接提议修改它
  flow conversation stop ID        停止正在写的回复，保留已有过程
  flow apply MESSAGE_ID workflow|rerun|ignore
                                 保存提案、仅本次应用并重跑或忽略
  flow workflows                   列出当前工程的工作流
  flow roles                       列出共享角色、版本及引用它的工作流
  flow role show|create|save|publish ...
                                 查看、自由新建、编辑保存或发布共享节点新版本
  flow node add|remove|detach-role|connect|disconnect|on-fail ...
                                 在工作流中自由增删节点、拆为本地副本与自由编辑连线
  flow node rename|copy WORKFLOW ID NEW_ID
                                 改节点 ID（引用、位置和节点对话跟随）或复制节点
  flow node move WORKFLOW ID X Y
                                 设置节点在画布上的位置，存 layout.json，不改定义
  flow layout clear WORKFLOW       清除节点位置，恢复自动排列
  flow extract-role WORKFLOW NODE --as ROLE_ID [--version VER]
                                 从已有节点提取共享角色定义到 roles/<ROLE_ID>/
  flow edit WORKFLOW NODE [--body FILE] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER]
                                 修改节点正文、订阅模型、推理强度或服务档
  flow edit NODE --run RUN --body FILE
  flow edit --run RUN --requirement FILE
                                 改一次停着的运行的节点正文或需求（FILE 为 - 时读取标准输入），
                                 不改源工作流，也不执行；输出生效要用的 rerun 或 resume 命令
  flow view WORKFLOW               导出定义、正文与推导边；移动过的节点带位置 layout
  flow preview WORKFLOW NODE [--run RUN] [--product PATH]
                                 预览实际送入模型的三层上下文（不调用模型）
  flow export-case RUN NODE [--attempt N] --out DIR
                                 从运行步骤导出固定快照与输入原件的试跑样例
  flow try --case DIR [--body FILE] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER]
                                 在隔离目录单变量独立试跑节点，不修改原运行
  flow save FILE [--dir PATH]      保存 view 的 JSON，默认写入工程 workflows/<名称>
  flow messages SCOPE [--append FILE]
  flow messages --conversation ID [--append FILE]
                                 查询或追加消息，SCOPE 指该范围最近的对话，参数均为 JSON 文件
  flow todo                        所有等你处理的事
  flow decide RUN pass|reject [--note TEXT] [--constraints TEXT] [--step ID]
                                 处理人工确认（通过时可附生效约束，打回时必填 --note）
  flow resume RUN [--more N] [--allow-extra-usage]
                                 中断、停止或回边用完后继续
  flow stop RUN                    停止运行，之后可用 resume 继续
  flow commit RUN [--message TEXT]
                                 把停着的运行里现有的改动提交到它的运行分支，被忽略的文件除外；
                                 继续运行后这个提交从分支上退回，改动仍在副本里

触发器 · 定时或 webhook，规则存在本机运行库，由常驻进程执行
  flow trigger add WORKFLOW --product PATH --requirement FILE (--cron \"分 时 日 月 周\" | --webhook) [--name T]
                                 --cron 按本机时间定时开始，错过的不补跑；--webhook 收到
                                 本机请求时开始，输出的口令只显示一次；FILE 为 - 时读取标准输入
  flow trigger list                触发器、上次没能开始的原因和常驻进程状态
  flow trigger port [N]            查看或设置 webhook 端口（只监听 127.0.0.1，默认 8737）
  flow trigger enable|disable|delete ID
  flow trigger fire ID             立即试触发一次
  flow trigger serve               常驻进程，打开的 Weft 窗口会自动启动它
  flow trigger stop                让常驻进程退出，已开始的运行照常执行

订阅登录
  auth status [claude|gpt|gemini]  检查订阅 OAuth 状态
  auth models claude|gpt|gemini   列出订阅提供方的模型 ID
  auth login claude|gpt|gemini    打开订阅登录，完成后复检

已打开的桌面窗口
  view                           查看窗口选择及画布状态
  focus ID                       定位节点
  fit                            将可见节点调整至画布中
  snapshot                       列出画面上的文字和控件：编号、类型、文字、位置
  click TARGET [--right] [--double]
                                 点击；TARGET 为 snapshot 的编号、控件文字或 x,y
  type TEXT                      向当前输入框输入，TEXT 为 - 时读取标准输入
  key CHORD                      按键或组合键，如 Enter、Ctrl+J
  scroll TARGET up|down|left|right [N]
                                 在目标上滚动 N 点（默认 200）
  drag FROM TO                   按住拖动；TO 也可写 +dx,dy 表示相对 FROM 的位移
  screenshot FILE                窗口把自己的画面存为 PNG
  以上命令只向窗口内部注入输入，不动真实鼠标键盘，也不抢焦点。
  坐标为窗口内的点。测试界面用单独的测试窗口：把 WEFT_FLOW_HOME 设为临时
  数据目录，运行 weft --background PROJECT，再在同一环境下运行这些命令。

省略 --project 时，窗口命令使用当前目录。
包含空格的路径和文本请加引号。使用 -- 结束选项。\n";

struct Output {
    json: Value,
    text: String,
    /// Exit code.
    code: u8,
}

impl Output {
    fn new(json: Value, text: String) -> Self {
        Self {
            json,
            text,
            code: 0,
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
        .map_err(|_| anyhow::anyhow!("用法  weft-cli {usage}"))
}

fn utf8(arg: &OsStr) -> Result<&str> {
    arg.to_str().context("命令参数需要有效的 Unicode 文本")
}

fn run_id(arg: &OsStr) -> Result<i64> {
    let text = utf8(arg)?;
    let id = text
        .strip_prefix('#')
        .unwrap_or(text)
        .parse()
        .context("运行 ID 需要正整数")?;
    ensure!(id > 0, "运行 ID 需要正整数");
    Ok(id)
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
    match name {
        "--version" => {
            let [] = positionals(command_args, "[--json] --version")?;
            let version = env!("CARGO_PKG_VERSION");
            Ok(Output::new(
                json!({"version": version}),
                format!("weft-cli {version}"),
            ))
        }
        "flow" => flow::run(
            command_args,
            args.project.as_deref().unwrap_or(Path::new(".")),
        ),
        "auth" => match command_args {
            [action, rest @ ..] if action == "status" && rest.len() <= 1 => {
                let providers = if let Some(name) = rest.first() {
                    let provider = Provider::parse(utf8(name)?)?;
                    vec![auth::Connection::new(provider, auth::check(provider))]
                } else {
                    auth::status_all()
                };
                let text = providers
                    .iter()
                    .map(|p| {
                        format!(
                            "{} · {} · {} · {}",
                            p.provider.name(),
                            p.provider.mode(),
                            p.state.label(),
                            p.capabilities.summary()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Ok(Output::new(json!({"providers": providers}), text))
            }
            [action, name] if action == "models" => {
                let provider = Provider::parse(utf8(name)?)?;
                let ids = auth::models(provider)?;
                Ok(Output::new(
                    json!({"provider":provider, "prefix":provider.model_prefix(), "models":ids}),
                    ids.join("\n"),
                ))
            }
            [action, name] if action == "login" => {
                let provider = Provider::parse(utf8(name)?)?;
                let result = auth::launch_login(provider)?;
                Ok(Output::new(
                    serde_json::to_value(result)?,
                    format!("{} · 已连接", provider.name()),
                ))
            }
            _ => bail!("用法  weft-cli auth status 或 auth models|login claude|gpt|gemini"),
        },
        "view" | "fit" | "focus" | "snapshot" | "click" | "type" | "key" | "scroll" | "drag"
        | "screenshot" => {
            let command = window_command(name, command_args)?;
            let project = args.project.as_deref().unwrap_or(Path::new("."));
            let state = view_control::request(project, command)?;
            let text = if state.elements.is_empty() {
                format!(
                    "页面 {} · {}\n缩放 {:.0}%\n平移 {:?}",
                    state.page,
                    state.status,
                    state.zoom * 100.,
                    state.pan
                )
            } else {
                state
                    .elements
                    .iter()
                    .map(element_line)
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Output::new(serde_json::to_value(state)?, text))
        }
        _ => bail!("未知命令 {name}，请查阅 weft-cli --help"),
    }
}

fn element_line(element: &Element) -> String {
    let [x, y, width, height] = element.rect;
    let mut line = format!("{} {} {:?}", element.id, element.kind, element.text);
    if let Some(value) = &element.value {
        line.push_str(&format!(" = {value:?}"));
    }
    if element.disabled {
        line.push_str(" (禁用)");
    }
    line.push_str(&format!(" @{x},{y} {width}x{height}"));
    line
}

fn window_command(name: &str, args: &[OsString]) -> Result<Command> {
    Ok(match name {
        "view" | "fit" | "snapshot" => {
            let [] = positionals(args, name)?;
            match name {
                "view" => Command::Inspect,
                "fit" => Command::Fit,
                _ => Command::Snapshot,
            }
        }
        "focus" => {
            let [id] = positionals(args, "focus ID")?;
            Command::Focus(utf8(id)?.to_owned())
        }
        "click" => {
            let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
            let flag = |name: &str| args[..end].iter().any(|a| a == name);
            let (right, double) = (flag("--right"), flag("--double"));
            let rest: Vec<OsString> = args
                .iter()
                .enumerate()
                .filter(|(i, a)| *i >= end || (*a != "--right" && *a != "--double"))
                .map(|(_, a)| a.clone())
                .collect();
            let [target] = positionals(&rest, "click TARGET [--right] [--double]")?;
            Command::Click {
                target: utf8(target)?.to_owned(),
                right,
                double,
            }
        }
        "type" => {
            let [text] = positionals(args, "type TEXT")?;
            let mut text = utf8(text)?.to_owned();
            if text == "-" {
                text = io::read_to_string(io::stdin())?;
                // PowerShell and here-documents add a final line break.
                text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
                if text.ends_with('\n') {
                    text.pop();
                }
            }
            Command::Type(text)
        }
        "key" => {
            let [chord] = positionals(args, "key CHORD")?;
            Command::Key(utf8(chord)?.to_owned())
        }
        "scroll" => {
            const USAGE: &str = "scroll TARGET up|down|left|right [N]";
            let mut rest = parse_command_args(args, [])?.0;
            let amount = if rest.len() == 3 {
                let text = utf8(rest.pop().context(USAGE)?)?;
                text.parse::<f32>().context("滚动距离需要数字")?
            } else {
                200.
            };
            let [target, direction] = exact(rest, USAGE)?;
            let by = match utf8(direction)? {
                "up" => [0., -amount],
                "down" => [0., amount],
                "left" => [-amount, 0.],
                "right" => [amount, 0.],
                _ => bail!("用法  weft-cli {USAGE}"),
            };
            Command::Scroll {
                target: utf8(target)?.to_owned(),
                by,
            }
        }
        "drag" => {
            let [from, to] = positionals(args, "drag FROM TO")?;
            Command::Drag {
                from: utf8(from)?.to_owned(),
                to: utf8(to)?.to_owned(),
            }
        }
        _ => {
            let [file] = positionals(args, "screenshot FILE")?;
            // The window may run from another directory.
            Command::Screenshot(std::path::absolute(file)?)
        }
    })
}

fn write_output(mut writer: impl Write, output: &Output, json: bool) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut writer, &output.json)?;
        writeln!(writer)?;
    } else {
        writeln!(writer, "{}", output.text.trim_end())?;
    }
    Ok(())
}

/// Prints the result and returns the exit code.
fn emit(result: Result<Output>, json: bool) -> Result<u8> {
    match result {
        Ok(output) => {
            write_output(io::stdout().lock(), &output, json)?;
            Ok(output.code)
        }
        Err(error) => {
            if json {
                let mut stdout = io::stdout().lock();
                serde_json::to_writer_pretty(&mut stdout, &json!({"error": format!("{error:#}")}))?;
                writeln!(stdout)?;
            } else {
                writeln!(io::stderr().lock(), "{error:#}")?;
            }
            Ok(1)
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
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_version(raw: &[&str]) -> Result<Vec<u8>> {
        let args = Args::parse(raw.iter().copied().map(OsString::from))?;
        let output = execute(&args)?;
        assert_eq!(output.code, 0);
        let mut bytes = Vec::new();
        write_output(&mut bytes, &output, args.json)?;
        Ok(bytes)
    }

    #[test]
    fn version_text() -> Result<()> {
        let bytes = render_version(&["--version"])?;
        let expected = format!("weft-cli {}\n", env!("CARGO_PKG_VERSION"));
        assert_eq!(bytes.as_slice(), expected.as_bytes());
        Ok(())
    }

    #[test]
    fn version_json() -> Result<()> {
        let bytes = render_version(&["--version", "--json"])?;
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes)?,
            json!({"version": env!("CARGO_PKG_VERSION")})
        );
        Ok(())
    }

    #[test]
    fn version_rejects_extra_positionals() {
        for raw in [
            ["--version", "extra"].as_slice(),
            &["--version", "--", "extra"],
        ] {
            let error = render_version(raw).unwrap_err();
            assert_eq!(error.to_string(), "用法  weft-cli [--json] --version");
        }
    }

    #[test]
    fn window_commands_parse() -> Result<()> {
        let parse = |raw: &[&str]| {
            let args: Vec<_> = raw[1..].iter().map(OsString::from).collect();
            window_command(raw[0], &args)
        };
        assert_eq!(parse(&["snapshot"])?, Command::Snapshot);
        assert_eq!(
            parse(&["click", "--right", "删除", "--double"])?,
            Command::Click {
                target: "删除".into(),
                right: true,
                double: true,
            }
        );
        assert_eq!(
            parse(&["click", "--", "--right"])?,
            Command::Click {
                target: "--right".into(),
                right: false,
                double: false,
            }
        );
        assert_eq!(parse(&["type", "甲 乙"])?, Command::Type("甲 乙".into()));
        assert_eq!(parse(&["key", "Ctrl+J"])?, Command::Key("Ctrl+J".into()));
        assert_eq!(
            parse(&["scroll", "3", "up", "40"])?,
            Command::Scroll {
                target: "3".into(),
                by: [0., -40.],
            }
        );
        assert_eq!(
            parse(&["drag", "检查", "+-40,30"])?,
            Command::Drag {
                from: "检查".into(),
                to: "+-40,30".into(),
            }
        );
        let Command::Screenshot(path) = parse(&["screenshot", "a.png"])? else {
            panic!("not a screenshot");
        };
        assert!(path.is_absolute());
        assert!(parse(&["scroll", "3", "sideways"]).is_err());
        assert!(parse(&["click"]).is_err());
        Ok(())
    }
}
