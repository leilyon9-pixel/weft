use super::{Output, exact, parse_command_args, positionals, run_id, utf8};
use super::flow::{finished, progress};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{fs, path::Path};
use weft::flow::{AutoStart, Flow};

const USAGE: &str =
    "用法  weft-cli flow trigger add|list|enable|disable|delete|fire|serve|stop|port";

fn url(id: i64, port: u16) -> String {
    format!("http://127.0.0.1:{port}/hooks/{id}")
}

fn describe(rule: &AutoStart, port: u16) -> String {
    let when = match &rule.cron {
        Some(cron) => cron.clone(),
        None => url(rule.id, port),
    };
    let mut line = format!(
        "#{} {} · {} {when} · {}\n  工作流 {}\n  产品 {}",
        rule.id,
        rule.name,
        rule.kind,
        if rule.enabled { "启用" } else { "停用" },
        rule.workflow,
        rule.product,
    );
    if rule.queued {
        line.push_str("\n  排队中");
    }
    if let Some(error) = &rule.last_error {
        line.push_str(&format!("\n  上次没能开始：{error}"));
    }
    line
}

/// One rule as output, with a word on the server if nobody is watching it.
fn report(flow: &Flow, id: i64) -> Result<Output> {
    let rule = flow.auto_start(id)?;
    let serving = flow.serving()?;
    let mut text = describe(&rule, flow.webhook_port()?);
    if rule.enabled && !serving {
        text.push_str(
            "\n常驻进程没有运行：打开 Weft 窗口会启动它，也可以运行 flow trigger serve",
        );
    }
    Ok(Output::new(
        json!({"trigger": rule, "serving": serving}),
        text,
    ))
}

pub fn run(args: &[std::ffi::OsString]) -> Result<Output> {
    let Some((action, rest)) = args.split_first() else {
        bail!(USAGE);
    };
    let one = |usage: &str| -> Result<i64> {
        let [id] = positionals(rest, usage)?;
        run_id(id)
    };
    match action.to_str() {
        Some("add") => {
            const HOOK: &str = "--webhook";
            let usage = "flow trigger add WORKFLOW --product PATH --requirement FILE (--cron \"分 时 日 月 周\" | --webhook) [--name T]";
            let (hook, rest): (Vec<_>, Vec<_>) = rest.iter().cloned().partition(|a| a == HOOK);
            let (positional, [product, requirement, cron, name]) =
                parse_command_args(&rest, ["--product", "--requirement", "--cron", "--name"])?;
            let [workflow] = exact(positional, usage)?;
            anyhow::ensure!(
                hook.is_empty() == cron.is_some(),
                "--cron 和 --webhook 要给且只给一个"
            );
            let requirement = requirement.context("缺少 --requirement")?;
            let requirement = if requirement == "-" {
                std::io::read_to_string(std::io::stdin().lock())?
            } else {
                let file = Path::new(requirement);
                fs::read_to_string(file)
                    .with_context(|| format!("无法读取需求 {}", file.display()))?
            };
            let name = name.map(utf8).transpose()?;
            let workflow = Path::new(workflow);
            let product = Path::new(product.context("缺少 --product")?);
            let flow = Flow::open()?;
            let Some(cron) = cron else {
                let (id, token) = flow.add_webhook(name, workflow, product, &requirement)?;
                let mut out = report(&flow, id)?;
                let url = url(id, flow.webhook_port()?);
                out.text.push_str(&format!(
                    "\n地址 POST {url}\n请求头 Authorization: Bearer {token}\n口令只显示这一次"
                ));
                out.json["url"] = json!(url);
                out.json["token"] = json!(token);
                return Ok(out);
            };
            let id = flow.add_schedule(name, workflow, product, &requirement, utf8(cron)?)?;
            report(&flow, id)
        }
        Some("list") => {
            let [] = positionals(rest, "flow trigger list")?;
            let flow = Flow::open()?;
            let rules = flow.auto_starts()?;
            let serving = flow.serving()?;
            let port = flow.webhook_port()?;
            // Left over from a server that has gone, it would say nothing.
            let error = if serving { flow.webhook_error()? } else { None };
            let mut text: Vec<String> = rules.iter().map(|rule| describe(rule, port)).collect();
            if text.is_empty() {
                text.push("还没有触发器".into());
            }
            text.push(format!(
                "常驻进程{}",
                if serving { "在运行" } else { "没有运行" }
            ));
            if let Some(error) = &error {
                text.push(format!("webhook 没有监听：{error}"));
            }
            Ok(Output::new(
                json!({"triggers": rules, "serving": serving, "webhook": {"port": port, "error": error}}),
                text.join("\n"),
            ))
        }
        Some(action @ ("enable" | "disable")) => {
            let id = one("flow trigger enable|disable ID")?;
            let flow = Flow::open()?;
            flow.enable_auto_start(id, action == "enable")?;
            report(&flow, id)
        }
        Some("delete") => {
            let id = one("flow trigger delete ID")?;
            Flow::open()?.delete_auto_start(id)?;
            Ok(Output::new(
                json!({"deleted": id}),
                format!("触发器 #{id} 已删除"),
            ))
        }
        // `dispatch` is how the server runs what it queued.
        Some(action @ ("fire" | "dispatch")) => {
            let id = one("flow trigger fire ID")?;
            let flow = Flow::open()?;
            let run = if action == "fire" {
                flow.fire(id, &progress)?
            } else {
                flow.dispatch(id, &progress)?
            };
            match run {
                Some(run) => finished(&flow, run),
                None => Ok(Output::new(
                    json!({"queued": flow.auto_start(id)?.queued, "serving": flow.serving()?}),
                    "另一个触发的运行正在执行，已排队，由常驻进程稍后开始".into(),
                )),
            }
        }
        Some("serve") => {
            let [] = positionals(rest, "flow trigger serve")?;
            Flow::open()?.serve_triggers()?;
            Ok(Output::new(json!({"served": true}), "常驻进程已退出".into()))
        }
        Some("port") => {
            let flow = Flow::open()?;
            match rest {
                [] => {}
                [port] => flow.set_webhook_port(
                    utf8(port)?.parse().context("端口的范围是 1 到 65535")?,
                )?,
                _ => bail!("用法  weft-cli flow trigger port [N]"),
            }
            let port = flow.webhook_port()?;
            Ok(Output::new(
                json!({"port": port}),
                format!("webhook 端口 {port}"),
            ))
        }
        Some("stop") => {
            let [] = positionals(rest, "flow trigger stop")?;
            Flow::open()?.stop_server()?;
            Ok(Output::new(json!({"stopped": true}), "常驻进程已停止".into()))
        }
        _ => bail!(USAGE),
    }
}
