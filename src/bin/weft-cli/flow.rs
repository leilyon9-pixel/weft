use super::{Output, exact, parse_command_args, positionals, run_id, utf8};
use anyhow::{Context, Result, bail};
use weft::flow::{self, Author, Conclusion, Flow, RunStatus, Step, Wait, tail};
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, OsString},
    fmt::Write,
    fs,
    path::Path,
};

const PREVIEW_BYTES: usize = 2000;
/// How many of a directory's files a step lists in text.
const SHOWN_FILES: usize = 20;
/// Exit code for a run that now needs the user.
const WAITING: u8 = 3;

/// What a conversation is about: building a workflow, or one of its nodes.
fn scope(
    project: &Path,
    node: Option<(&OsStr, &OsStr)>,
    run: Option<&OsStr>,
) -> Result<flow::Scope> {
    let project = weft::sys::git_root(project)?;
    Ok(match node {
        Some((path, node)) => flow::Scope::Node {
            project,
            workflow: std::path::absolute(path)?,
            node_id: utf8(node)?.into(),
            run_id: run.map(run_id).transpose()?,
        },
        None => {
            anyhow::ensure!(run.is_none(), "建图不指定 --run");
            flow::Scope::Architect { project }
        }
    })
}

/// Asks in a conversation; `-` reads the message from standard input.
fn send(
    flow: &Flow,
    conversation: i64,
    model: Option<&str>,
    effort: Option<&OsStr>,
    tier: Option<&OsStr>,
    workflow: Option<&OsStr>,
    message: Option<&OsStr>,
) -> Result<Output> {
    let message = utf8(message.context("缺少 --message")?)?;
    let text = if message == "-" {
        std::io::read_to_string(std::io::stdin().lock())?
    } else {
        message.into()
    };
    let saved = flow.send(
        conversation,
        model,
        effort.map(utf8).transpose()?,
        tier.map(utf8).transpose()?,
        workflow.map(Path::new),
        &text,
        &progress,
    )?;
    let mut out = json!(saved);
    out["conversation"] = json!(conversation);
    // A stopped turn has no reply: what comes back is the question itself.
    if saved.stopped {
        return Ok(Output::new(out, "已停止".into()));
    }
    let mut display = saved.message.content.clone();
    if let Some(asked) = flow
        .messages(conversation)?
        .iter()
        .rfind(|m| m.message.role == flow::Speaker::User)
        && !asked.process.is_empty()
    {
        out["process"] = json!(asked.process);
    }
    if let Some(p) = &saved.message.proposal_json {
        let _ = write!(display, "\n提案 #{}", saved.id);
        for change in p["changes"].as_array().into_iter().flatten() {
            let _ = write!(display, "\n- {}", change.as_str().unwrap_or_default());
        }
        out["preview"] = json!(flow::preview(p)?);
    }
    Ok(Output::new(out, display))
}

fn describe_conversation(c: &flow::Conversation, with_project: bool) -> String {
    let about = match &c.scope {
        flow::Scope::Architect { .. } => "建图".to_owned(),
        flow::Scope::Node {
            node_id, run_id, ..
        } => match run_id {
            Some(run) => format!("节点 {node_id} #{run}"),
            None => format!("节点 {node_id}"),
        },
    };
    let or_default = |value: &str| {
        if value.is_empty() {
            "默认".to_owned()
        } else {
            value.to_owned()
        }
    };
    let service_tier = match c.service_tier.as_str() {
        "" => String::new(),
        tier => format!("  ·  服务档 {}", weft::service_tier::label(tier)),
    };
    let mut line = format!(
        "#{}  {}  ·  {about}  ·  模型 {}  ·  强度 {}{}  ·  {}",
        c.id,
        c.title,
        or_default(&c.model),
        or_default(&c.effort),
        service_tier,
        c.updated
    );
    if c.busy {
        line.push_str("  ·  回复中");
    }
    if with_project {
        let _ = write!(line, "  ·  {}", c.scope.project().display());
    }
    line
}

fn conversation(args: &[OsString], project: &Path) -> Result<Output> {
    const USAGE: &str = "用法  weft-cli flow conversation new|rename|delete|send|stop";
    let Some((action, rest)) = args.split_first() else {
        bail!(USAGE);
    };
    let show = |c: flow::Conversation| {
        let text = describe_conversation(&c, false);
        Output::new(json!(c), text)
    };
    match action.to_str() {
        Some("new") => {
            let usage = "flow conversation new [WORKFLOW NODE [--run RUN]] [--title T] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER]";
            let (positional, [run, title, model, effort, tier]) =
                parse_command_args(rest, ["--run", "--title", "--model", "--effort", "--service-tier"])?;
            let node = match positional[..] {
                [] => None,
                [path, node] => Some((path, node)),
                _ => bail!("用法  weft-cli {usage}"),
            };
            let scope = scope(project, node, run)?;
            Ok(show(Flow::open()?.create_conversation(
                &scope,
                title.map(utf8).transpose()?.unwrap_or_default(),
                model.map(utf8).transpose()?,
                effort.map(utf8).transpose()?,
                tier.map(utf8).transpose()?,
            )?))
        }
        Some("rename") => {
            let [id, title] = positionals(rest, "flow conversation rename ID TITLE")?;
            let id = run_id(id)?;
            let flow = Flow::open()?;
            flow.rename_conversation(id, utf8(title)?)?;
            Ok(show(flow.conversation(id)?))
        }
        Some("delete") => {
            let [id] = positionals(rest, "flow conversation delete ID")?;
            let id = run_id(id)?;
            Flow::open()?.delete_conversation(id)?;
            Ok(Output::new(
                json!({"deleted":id}),
                format!("对话 #{id} 已从列表移除，内容仍留在本机运行库"),
            ))
        }
        Some("stop") => {
            let [id] = positionals(rest, "flow conversation stop ID")?;
            let id = run_id(id)?;
            Flow::open()?.stop_reply(id)?;
            Ok(Output::new(
                json!({"stopped":id}),
                format!("对话 #{id} 的回复已停止"),
            ))
        }
        Some("send") => {
            let (positional, [model, effort, tier, workflow, message]) = parse_command_args(
                rest,
                ["--model", "--effort", "--service-tier", "--workflow", "--message"],
            )?;
            let [id] = exact(
                positional,
                "flow conversation send ID [--workflow DIR] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER] --message TEXT",
            )?;
            let id = run_id(id)?;
            send(
                &Flow::open()?,
                id,
                model.map(utf8).transpose()?,
                effort,
                tier,
                workflow,
                message,
            )
        }
        _ => bail!(USAGE),
    }
}

pub fn run(args: &[OsString], project: &Path) -> Result<Output> {
    let Some((name, rest)) = args.split_first() else {
        bail!("请查看 weft-cli --help 中的 flow 用法");
    };
    match name.to_str() {
        Some("chat" | "architect") => {
            let (args, [run, model, effort, tier, workflow, message]) = parse_command_args(
                rest,
                ["--run", "--model", "--effort", "--service-tier", "--workflow", "--message"],
            )?;
            let scope = if name == "architect" {
                let [] = exact(
                    args,
                    "flow architect [--workflow DIR] --model MODEL [--effort LEVEL] [--service-tier TIER] --message TEXT",
                )?;
                anyhow::ensure!(run.is_none(), "建图不指定 --run");
                scope(project, None, None)?
            } else {
                let [path, node] = exact(
                    args,
                    "flow chat WORKFLOW NODE [--run RUN] --model MODEL [--effort LEVEL] [--service-tier TIER] --message TEXT",
                )?;
                scope(project, Some((path, node)), run)?
            };
            let model = model.map(utf8).transpose()?;
            let flow = Flow::open()?;
            let latest = flow.latest_conversation(&scope)?;
            // Without a model saved with the conversation, one must be named.
            anyhow::ensure!(
                model.is_some()
                    || match latest {
                        Some(id) => !flow.conversation(id)?.model.is_empty(),
                        None => false,
                    },
                "缺少 --model"
            );
            let id = match latest {
                Some(id) => id,
                None => flow.latest_or_create(&scope)?,
            };
            send(&flow, id, model, effort, tier, workflow, message)
        }
        Some("conversations") => {
            let all = match rest {
                [] => false,
                [flag] if flag == "--all" => true,
                _ => bail!("用法  weft-cli flow conversations [--all]"),
            };
            let root = (!all)
                .then(|| weft::sys::git_root(project))
                .transpose()?;
            let conversations = Flow::open()?.conversations(root.as_deref())?;
            let text = conversations
                .iter()
                .map(|c| describe_conversation(c, all))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(json!({"conversations":conversations}), text))
        }
        Some("conversation") => conversation(rest, project),
        Some("apply") => {
            let [message, choice] =
                positionals(rest, "flow apply MESSAGE_ID workflow|rerun|ignore")?;
            let mode = match utf8(choice)? {
                "workflow" => flow::Apply::Workflow,
                "rerun" => flow::Apply::Rerun,
                "ignore" => flow::Apply::Ignore,
                _ => bail!("请选择 workflow、rerun 或 ignore"),
            };
            let flow = Flow::open()?;
            let root = weft::sys::git_root(project)?;
            let result = flow.apply(&root, run_id(message)?, mode, &progress)?;
            if let Some(run) = result.run_id {
                return finished(&flow, run);
            }
            let display = result
                .workflow
                .as_ref()
                .map_or("提案已忽略".into(), |path| {
                    format!("已保存到 {}", path.display())
                });
            Ok(Output::new(json!(result), display))
        }
        Some("trigger") => super::trigger::run(rest),
        Some("workflows") => {
            let [] = positionals(rest, "flow workflows")?;
            let workflows = flow::discover(project)?;
            let text = workflows
                .iter()
                .map(|w| {
                    format!(
                        "{} · {} {}",
                        w.name,
                        w.path.display(),
                        w.error.as_deref().unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(json!({"workflows":workflows}), text))
        }
        Some("roles") => {
            let [] = positionals(rest, "flow roles")?;
            let entries = flow::discover_roles(project)?;
            let text = if entries.is_empty() {
                "当前工程还没有共享角色（roles/）".into()
            } else {
                entries
                    .iter()
                    .map(|r| {
                        let used = if r.used_by.is_empty() {
                            "未被引用".into()
                        } else {
                            r.used_by
                                .iter()
                                .map(|u| format!("{}#{} ({})", u.workflow, u.node, u.version))
                                .collect::<Vec<_>>()
                                .join("、")
                        };
                        let archived = if r.archived_versions.is_empty() {
                            String::new()
                        } else {
                            format!(" · 归档 {}", r.archived_versions.join("/"))
                        };
                        format!(
                            "{}@{} · {} · 引用：{used}{archived}",
                            r.id, r.version, r.title
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Output::new(json!({"roles": entries}), text))
        }
        Some("role") => run_role(rest, project),
        Some("node") => run_node(rest, project),
        Some("layout") => {
            let usage = "flow layout clear WORKFLOW";
            let [action, dir] = positionals(rest, usage)?;
            anyhow::ensure!(action == "clear", "用法  weft-cli {usage}");
            let dir = Path::new(dir);
            flow::Workflow::load(dir)?;
            flow::layout::clear(dir)?;
            Ok(Output::new(
                json!({"cleared":true}),
                "节点位置已清除，恢复自动排列".into(),
            ))
        }
        Some("extract-role") => {
            let usage = "flow extract-role WORKFLOW NODE --as ROLE_ID [--version VER]";
            let (positional, [role_id, version]) =
                parse_command_args(rest, ["--as", "--version"])?;
            let [workflow_dir, node_id] = exact(positional, usage)?;
            let role_id = utf8(role_id.context("缺少 --as ROLE_ID")?)?;
            let version = match version {
                Some(v) => utf8(v)?,
                None => "1.0.0",
            };
            let workflow = flow::Workflow::load(Path::new(workflow_dir))?;
            let node = workflow.node(utf8(node_id)?)?;
            let (role, dir) = flow::extract_from_node(&workflow, node, role_id, version, project)?;
            Ok(Output::new(
                json!({"role": role, "dir": dir}),
                format!(
                    "已提取共享角色 {}@{} → {}",
                    role.id,
                    role.version,
                    dir.display()
                ),
            ))
        }
        Some("edit") => {
            let (positional, [body, model, effort, tier, run, requirement]) = parse_command_args(
                rest,
                ["--body", "--model", "--effort", "--service-tier", "--run", "--requirement"],
            )?;
            if let Some(run) = run {
                anyhow::ensure!(
                    model.is_none() && effort.is_none() && tier.is_none(),
                    "--run 只能改节点正文或需求"
                );
                let id = run_id(run)?;
                let flow = Flow::open()?;
                let changed = match (positional.as_slice(), body, requirement) {
                    ([node], Some(body), None) => {
                        flow.set_body(id, utf8(node)?, &fs::read_to_string(body)?)?
                    }
                    ([], None, Some(file)) if file == "-" => {
                        let text = std::io::read_to_string(std::io::stdin().lock())?;
                        flow.set_requirement(id, &text)?
                    }
                    ([], None, Some(file)) => {
                        flow.set_requirement(id, &fs::read_to_string(file)?)?
                    }
                    _ => bail!(
                        "用法  weft-cli flow edit NODE --run RUN --body FILE，或 flow edit --run RUN --requirement FILE"
                    ),
                };
                return revised(&flow, changed, requirement.is_some());
            }
            anyhow::ensure!(requirement.is_none(), "--requirement 要和 --run 一起用");
            let [path, node] = exact(
                positional,
                "flow edit WORKFLOW NODE [--body FILE] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER]",
            )?;
            anyhow::ensure!(
                body.is_some() || model.is_some() || effort.is_some() || tier.is_some(),
                "请指定 --body、--model、--effort 或 --service-tier"
            );
            let path = Path::new(path);
            let original = flow::Workflow::load(path)?;
            let mut updated = original.clone();
            updated.edit_node(
                utf8(node)?,
                body.map(fs::read_to_string).transpose()?,
                model.map(utf8).transpose()?,
                effort.map(utf8).transpose()?,
            )?;
            if let Some(tier) = tier {
                updated.set_service_tier(utf8(node)?, utf8(tier)?)?;
            }
            updated.save_checked(path, Some(&original))?;
            Ok(Output::new(json!(updated.view()), "工作流已保存".into()))
        }
        Some("view") => {
            let [dir] = positionals(rest, "flow view WORKFLOW")?;
            let dir = Path::new(dir);
            let workflow = flow::Workflow::load(dir)?;
            let mut view = workflow.view();
            match flow::layout::load(dir) {
                Ok(mut layout) => {
                    layout.retain(|id, _| workflow.node(id).is_ok());
                    view.layout = layout;
                }
                Err(e) => eprintln!("节点位置没有读到：{e:#}"),
            }
            Ok(Output::new(
                json!(view),
                serde_json::to_string_pretty(&view)?,
            ))
        }
        Some("save") => {
            let (positional, [dir]) = parse_command_args(rest, ["--dir"])?;
            let [file] = exact(positional, "flow save FILE [--dir PATH]")?;
            let view: flow::WorkflowView = serde_json::from_slice(&fs::read(file)?)?;
            let workflow = view.into_workflow()?;
            let path = if let Some(dir) = dir {
                workflow.save(Path::new(dir))?;
                std::path::absolute(dir)?
            } else {
                workflow.save_in_project(project)?
            };
            Ok(Output::new(
                json!({"dir":path}),
                format!("已保存到 {}", path.display()),
            ))
        }
        Some("messages") => {
            let (positional, [append, conversation]) =
                parse_command_args(rest, ["--append", "--conversation"])?;
            let flow = Flow::open()?;
            let append = append
                .map(|file| -> Result<flow::Message> {
                    Ok(serde_json::from_slice(&fs::read(file)?)?)
                })
                .transpose()?;
            // A scope stands for its latest conversation.
            let id = if let Some(id) = conversation {
                let [] = exact(positional, "flow messages --conversation ID [--append FILE]")?;
                Some(flow.conversation(run_id(id)?)?.id)
            } else {
                let [scope] = exact(positional, "flow messages SCOPE [--append FILE]")?;
                let scope = serde_json::from_slice(&fs::read(scope)?)?;
                match append {
                    Some(_) => Some(flow.latest_or_create(&scope)?),
                    None => flow.latest_conversation(&scope)?,
                }
            };
            if let (Some(id), Some(message)) = (id, &append) {
                flow.append_message(id, message)?;
            }
            let messages = id.map_or_else(|| Ok(Vec::new()), |id| flow.messages(id))?;
            Ok(Output::new(
                json!({"messages":messages}),
                serde_json::to_string_pretty(&messages)?,
            ))
        }
        Some("rerun") => {
            let [run, node] = positionals(rest, "flow rerun RUN NODE")?;
            let id = run_id(run)?;
            let flow = Flow::open()?;
            flow.rerun(id, utf8(node)?, &progress)?;
            finished(&flow, id)
        }
        Some("check") => {
            let (positional, [product]) = parse_command_args(rest, ["--product"])?;
            let [workflow] = exact(positional, "flow check WORKFLOW [--product PATH]")?;
            let workflow = flow::check(Path::new(workflow), product.map(Path::new))?;
            let nodes: Vec<_> = workflow.order().iter().map(|n| &n.id).collect();
            // Report the runtime each node really resolves to, not just its provider.
            let mut capabilities = Vec::new();
            for node in workflow.nodes.iter().filter(|n| n.kind == flow::Kind::Agent) {
                let agent = workflow.agent(node)?;
                if let Some(found) =
                    weft::auth::executor_capabilities(&agent.executor, &agent.model)?
                    && !capabilities.contains(&found)
                {
                    capabilities.push(found);
                }
            }
            let scope = match product {
                Some(_) => "可以开始运行",
                None => "没有问题。加 --product 再查产品仓库的条件",
            };
            Ok(Output::new(
                json!({"name": workflow.name, "nodes": nodes, "capabilities": capabilities}),
                format!("{} · {} 个节点 · {scope}", workflow.name, nodes.len()),
            ))
        }
        Some("preview") => {
            let usage = "flow preview WORKFLOW NODE [--run RUN] [--product PATH]";
            let (positional, [run, product]) = parse_command_args(rest, ["--run", "--product"])?;
            let [workflow, node] = exact(positional, usage)?;
            let run_id = run.map(run_id).transpose()?;
            let flow = Flow::open()?;
            let product_dir = product.map(Path::new).or(Some(project));
            let layers = flow.preview(Path::new(workflow), utf8(node)?, run_id, product_dir)?;
            let text = format!(
                "=== 系统约束 ===\n{}\n=== 角色正文 ===\n{}\n=== 本次绑定 ===\n{}",
                layers.system.trim_end(),
                layers.role.trim_end(),
                layers.bindings.trim_start()
            );
            Ok(Output::new(json!(layers), text))
        }
        Some("export-case") => {
            let usage = "flow export-case RUN NODE [--attempt N] --out DIR";
            let (positional, [attempt, out]) = parse_command_args(rest, ["--attempt", "--out"])?;
            let [run, node] = exact(positional, usage)?;
            let out = out.context("缺少 --out DIR")?;
            let attempt = attempt
                .map(|v| utf8(v)?.parse::<i64>().context("--attempt 需要正整数"))
                .transpose()?;
            let id = run_id(run)?;
            let flow = Flow::open()?;
            let case = flow.export_case(id, utf8(node)?, attempt, Path::new(out))?;
            let text = format!(
                "已导出样例 {} → {}\n来源 运行 #{} · 节点 {} · 第 {} 次 · {} 份输入",
                case.name,
                Path::new(out).display(),
                case.source.run,
                case.source.node,
                case.source.attempt,
                case.inputs.len()
            );
            Ok(Output::new(
                json!({"out": Path::new(out), "case": case}),
                text,
            ))
        }
        Some("try") => {
            let usage =
                "flow try --case DIR [--body FILE] [--model PROVIDER/MODEL] [--effort LEVEL] [--service-tier TIER]";
            let (positional, [case_dir, body_file, model, effort, tier]) =
                parse_command_args(rest, ["--case", "--body", "--model", "--effort", "--service-tier"])?;
            let [] = exact(positional, usage)?;
            let case_dir = std::path::PathBuf::from(case_dir.context("缺少 --case DIR")?);
            let options = flow::TrialOptions {
                case_dir,
                body_file: body_file.map(std::path::PathBuf::from),
                model: model.map(|v| Ok::<_, anyhow::Error>(utf8(v)?.to_owned())).transpose()?,
                effort: effort.map(utf8).transpose()?.map(str::to_owned),
                service_tier: tier.map(utf8).transpose()?.map(str::to_owned),
                timeout_minutes: None,
            };
            let report = flow::run_trial(&options, &progress)?;
            let changed = if report.changed.is_empty() {
                "无（原样复验）".to_owned()
            } else {
                report.changed.join("、")
            };
            let mut text = format!(
                "试跑 {} · 节点 {} · 模型 {} · 强度 {}\n替换变量：{changed}\n基准：{}（{}）\n试跑：{}（{}）",
                report.case_name,
                report.node,
                report.model,
                weft::effort::label(&report.effort),
                report.baseline.status.as_str(),
                if report.baseline.reason.is_empty() {
                    "通过"
                } else {
                    &report.baseline.reason
                },
                report.trial.status.as_str(),
                if report.trial.reason.is_empty() {
                    "通过"
                } else {
                    &report.trial.reason
                }
            );
            if report.service_tier != weft::service_tier::FOLLOW {
                let _ = write!(text, "\n服务档：{}", weft::service_tier::label(&report.service_tier));
            }
            if let Some(notice) = report.notice {
                let _ = write!(text, "\n提示：{notice}");
            }
            if let Some(layer) = report.trial.failure_layer {
                let _ = write!(text, "\n失败层次：{layer}");
            }
            if !report.blocked_commands.is_empty() {
                let _ = write!(text, "\n试跑已禁用命令：{}", report.blocked_commands.join("、"));
            }
            if !report.trial.denied.is_empty() {
                let _ = write!(text, "\n被拦截调用：{}", report.trial.denied.join("；"));
            }
            let _ = write!(
                text,
                "\n结论对比：{}",
                if report.comparison.same_verdict {
                    "与基准一致"
                } else {
                    "与基准不同"
                }
            );
            Ok(Output::new(json!(report), text))
        }
        Some("start") => {
            let usage = "flow start WORKFLOW --product PATH --requirement FILE";
            let (positional, [product, requirement]) =
                parse_command_args(rest, ["--product", "--requirement"])?;
            let [workflow] = exact(positional, usage)?;
            let flow = Flow::open()?;
            let product = Path::new(product.context("缺少 --product")?);
            let requirement = requirement.context("缺少 --requirement")?;
            let workflow = Path::new(workflow);
            let id = if requirement == "-" {
                flow.start_text(
                    workflow,
                    product,
                    &std::io::read_to_string(std::io::stdin().lock())?,
                    &progress,
                )?
            } else {
                flow.start(workflow, product, Path::new(requirement), &progress)?
            };
            finished(&flow, id)
        }
        Some("decide") => {
            let usage = "flow decide RUN pass|reject [--note TEXT] [--constraints TEXT]";
            let (positional, [note, constraints, step]) =
                parse_command_args(rest, ["--note", "--constraints", "--step"])?;
            let [run, verdict] = exact(positional, usage)?;
            let pass = match verdict.to_str() {
                Some("pass") => true,
                Some("reject") => false,
                _ => bail!("用法  weft-cli {usage}"),
            };
            let note = note.map(utf8).transpose()?.unwrap_or_default();
            let constraints = constraints.map(utf8).transpose()?.unwrap_or_default();
            let id = run_id(run)?;
            let flow = Flow::open()?;
            flow.decide_step(
                id,
                step.map(run_id).transpose()?,
                pass,
                note,
                constraints,
                &progress,
            )?;
            finished(&flow, id)
        }
        Some("resume") => {
            const EXTRA: &str = "--allow-extra-usage";
            let usage = "flow resume RUN [--more N] [--allow-extra-usage]";
            let (extra, rest): (Vec<_>, Vec<_>) = rest.iter().cloned().partition(|a| a == EXTRA);
            let (positional, [more]) = parse_command_args(&rest, ["--more"])?;
            let [run] = exact(positional, usage)?;
            let more = more
                .map(|n| utf8(n)?.parse().context("--more 需要正整数"))
                .transpose()?;
            let id = run_id(run)?;
            let flow = Flow::open()?;
            flow.resume(id, more, !extra.is_empty(), &progress)?;
            finished(&flow, id)
        }
        Some("commit") => {
            let (positional, [message]) = parse_command_args(rest, ["--message"])?;
            let [run] = exact(positional, "flow commit RUN [--message TEXT]")?;
            let message = message.map(utf8).transpose()?;
            let id = run_id(run)?;
            let flow = Flow::open()?;
            let commit = flow.commit(id, message)?;
            let run = flow.run(id)?;
            let text = match &commit {
                Some(commit) => format!(
                    "#{id} 已提交到 {}：{commit}\n继续运行后这个提交会从运行分支上退回，改动仍在副本里",
                    run.branch
                ),
                None => format!("#{id} 没有可提交的改动"),
            };
            Ok(Output::new(json!({"run": run, "commit": commit}), text))
        }
        Some("stop") => {
            let [run] = positionals(rest, "flow stop RUN")?;
            let id = run_id(run)?;
            let flow = Flow::open()?;
            flow.stop(id)?;
            let run = flow.run(id)?;
            let text = match run.status {
                RunStatus::Stopped => "已停止",
                _ => "已请求停止，正在执行的节点随即结束",
            };
            Ok(Output::new(json!({"run": run}), format!("#{id} {text}")))
        }
        Some("todo") => {
            let [] = positionals(rest, "flow todo")?;
            let flow = Flow::open()?;
            let mut items = Vec::new();
            let mut text = String::new();
            for run in flow.runs()? {
                if let Some((item, line)) = pending(&flow, &run)? {
                    items.push(item);
                    text.push_str(&line);
                }
            }
            if items.is_empty() {
                text.push_str("没有等你处理的事");
            }
            Ok(Output::new(json!({"items": items}), text))
        }
        Some("list") => {
            let [] = positionals(rest, "flow list")?;
            let flow = Flow::open()?;
            let mut text = String::new();
            let mut items = Vec::new();
            for run in flow.runs()? {
                let total = flow.total(run.id)?;
                let _ = writeln!(
                    text,
                    "#{} {} · {} · {} · {} · 用量 {} · 费用 ${:.4}",
                    run.id,
                    state(&run),
                    run.name,
                    run.requirement,
                    run.updated,
                    grouped(total.tokens()),
                    total.cost
                );
                let mut item = serde_json::to_value(&run)?;
                item["usage"] = json!({
                    "input": total.input,
                    "output": total.output,
                    "cache_read": total.cache_read,
                    "cache_write": total.cache_write,
                    "total": total.tokens(),
                });
                item["cost"] = json!(total.cost);
                items.push(item);
            }
            if items.is_empty() {
                text.push_str("还没有运行");
            }
            Ok(Output::new(json!({"runs": items}), text))
        }
        Some("show") => {
            let (flags, args): (Vec<_>, Vec<_>) = rest.iter().partition(|a| *a == "--events");
            let (id, node) = match args.as_slice() {
                [run] => (run_id(run)?, None),
                [run, node] => (run_id(run)?, Some(utf8(node)?)),
                _ => bail!("用法  weft-cli flow show RUN [NODE] [--events]"),
            };
            let flow = Flow::open()?;
            let mut out = match node {
                Some(node) => show_node(&flow, id, node)?,
                None => show(&flow, id)?,
            };
            if !flags.is_empty() {
                let mut events = Vec::new();
                for step in flow
                    .steps(id)?
                    .iter()
                    .filter(|s| node.is_none_or(|n| n == s.node))
                {
                    for event in flow.events(step.id, 0)? {
                        let _ = write!(
                            out.text,
                            "\n{} #{}.{} {} {}",
                            step.node, step.id, event.seq, event.kind, event.payload
                        );
                        events.push(event);
                    }
                }
                out.json["events"] = json!(events);
            }
            Ok(out)
        }
        Some("versions") => {
            let usage = "flow versions RUN [VERSION]";
            let (id, version) = match rest {
                [run] => (run_id(run)?, None),
                [run, version] => (run_id(run)?, Some(run_id(version)?)),
                _ => bail!("用法  weft-cli {usage}"),
            };
            let flow = Flow::open()?;
            flow.run(id)?;
            match version {
                Some(version) => show_version(&flow, id, version),
                None => versions(&flow, id),
            }
        }
        _ => bail!("请查看 weft-cli --help 中的 flow 用法"),
    }
}

/// What was changed about a run, and the command that gets it used.
fn revised(flow: &Flow, changed: flow::Revised, requirement: bool) -> Result<Output> {
    let id = changed.run;
    let run = flow.run(id)?;
    let next = match (&changed.rerun, run.wait) {
        (Some(node), _) => Some(format!("flow rerun {id} {node}")),
        (None, Some(Wait::Confirm)) => Some(format!("flow decide {id} pass|reject --note TEXT")),
        (None, Some(Wait::Exhausted)) => Some(format!("flow resume {id} --more N")),
        (None, _) => changed.resume.then(|| format!("flow resume {id}")),
    };
    let mut text = match changed.version {
        Some(version) => format!("#{id} 已改节点正文，计划 v{version}，还没有执行"),
        None => format!("#{id} 已改需求「{}」，还没有执行", run.requirement),
    };
    let unread = requirement
        && !flow
            .workflow(id)?
            .nodes
            .iter()
            .any(|n| n.reads.iter().any(|r| r == flow::REQUIREMENT));
    if unread {
        text.push_str("\n这个计划里没有节点读需求，改动只影响显示");
    } else if let Some(next) = &next {
        let _ = write!(text, "\n下一步：{next}");
        if changed.rerun.is_some() && changed.resume {
            let _ = write!(text, "（上次中断在这一步，flow resume {id} 也可以）");
        }
    } else {
        text.push_str("\n运行已经结束，没有步骤会再用到这次改动");
    }
    if changed.items_kept {
        text.push_str("\n清单里已做完的项用的是改动前的内容，不会重做");
    }
    let mut json = json!(changed);
    json["next"] = json!(next.filter(|_| !unread));
    Ok(Output::new(json, text))
}

/// The evidence a review rests on, one line each.
fn evidence_lines(review: &flow::Revision) -> String {
    review
        .evidence
        .as_array()
        .into_iter()
        .flatten()
        .fold(String::new(), |mut text, item| {
            let _ = writeln!(
                text,
                "  依据 {} · {}",
                item["name"].as_str().unwrap_or_default(),
                item["path"].as_str().unwrap_or_default()
            );
            text
        })
}

/// Every version of a run's plan and every review of it, oldest first.
fn versions(flow: &Flow, id: i64) -> Result<Output> {
    let current = flow.plan_version(id)?;
    let steps = flow.steps(id)?;
    let mark = |version: i64| if version == current { " · 当前" } else { "" };
    let mut text = format!("v1 · 启动时的定义{}\n", mark(1));
    let revisions = flow.revisions(id)?;
    for revision in &revisions {
        let head = revision.version.map_or_else(
            || "复核".to_owned(),
            |v| format!("v{v}（基于 v{}）", revision.parent),
        );
        let _ = write!(
            text,
            "{head} · {} · {}",
            revision.source.as_str(),
            revision.verdict.as_str()
        );
        if let Some(step) = steps.iter().find(|s| Some(s.id) == revision.step) {
            let _ = write!(text, " · 起于 {}#{}", step.node, step.attempt);
        }
        let _ = write!(text, " · {}", revision.created);
        if revision.withdrawn {
            text.push_str(" · 已撤回");
        }
        let _ = writeln!(text, "{}", revision.version.map_or("", mark));
        for (label, value) in [("理由", &revision.reason), ("预期", &revision.expected)] {
            if !value.is_empty() {
                let _ = writeln!(text, "  {label} {value}");
            }
        }
        if let Some(outcome) = revision.outcome {
            let _ = writeln!(text, "  实测 {}", outcome.as_str());
        }
        text.push_str(&evidence_lines(revision));
        for change in revision.changes.as_array().into_iter().flatten() {
            let _ = writeln!(text, "  改动 {}", change.as_str().unwrap_or_default());
        }
    }
    Ok(Output::new(
        json!({"current": current, "revisions": revisions}),
        text,
    ))
}

/// One version in full: how it differs from the one before and its definition.
fn show_version(flow: &Flow, id: i64, version: i64) -> Result<Output> {
    let view = flow.definition(id, version)?.view();
    let revision = flow
        .revisions(id)?
        .into_iter()
        .find(|r| r.version == Some(version));
    let diff = revision.as_ref().map_or("", |r| r.diff.as_str());
    let text = format!("{diff}{}", serde_json::to_string_pretty(&view)?);
    Ok(Output::new(
        json!({"version": version, "revision": revision, "definition": view}),
        text,
    ))
}

pub(super) fn progress(text: &str) {
    eprintln!("{text}");
}

/// The state of a run that this command has just executed.
pub(super) fn finished(flow: &Flow, id: i64) -> Result<Output> {
    let mut output = show(flow, id)?;
    let run = flow.run(id)?;
    output.code = match run.status {
        RunStatus::Done => 0,
        RunStatus::Waiting => WAITING,
        RunStatus::Running | RunStatus::Stopped => 1,
    };
    if let Some((_, text)) = pending(flow, &run)? {
        let _ = write!(output.text, "\n\n{text}");
    }
    Ok(output)
}

/// What a waiting run needs from the user, and the command that gives it.
fn pending(flow: &Flow, run: &flow::Run) -> Result<Option<(Value, String)>> {
    let Some(wait) = run.wait else {
        return Ok(None);
    };
    let id = run.id;
    let action = match wait {
        Wait::Confirm => format!("flow decide {id} pass|reject --note TEXT"),
        Wait::Exhausted => format!("flow resume {id} --more N"),
        Wait::Failed | Wait::Interrupted => format!("处理原因后 flow resume {id}"),
        Wait::Help => format!("处理后 flow resume {id}，按当前计划打回"),
        Wait::ExtraUsage => {
            format!("等套餐额度恢复后 flow resume {id}，或加 --allow-extra-usage 允许额外扣费")
        }
    };
    let steps = flow.steps(id)?;
    let step = steps.last();
    let reason = step.map_or("", |s| s.reason.as_str());
    let node = step.map_or("", |s| s.node.as_str());
    let mut text = format!(
        "#{id} {} · {} · {node} {reason}\n  {action}\n",
        wait.as_str(),
        run.requirement
    );
    let materials = match step {
        Some(step) if wait == Wait::Confirm => flow.inputs(step.id)?,
        _ => vec![],
    };
    for input in &materials {
        let _ = writeln!(text, "  看 {} · {}", input.name, input.path.display());
    }
    // What the last review made of it, for a wait it has something to say to.
    let review = flow.revisions(id)?.into_iter().rfind(|r| {
        r.source == Author::Ai
            && !r.withdrawn
            && match wait {
                Wait::Help | Wait::Exhausted => true,
                Wait::Interrupted | Wait::ExtraUsage => {
                    r.verdict == Conclusion::Cut && r.step == step.map(|s| s.id)
                }
                Wait::Confirm | Wait::Failed => false,
            }
    });
    if let Some(review) = &review {
        let _ = writeln!(
            text,
            "  复核 {}：{}",
            review.verdict.as_str(),
            review.reason
        );
        text.push_str(&evidence_lines(review));
    }
    let item = json!({
        "run": id, "wait": wait, "requirement": run.requirement, "node": node,
        "reason": reason, "action": action, "materials": materials, "review": review,
    });
    Ok(Some((item, text)))
}

fn state(run: &flow::Run) -> String {
    match (run.wait, &run.ending) {
        (Some(wait), _) => format!("{}（{}）", run.status.as_str(), wait.as_str()),
        (None, Some(ending)) => ending.conclusion.clone(),
        (None, None) => run.status.as_str().into(),
    }
}

fn usage_line(total: &flow::Total) -> String {
    format!("{} 个 token · ${:.4}", grouped(total.tokens()), total.cost)
}

/// A count with thousands separators, such as `1,234,567`.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

fn show(flow: &Flow, id: i64) -> Result<Output> {
    let run = flow.run(id)?;
    let steps = flow.steps(id)?;
    let workflow = flow.workflow(id)?;
    let total = flow.total(id)?.cost;
    let version = flow.plan_version(id)?;
    let reviews: Vec<_> = flow
        .revisions(id)?
        .into_iter()
        .filter(|r| r.source == Author::Ai)
        .collect();
    let mut text = format!(
        "#{id} {} · {}\n需求 {}\n产品 {} · 分支 {}\n副本 {}\n",
        state(&run),
        run.name,
        run.requirement,
        run.product,
        run.branch,
        flow.product(id).display()
    );
    if let Some(origin) = &run.origin {
        let _ = writeln!(
            text,
            "来源 触发器 #{} {}（{}）",
            origin.trigger, origin.name, origin.kind
        );
    }
    if let Some(ending) = &run.ending {
        let _ = writeln!(text, "结论 {} · {}", ending.conclusion, ending.reason);
    }
    if version > 1 || !reviews.is_empty() {
        let _ = write!(text, "计划 v{version}");
        if let Some(last) = reviews.iter().rfind(|r| !r.withdrawn) {
            let _ = write!(
                text,
                " · 最近复核 {}：{}",
                last.verdict.as_str(),
                last.reason
            );
        }
        text.push_str(&format!("（flow versions {id}）\n"));
    }
    let mut nodes = Vec::new();
    for (node, step) in flow::progress(&workflow, &steps) {
        let _ = write!(text, "  {} {} · ", node.id, node.title);
        let _ = match step {
            Some(step) => write!(
                text,
                "第 {} 次 · {} {}",
                step.attempt,
                step.status.as_str(),
                note(step)
            ),
            None => write!(text, "未运行"),
        };
        let loops = flow::loops(node, &steps);
        if let Some((used, allowed)) = loops {
            let _ = write!(text, " · 回边 {used} / {allowed}");
        }
        if let Some(item) = step.and_then(|s| s.item.as_ref()) {
            let _ = write!(text, " · {}", item.label());
        }
        text.push('\n');
        nodes.push(json!({
            "id": node.id, "title": node.title, "kind": node.kind, "latest": step,
            "loops": loops.map(|(used, allowed)| json!({"used": used, "allowed": allowed})),
        }));
    }
    let _ = write!(text, "用量折算 ${total:.4}（按 API 价，不等于实际扣费）");
    Ok(Output::new(
        json!({"run": run, "worktree": flow.product(id), "nodes": nodes, "cost": total,
            "version": version, "reviews": reviews}),
        text,
    ))
}

fn note(step: &Step) -> String {
    match &step.ending {
        Some(ending) => format!("结束运行：{}", ending.conclusion),
        None if step.reason.is_empty() => step.activity.clone(),
        None => step.reason.clone(),
    }
}

fn show_node(flow: &Flow, run: i64, node: &str) -> Result<Output> {
    let workflow = flow.workflow(run)?;
    let all_steps = flow.steps(run)?;
    // A step of a withdrawn plan keeps its history under its ID.
    let (node, title) = match workflow.node(node) {
        Ok(found) => (found.id.as_str(), found.title.as_str()),
        Err(_) if all_steps.iter().any(|s| s.node == node) => (node, node),
        Err(error) => return Err(error),
    };
    let mut text = format!("{node} {title}\n");
    let mut shown = Vec::new();
    for step in all_steps.iter().filter(|s| s.node == node) {
        let dir = flow.step_dir(run, step.id);
        let _ = writeln!(
            text,
            "\n第 {} 次 · {} · {} {}\n开始 {} · 结束 {}\n目录 {}",
            step.attempt,
            step.trigger.as_str(),
            step.status.as_str(),
            note(step),
            step.started,
            step.finished.as_deref().unwrap_or("—"),
            dir.display()
        );
        if let Some(item) = &step.item {
            let _ = writeln!(text, "{}", item.label());
        }
        if step.usage["cost"].is_number() {
            let _ = writeln!(text, "用量 {}", usage_line(&flow::Total::of(&step.usage)));
        }
        for call in step.denied.as_array().into_iter().flatten() {
            let _ = writeln!(text, "被拦 {}", call.as_str().unwrap_or_default());
        }
        let definition = workflow.node(node).ok();
        let progress = flow.progress(step, definition)?;
        // Told apart from the step's own times, which a person's wait has too.
        let works = definition.is_none_or(|n| n.kind != flow::Kind::Human);
        let files = match works {
            // A run whose copy is gone still shows the rest.
            true => flow.file_scan(run, step)?.run().ok(),
            false => None,
        };
        if works {
            let _ = writeln!(
                text,
                "进展 {}",
                flow::progress_line(&progress, progress.elapsed_seconds)
            );
            for task in &progress.tasks {
                let state = match task.status {
                    flow::TaskStatus::Done => "已完成",
                    flow::TaskStatus::Doing => "进行中",
                    flow::TaskStatus::Todo => "未开始",
                };
                let _ = writeln!(text, "  [{state}] {}", task.text);
            }
            for (directory, files) in flow::by_directory(files.as_deref().unwrap_or_default()) {
                let place = if directory.is_empty() { "." } else { directory };
                let _ = writeln!(text, "  文件 {place}/ · {} 个", files.len());
                for file in files.iter().take(SHOWN_FILES) {
                    let mark = if file.new { "新增" } else { "修改" };
                    let _ = writeln!(text, "    {mark} {}", file.path);
                }
                if files.len() > SHOWN_FILES {
                    let _ = writeln!(text, "    … 全部见 --json");
                }
            }
        }
        let inputs = flow.inputs(step.id)?;
        let mut shown_inputs = Vec::new();
        for input in &inputs {
            let from = flow::source_label(input, &all_steps);
            let fp = flow::short_fingerprint(&input.fingerprint);
            let kind = if input.feedback { " · 打回材料" } else { "" };
            let _ = writeln!(
                text,
                "输入 {} · 来源 {from} · 指纹 {fp}{kind} · {}",
                input.name,
                input.path.display()
            );
            let mut item = json!(input);
            item["from"] = json!(from);
            if let Some(found) = flow::picture_at(&input.path) {
                item["image"] = json!(found.mime);
            }
            shown_inputs.push(item);
        }
        let mut outputs = Vec::new();
        for output in flow.outputs(step.id)? {
            let fp = flow::short_fingerprint(&output.fingerprint);
            // A picture is told by where it is and what it is, not printed.
            if let Some(found) = flow::picture_at(&output.path) {
                let _ = writeln!(
                    text,
                    "产出 {} · 指纹 {fp} · {}\n图片 {}",
                    output.name,
                    output.path.display(),
                    found.mime
                );
                outputs.push(json!({
                    "name": output.name, "path": output.path, "fingerprint": output.fingerprint,
                    "image": found.mime,
                }));
                continue;
            }
            let content = fs::read(&output.path)?;
            let content = String::from_utf8_lossy(&content);
            let content = content.trim_end();
            let preview = tail(content, PREVIEW_BYTES);
            let cut = if preview.len() < content.len() {
                "（只显示结尾）\n"
            } else {
                ""
            };
            let _ = writeln!(
                text,
                "产出 {} · 指纹 {fp} · {}\n{cut}{preview}",
                output.name,
                output.path.display()
            );
            outputs.push(json!({
                "name": output.name, "path": output.path, "fingerprint": output.fingerprint,
                "text": preview, "truncated": !cut.is_empty(),
            }));
        }
        let mut value: Value = json!(step);
        value["dir"] = json!(dir);
        if works {
            value["progress"] = json!(progress);
            value["progress"]["files"] = json!(files);
        }
        value["inputs"] = json!(shown_inputs);
        value["outputs"] = json!(outputs);
        shown.push(value);
    }
    if shown.is_empty() {
        text.push_str("还没有运行");
    }
    Ok(Output::new(json!({"id": node, "steps": shown}), text))
}

fn parse_kv_list(raw: Option<&std::ffi::OsStr>) -> Result<std::collections::BTreeMap<String, String>> {
    let mut map = std::collections::BTreeMap::new();
    let Some(raw) = raw else { return Ok(map) };
    let text = utf8(raw)?;
    for part in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (k, v) = part
            .split_once('=')
            .with_context(|| format!("需要写成 键=值 的格式：{part}"))?;
        map.insert(k.trim().to_owned(), v.trim().to_owned());
    }
    Ok(map)
}

fn run_role(args: &[OsString], project: &Path) -> Result<Output> {
    let Some((sub, rest)) = args.split_first() else {
        bail!("用法  flow role show|create|save|publish ...");
    };
    match sub.to_str() {
        Some("show") => {
            let [spec] = positionals(rest, "flow role show ID[@VER]")?;
            let role = flow::Role::load_spec(project, utf8(spec)?)?;
            let mut out = json!(role);
            out["body"] = json!(role.body);
            let text = format!(
                "{}@{} · {}\n\n{}",
                role.id,
                role.version,
                role.title,
                role.body.trim_end()
            );
            Ok(Output::new(out, text))
        }
        Some("create") => {
            let usage = "flow role create ID --title TITLE --body FILE [--summary TEXT] [--maintainer TEXT] [--writes]";
            let mut flags = Vec::new();
            let mut writes = false;
            for arg in rest {
                if arg == "--writes" {
                    writes = true;
                } else {
                    flags.push(arg.clone());
                }
            }
            let (positional, [title, body, summary, maintainer]) =
                parse_command_args(&flags, ["--title", "--body", "--summary", "--maintainer"])?;
            let [id] = exact(positional, usage)?;
            let id = utf8(id)?;
            let title = utf8(title.context("缺少 --title")?)?;
            let body_path = utf8(body.context("缺少 --body")?)?;
            let body_text = if body_path == "-" {
                std::io::read_to_string(std::io::stdin().lock())?
            } else {
                fs::read_to_string(body_path)?
            };
            let mut role = flow::Role::template(id, title, &body_text);
            if let Some(s) = summary {
                role.summary = utf8(s)?.to_owned();
            }
            if let Some(m) = maintainer {
                role.maintainer = utf8(m)?.to_owned();
            }
            role.writes = writes;
            let dir = flow::Role::create(project, role.clone())?;
            let mut out = json!({"role": role, "dir": dir});
            out["role"]["body"] = json!(role.body);
            Ok(Output::new(
                out,
                format!("已创建共享角色 {}@{} → {}", role.id, role.version, dir.display()),
            ))
        }
        Some("save") => {
            let usage = "flow role save ID [--title TITLE] [--body FILE] [--summary TEXT] [--maintainer TEXT]";
            let (positional, [title, body, summary, maintainer]) =
                parse_command_args(rest, ["--title", "--body", "--summary", "--maintainer"])?;
            let [id] = exact(positional, usage)?;
            let mut role = flow::Role::load_current(project, utf8(id)?)?;
            if let Some(t) = title {
                role.title = utf8(t)?.to_owned();
            }
            if let Some(b) = body {
                let p = utf8(b)?;
                role.body = if p == "-" {
                    std::io::read_to_string(std::io::stdin().lock())?
                } else {
                    fs::read_to_string(p)?
                };
            }
            if let Some(s) = summary {
                role.summary = utf8(s)?.to_owned();
            }
            if let Some(m) = maintainer {
                role.maintainer = utf8(m)?.to_owned();
            }
            let dir = role.save_in_place(project)?;
            let mut out = json!({"role": role, "dir": dir});
            out["role"]["body"] = json!(role.body);
            Ok(Output::new(
                out,
                format!("已保存共享角色 {}@{}", role.id, role.version),
            ))
        }
        Some("publish") => {
            let usage = "flow role publish ID --version VER [--title TITLE] [--body FILE] [--summary TEXT]";
            let (positional, [version, title, body, summary]) =
                parse_command_args(rest, ["--version", "--title", "--body", "--summary"])?;
            let [id] = exact(positional, usage)?;
            let new_ver = utf8(version.context("缺少 --version")?)?;
            let mut role = flow::Role::load_current(project, utf8(id)?)?;
            if let Some(t) = title {
                role.title = utf8(t)?.to_owned();
            }
            if let Some(b) = body {
                let p = utf8(b)?;
                role.body = if p == "-" {
                    std::io::read_to_string(std::io::stdin().lock())?
                } else {
                    fs::read_to_string(p)?
                };
            }
            if let Some(s) = summary {
                role.summary = utf8(s)?.to_owned();
            }
            let dir = role.publish_new_version(project, new_ver)?;
            let mut out = json!({"role": role, "dir": dir});
            out["role"]["body"] = json!(role.body);
            Ok(Output::new(
                out,
                format!("已发布共享角色 {}@{}（旧版本已归档）", role.id, role.version),
            ))
        }
        _ => bail!("未知 role 子命令，支持 show、create、save、publish"),
    }
}

/// Positions are cosmetic and the definition is already saved, so one that
/// could not be updated is only reported.
fn warn_position(result: Result<()>) {
    if let Err(e) = result {
        eprintln!("节点已保存，但位置或对话没有跟上：{e:#}");
    }
}

fn run_node(args: &[OsString], project: &Path) -> Result<Output> {
    let Some((sub, rest)) = args.split_first() else {
        bail!("用法  flow node add|remove|rename|copy|move|detach-role|connect|disconnect|on-fail ...");
    };
    match sub.to_str() {
        Some("add") => {
            let usage = "flow node add WORKFLOW ID [--title TITLE] [--kind agent|command|human] [--body FILE] [--role ID@VER] [--bind SLOT=SRC,...] [--knowledge SLOT=FILE,...] [--reads REF,...] [--model PROVIDER/MODEL] [--writes]";
            let mut flags = Vec::new();
            let mut writes = false;
            for arg in rest {
                if arg == "--writes" {
                    writes = true;
                } else {
                    flags.push(arg.clone());
                }
            }
            let (positional, [title, kind, body, role_spec, bind, knowledge, reads, model]) =
                parse_command_args(
                    &flags,
                    [
                        "--title",
                        "--kind",
                        "--body",
                        "--role",
                        "--bind",
                        "--knowledge",
                        "--reads",
                        "--model",
                    ],
                )?;
            let [wf_path, node_id] = exact(positional, usage)?;
            let wf_path = Path::new(wf_path);
            let node_id = utf8(node_id)?;
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            if let Some(spec) = role_spec {
                updated.add_role_node(
                    project,
                    node_id,
                    title.map(utf8).transpose()?,
                    utf8(spec)?,
                    parse_kv_list(bind)?,
                    parse_kv_list(knowledge)?,
                    model.map(utf8).transpose()?,
                )?;
                // Checked against the project's roles, which a workflow kept
                // elsewhere cannot find from its own folder.
                if let Some(issue) = updated
                    .role_issues(project)
                    .into_iter()
                    .find(|i| i.node.as_deref() == Some(node_id))
                {
                    bail!(issue.message);
                }
            } else {
                let kind = match kind.map(utf8).transpose()? {
                    None | Some("agent") => flow::Kind::Agent,
                    Some("command") => flow::Kind::Command,
                    Some("human") => flow::Kind::Human,
                    Some(other) => bail!("未知节点类型 {other}，可选 agent、command、human"),
                };
                let body_text = match body {
                    Some(b) => {
                        let p = utf8(b)?;
                        if p == "-" {
                            std::io::read_to_string(std::io::stdin().lock())?
                        } else {
                            fs::read_to_string(p)?
                        }
                    }
                    None => format!("执行节点「{}」任务。\n", title.and_then(|t| t.to_str()).unwrap_or(node_id)),
                };
                let reads_vec: Vec<String> = match reads {
                    Some(r) => utf8(r)?
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    None => vec!["run.requirement".into()],
                };
                let mut node = flow::Node::new(
                    node_id,
                    title.map(utf8).transpose()?.unwrap_or(node_id),
                    kind,
                );
                node.reads = reads_vec;
                node.writes = writes;
                updated.add_node(node, body_text)?;
                if let Some(m) = model {
                    updated.edit_node(node_id, None, Some(utf8(m)?), None)?;
                }
            }
            updated.save_checked(wf_path, Some(&original))?;
            Ok(Output::new(
                json!(updated.view()),
                format!("已添加节点 {node_id}"),
            ))
        }
        Some("remove") => {
            let [wf_path, node_id] = positionals(rest, "flow node remove WORKFLOW ID")?;
            let wf_path = Path::new(wf_path);
            let node_id = utf8(node_id)?;
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            let removal = updated.remove_node(node_id)?;
            updated.save_checked(wf_path, Some(&original))?;
            warn_position(flow::layout::update(
                wf_path,
                &[(node_id.to_owned(), None)].into(),
            ));
            let mut text = format!("已删除节点 {node_id}");
            if !removal.cleared_back_edges.is_empty() {
                let _ = write!(
                    text,
                    "；一并清掉了这些节点的失败回边：{}",
                    removal.cleared_back_edges.join("、")
                );
            }
            let mut out = json!(removal);
            out["view"] = json!(updated.view());
            Ok(Output::new(out, text))
        }
        Some("rename") => {
            let [wf_path, old, new] = positionals(rest, "flow node rename WORKFLOW ID NEW_ID")?;
            let wf_path = Path::new(wf_path);
            let (old, new) = (utf8(old)?, utf8(new)?);
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            updated.rename_node(old, new)?;
            // Opened first: a run library that cannot be opened stops the
            // rename rather than leaving the conversations behind.
            let flow = Flow::open()?;
            updated.save_checked(wf_path, Some(&original))?;
            warn_position(flow.finish_rename(wf_path, old, new));
            Ok(Output::new(
                json!(updated.view()),
                format!("节点 {old} 已改名为 {new}"),
            ))
        }
        Some("copy") => {
            let [wf_path, from, to] = positionals(rest, "flow node copy WORKFLOW ID NEW_ID")?;
            let wf_path = Path::new(wf_path);
            let (from, to) = (utf8(from)?, utf8(to)?);
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            updated.copy_node(from, to)?;
            updated.save_checked(wf_path, Some(&original))?;
            warn_position(flow::layout::copy(wf_path, from, to));
            Ok(Output::new(
                json!(updated.view()),
                format!("已将节点 {from} 复制为 {to}"),
            ))
        }
        Some("move") => {
            let [wf_path, node_id, x, y] = positionals(rest, "flow node move WORKFLOW ID X Y")?;
            let wf_path = Path::new(wf_path);
            let node_id = utf8(node_id)?;
            let coordinate = |arg| -> Result<i32> {
                utf8(arg)?.parse().context("坐标需要整数，且在允许范围内")
            };
            let position = [coordinate(x)?, coordinate(y)?];
            flow::Workflow::load(wf_path)?.node(node_id)?;
            flow::layout::update(wf_path, &[(node_id.to_owned(), Some(position))].into())?;
            Ok(Output::new(
                json!({"node": node_id, "position": position}),
                format!("节点 {node_id} 已移到 {}, {}", position[0], position[1]),
            ))
        }
        Some("detach-role") => {
            let [wf_path, node_id] = positionals(rest, "flow node detach-role WORKFLOW ID")?;
            let wf_path = Path::new(wf_path);
            let node_id = utf8(node_id)?;
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            updated.detach_role(node_id)?;
            updated.save_checked(wf_path, Some(&original))?;
            Ok(Output::new(
                json!(updated.view()),
                format!("节点 {node_id} 已转为本地独立节点，可自由编辑提示词"),
            ))
        }
        Some("connect") => {
            let usage = "flow node connect WORKFLOW FROM_OUTPUT TO_NODE [--slot SLOT]";
            let (positional, [slot]) = parse_command_args(rest, ["--slot"])?;
            let [wf_path, from_out, to_node] = exact(positional, usage)?;
            let wf_path = Path::new(wf_path);
            let from_out = utf8(from_out)?;
            let to_node = utf8(to_node)?;
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            updated.connect(from_out, to_node, slot.map(utf8).transpose()?)?;
            updated.save_checked(wf_path, Some(&original))?;
            Ok(Output::new(
                json!(updated.view()),
                format!("已连线 {from_out} → {to_node}"),
            ))
        }
        Some("disconnect") => {
            let usage = "flow node disconnect WORKFLOW FROM_NODE TO_NODE [--item OUTPUT]";
            let (positional, [item]) = parse_command_args(rest, ["--item"])?;
            let [wf_path, from_node, to_node] = exact(positional, usage)?;
            let wf_path = Path::new(wf_path);
            let from_node = utf8(from_node)?;
            let to_node = utf8(to_node)?;
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            updated.disconnect(from_node, to_node, item.map(utf8).transpose()?)?;
            updated.save_checked(wf_path, Some(&original))?;
            Ok(Output::new(
                json!(updated.view()),
                format!("已断开连线 {from_node} → {to_node}"),
            ))
        }
        Some("on-fail") => {
            let usage = "flow node on-fail WORKFLOW FROM_NODE (--goto TARGET --max N [--send REF,...] | --clear)";
            let mut flags = Vec::new();
            let mut clear = false;
            for arg in rest {
                if arg == "--clear" {
                    clear = true;
                } else {
                    flags.push(arg.clone());
                }
            }
            let (positional, [goto, max, send]) =
                parse_command_args(&flags, ["--goto", "--max", "--send"])?;
            let [wf_path, from_node] = exact(positional, usage)?;
            let wf_path = Path::new(wf_path);
            let from_node = utf8(from_node)?;
            let original = flow::Workflow::load(wf_path)?;
            let mut updated = original.clone();
            let back = if clear {
                None
            } else {
                let goto = utf8(goto.context("缺少 --goto")?)?.to_owned();
                let max: u64 = utf8(max.context("缺少 --max")?)?.parse().context("--max 需要正整数")?;
                let send = match send {
                    Some(s) => utf8(s)?
                        .split(',')
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    None => Vec::new(),
                };
                // What the flags do not cover stays as written.
                let keep_best = original
                    .node(from_node)?
                    .on_fail
                    .as_ref()
                    .and_then(|back| back.keep_best.clone());
                Some(flow::OnFail { goto, max, send, keep_best })
            };
            updated.set_on_fail(from_node, back)?;
            updated.save_checked(wf_path, Some(&original))?;
            Ok(Output::new(
                json!(updated.view()),
                if clear {
                    format!("已清除节点 {from_node} 的失败回边")
                } else {
                    format!("已更新节点 {from_node} 的失败回边")
                },
            ))
        }
        _ => bail!(
            "未知 node 子命令，支持 add、remove、rename、copy、move、detach-role、connect、disconnect、on-fail"
        ),
    }
}
