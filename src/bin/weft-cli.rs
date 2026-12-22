use anyhow::{Context, Result, bail, ensure};
use weft::{
    auth::{self, Provider},
    view_control,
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

const HELP: &str = "Weft 命令行

用法  weft-cli [--project PATH] [--json] COMMAND
      weft-cli [--json] --version  显示包版本，无需工程或模型

工作流 · WORKFLOW 是工作流目录，退出码 0 完成，1 出错，3 等你处理
  flow check WORKFLOW [--product PATH]  检查定义和前置条件，一次列出全部问题
  flow start WORKFLOW --product PATH --requirement FILE
                                 为产品仓库开始一次运行，FILE 为 - 时读取标准输入
  flow list                        所有运行及状态、累计用量和费用
  flow show RUN [NODE] [--events]  节点状态、输入产出和按步骤排列的事件
  flow rerun RUN NODE              还原到节点开始前，从这里重跑
  flow chat WORKFLOW NODE [--run RUN] [--model PROVIDER/MODEL] [--effort LEVEL] --message TEXT
  flow architect [--model PROVIDER/MODEL] [--effort LEVEL] --message TEXT
                                 只读对话，接着最近一个，没有则新建；TEXT 为 - 时读取标准输入
                                 对话里没有存过模型时须给 --model
                                 LEVEL 为推理强度，可选值随模型而定；省略时节点对话
                                 跟随节点，建图对话用 medium；给过的值随对话保存
  flow conversations [--all]       当前工程（--all 为全部）的对话
  flow conversation new [WORKFLOW NODE [--run RUN]] [--title T] [--model M] [--effort LEVEL]
  flow conversation rename ID TITLE
  flow conversation delete ID      从列表移除，内容仍留在本机运行库
  flow conversation send ID [--model M] [--effort LEVEL] --message TEXT
                                 在指定对话里发消息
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
  flow edit WORKFLOW NODE [--body FILE] [--model PROVIDER/MODEL] [--effort LEVEL]
                                 修改节点正文、订阅模型或推理强度
  flow view WORKFLOW               导出定义、正文与推导边；移动过的节点带位置 layout
  flow preview WORKFLOW NODE [--run RUN] [--product PATH]
                                 预览实际送入模型的三层上下文（不调用模型）
  flow export-case RUN NODE [--attempt N] --out DIR
                                 从运行步骤导出固定快照与输入原件的试跑样例
  flow try --case DIR [--body FILE] [--model PROVIDER/MODEL] [--effort LEVEL]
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

订阅登录
  auth status [claude|gpt|gemini]  检查订阅 OAuth 状态
  auth models claude|gpt|gemini   列出订阅提供方的模型 ID
  auth login claude|gpt|gemini    打开订阅登录，完成后复检

已打开的桌面窗口
  view                           查看窗口选择及画布状态
  focus ID                       定位节点
  fit                            将可见节点调整至画布中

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
        "view" | "fit" | "focus" => {
            use view_control::Command;
            let command = if name == "focus" {
                let [id] = positionals(command_args, "focus ID")?;
                Command::Focus(utf8(id)?.to_owned())
            } else {
                let [] = positionals(command_args, name)?;
                if name == "view" {
                    Command::Inspect
                } else {
                    Command::Fit
                }
            };
            let project = args.project.as_deref().unwrap_or(Path::new("."));
            let state = view_control::request(project, command)?;
            let text = format!(
                "页面 {} · {}\n缩放 {:.0}%\n平移 {:?}",
                state.page,
                state.status,
                state.zoom * 100.,
                state.pan
            );
            Ok(Output::new(serde_json::to_value(state)?, text))
        }
        _ => bail!("未知命令 {name}，请查阅 weft-cli --help"),
    }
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
    // Internal MCP server started by official CLIs. stdout carries the
    // protocol only, so it bypasses the normal output path.
    if let [name, config] = raw_args.as_slice()
        && name == "node-tools"
    {
        return match weft::serve_node_tools(Path::new(config)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let _ = writeln!(io::stderr().lock(), "{error:#}");
                ExitCode::FAILURE
            }
        };
    }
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
}
