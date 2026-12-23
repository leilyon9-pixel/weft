//! Runs started by a trigger: the real server as its own process, on the real
//! clock, over command steps that need no model.

use super::*;
use fs2::FileExt;

/// A minute that will not come up while a test runs.
const NEVER: &str = "0 0 29 2 *";

/// The server, stopped however the test ends.
struct Server<'a> {
    lab: &'a Lab,
    child: Child,
}

impl<'a> Server<'a> {
    fn start(lab: &'a Lab) -> Result<Self> {
        let child = lab
            .command(&["trigger", "serve"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let server = Self { lab, child };
        wait("常驻进程启动", || {
            Ok(lab.invoke(&["trigger", "list"], 0)?["serving"] == true)
        })?;
        Ok(server)
    }
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        let _ = self.lab.invoke(&["trigger", "stop"], 0);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait(what: &str, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(30) {
        if done()? {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    bail!("等不到：{what}")
}

fn add(lab: &Lab, cron: &str) -> Result<Value> {
    lab.invoke(
        &[
            "trigger",
            "add",
            "workflow",
            "--product",
            "product",
            "--requirement",
            "requirement.md",
            "--cron",
            cron,
            "--name",
            "晨检",
        ],
        0,
    )
}

fn runs(lab: &Lab) -> Result<Vec<Value>> {
    Ok(lab.invoke(&["list"], 0)?["runs"]
        .as_array()
        .context("runs")?
        .clone())
}

fn rule(lab: &Lab) -> Result<Value> {
    Ok(lab.invoke(&["trigger", "list"], 0)?["triggers"][0].clone())
}

fn quick() -> Result<Lab> {
    Lab::new(json!([{"id":"check","title":"检查","kind":"command","run":["version"]}]))
}

#[test]
fn a_due_schedule_starts_its_workflow() -> Result<()> {
    let lab = quick()?;
    let added = add(&lab, "* * * * *")?;
    assert_eq!(added["serving"], false);
    let mut server = Server::start(&lab)?;
    wait("定时运行完成", || {
        Ok(runs(&lab)?.iter().any(|run| run["status"] == "完成"))
    })?;
    let shown = lab.invoke(&["show", "1"], 0)?;
    assert_eq!(
        shown["run"]["origin"],
        json!({"trigger":1,"kind":"定时","name":"晨检"})
    );
    assert_eq!(shown["run"]["requirement"], "换一句问候");
    assert!(lab.text(&["show", "1"])?.contains("来源 触发器 #1 晨检（定时）"));
    // With nothing left to watch it ends by itself.
    lab.invoke(&["trigger", "disable", "1"], 0)?;
    wait("常驻进程退出", || Ok(server.child.try_wait()?.is_some()))?;
    // A second one is refused while the first holds the library.
    lab.invoke(&["trigger", "enable", "1"], 0)?;
    let _server = Server::start(&lab)?;
    let second = lab.invoke(&["trigger", "serve"], 1)?;
    assert_eq!(second["error"], "触发器常驻进程已经在运行");
    Ok(())
}

#[test]
fn a_trigger_waits_for_the_triggered_run_and_queues_once() -> Result<()> {
    let lab = quick()?;
    add(&lab, NEVER)?;
    let lock = hold_slot(&lab)?;
    for _ in 0..2 {
        assert_eq!(lab.invoke(&["trigger", "fire", "1"], 0)?["queued"], true);
    }
    let _server = Server::start(&lab)?;
    thread::sleep(Duration::from_secs(2));
    assert!(runs(&lab)?.is_empty());
    assert_eq!(rule(&lab)?["queued"], true);

    FileExt::unlock(&lock)?;
    wait("排队的运行完成", || {
        Ok(runs(&lab)?.iter().any(|run| run["status"] == "完成"))
    })?;
    thread::sleep(Duration::from_secs(2));
    assert_eq!(runs(&lab)?.len(), 1);
    assert_eq!(rule(&lab)?["queued"], false);
    Ok(())
}

/// Takes what a triggered run being executed holds.
fn hold_slot(lab: &Lab) -> Result<fs::File> {
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.path("home/trigger-run.lock"))?;
    lock.lock_exclusive()?;
    Ok(lock)
}

#[test]
fn a_triggered_run_holds_back_other_triggers_but_not_the_user() -> Result<()> {
    let lab = Lab::new(json!([{"id":"slow","title":"慢","kind":"command","run":["slow"]}]))?;
    add(&lab, NEVER)?;
    add(&lab, NEVER)?;
    let spawn = |args: &[&str]| lab.command(args).stdout(Stdio::null()).spawn();
    let mut triggered = spawn(&["trigger", "fire", "1"])?;
    wait("触发的运行开始", || Ok(lab.path("home/runs/1/started").exists()))?;
    assert_eq!(lab.invoke(&["trigger", "fire", "2"], 0)?["queued"], true);
    // By hand, one starts beside it.
    let mut manual = spawn(&START)?;
    wait("手动运行开始", || Ok(lab.path("home/runs/2/started").exists()))?;
    write(&lab.path("release"), "")?;
    assert!(triggered.wait()?.success());
    assert!(manual.wait()?.success());
    // Now the queued one goes, while a run of the user's would not matter.
    let _server = Server::start(&lab)?;
    wait("排队的运行完成", || {
        Ok(runs(&lab)?.iter().filter(|run| run["status"] == "完成").count() == 3)
    })
}

#[test]
fn a_triggered_run_outlives_the_server() -> Result<()> {
    let lab = Lab::new(json!([{"id":"slow","title":"慢","kind":"command","run":["slow"]}]))?;
    add(&lab, "* * * * *")?;
    let mut server = Server::start(&lab)?;
    wait("运行开始", || Ok(lab.path("home/runs/1/started").exists()))?;
    server.child.kill()?;
    server.child.wait()?;
    // The run keeps neither the server's lock nor its place in the queue.
    let _next = Server::start(&lab)?;
    assert_eq!(runs(&lab)?[0]["status"], "运行中");
    write(&lab.path("release"), "")?;
    wait("运行完成", || Ok(runs(&lab)?[0]["status"] == "完成"))?;
    Ok(())
}

#[test]
fn what_cannot_start_is_dropped_with_its_reason() -> Result<()> {
    let lab = quick()?;
    add(&lab, NEVER)?;
    fs::remove_file(lab.path("workflow/nodes/check.md"))?;
    lab.invoke(&["trigger", "fire", "1"], 1)?;
    let left = rule(&lab)?;
    assert_eq!(left["queued"], false);
    assert!(left["last_error"].as_str().is_some_and(|e| !e.is_empty()));
    assert!(runs(&lab)?.is_empty());
    lab.invoke(&["trigger", "delete", "1"], 0)?;
    assert_eq!(rule(&lab)?, Value::Null);
    // Nothing is refused for lack of a server to stop.
    lab.invoke(&["trigger", "stop"], 0)?;
    Ok(())
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

/// Adds a webhook and returns its number and token.
fn hook(lab: &Lab) -> Result<(i64, String)> {
    let added = lab.invoke(
        &[
            "trigger",
            "add",
            "workflow",
            "--product",
            "product",
            "--requirement",
            "requirement.md",
            "--webhook",
            "--name",
            "来单",
        ],
        0,
    )?;
    Ok((
        added["trigger"]["id"].as_i64().context("id")?,
        added["token"].as_str().context("token")?.to_owned(),
    ))
}

/// Sends a request and returns the status of the reply.
fn send(port: u16, head: &str, body: &[u8]) -> Result<u16> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(stream, "{head}Host: 127.0.0.1\r\n\r\n")?;
    stream.write_all(body)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply.split(' ').nth(1).context("状态")?.parse()?)
}

fn post(port: u16, id: i64, token: &str, body: &str) -> Result<u16> {
    send(
        port,
        &format!(
            "POST /hooks/{id} HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n",
            body.len()
        ),
        body.as_bytes(),
    )
}

fn listening(port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", port)).is_ok()
}

#[test]
fn a_request_with_the_token_starts_a_run() -> Result<()> {
    let lab = quick()?;
    let port = free_port()?;
    lab.invoke(&["trigger", "port", &port.to_string()], 0)?;
    let (id, token) = hook(&lab)?;
    let _server = Server::start(&lab)?;
    wait("开始监听", || Ok(listening(port)))?;
    assert_eq!(post(port, id, &token, r#"{"order":"BODY_MARKER"}"#)?, 202);
    wait("运行完成", || {
        Ok(runs(&lab)?.iter().any(|run| run["status"] == "完成"))
    })?;
    let shown = lab.invoke(&["show", "1", "--events"], 0)?;
    assert_eq!(
        shown["run"]["origin"],
        json!({"trigger":id,"kind":"webhook","name":"来单"})
    );
    assert_eq!(shown["run"]["requirement"], "换一句问候");
    let requirement = fs::read_to_string(lab.path("home/runs/1/requirement.md"))?;
    let marked = requirement.find("来自外部").context("没有标明来源")?;
    assert!(requirement.find("改成 hello").context("固定文字")? < marked);
    assert!(marked < requirement.find("BODY_MARKER").context("正文")?);

    // The token was shown when it was made and nowhere since.
    let seen = [
        shown.to_string(),
        lab.text(&["show", "1"])?,
        lab.invoke(&["list"], 0)?.to_string(),
        lab.invoke(&["trigger", "list"], 0)?.to_string(),
        lab.text(&["trigger", "list"])?,
        fs::read_to_string(lab.path("home/trigger.log"))?,
    ];
    assert!(seen.iter().all(|text| !text.contains(&token)));
    Ok(())
}

#[test]
fn requests_that_are_not_admitted_start_nothing() -> Result<()> {
    let lab = quick()?;
    let port = free_port()?;
    lab.invoke(&["trigger", "port", &port.to_string()], 0)?;
    let (id, token) = hook(&lab)?;
    let (off, off_token) = hook(&lab)?;
    lab.invoke(&["trigger", "disable", &off.to_string()], 0)?;
    let _server = Server::start(&lab)?;
    wait("开始监听", || Ok(listening(port)))?;

    assert_eq!(post(port, id, &off_token, "x")?, 401);
    assert_eq!(post(port, id, "", "x")?, 401);
    assert_eq!(post(port, off, &off_token, "x")?, 401);
    assert_eq!(post(port, 99, &token, "x")?, 401);
    let bare = format!("POST /hooks/{id} HTTP/1.1\r\nContent-Length: 1\r\n");
    assert_eq!(send(port, &bare, b"x")?, 401);
    assert_eq!(post(port, id, &token, &"x".repeat(64 * 1024 + 1))?, 413);
    let head = |line: &str| format!("{line}\r\nAuthorization: Bearer {token}\r\n");
    assert_eq!(send(port, &head(&format!("GET /hooks/{id} HTTP/1.1")), b"")?, 405);
    assert_eq!(send(port, &head("POST /other HTTP/1.1"), b"")?, 404);
    assert_eq!(send(port, &head(&format!("POST /hooks/{id} HTTP/1.1")), b"")?, 411);
    thread::sleep(Duration::from_secs(2));
    assert!(runs(&lab)?.is_empty());
    assert_eq!(rule(&lab)?["queued"], false);

    // While a triggered run is executing one request waits and the next is
    // turned away.
    let lock = hold_slot(&lab)?;
    assert_eq!(post(port, id, &token, "FIRST")?, 202);
    assert_eq!(post(port, id, &token, "SECOND")?, 429);
    FileExt::unlock(&lock)?;
    wait("排队的运行完成", || {
        Ok(runs(&lab)?.iter().any(|run| run["status"] == "完成"))
    })?;
    assert_eq!(runs(&lab)?.len(), 1);
    assert!(fs::read_to_string(lab.path("home/runs/1/requirement.md"))?.contains("FIRST"));

    // Nothing left to listen for.
    lab.invoke(&["trigger", "disable", &id.to_string()], 0)?;
    wait("停止监听", || Ok(!listening(port)))
}

#[test]
fn a_taken_port_is_reported_and_schedules_go_on() -> Result<()> {
    let lab = quick()?;
    let taken = TcpListener::bind("127.0.0.1:0")?;
    let port = taken.local_addr()?.port();
    lab.invoke(&["trigger", "port", &port.to_string()], 0)?;
    let (id, token) = hook(&lab)?;
    add(&lab, "* * * * *")?;
    let _server = Server::start(&lab)?;
    wait("定时运行完成", || {
        Ok(runs(&lab)?.iter().any(|run| run["status"] == "完成"))
    })?;
    let listed = lab.invoke(&["trigger", "list"], 0)?;
    let error = listed["webhook"]["error"].as_str().context("没有原因")?;
    assert!(error.contains(&format!("127.0.0.1:{port}")), "{error}");

    drop(taken);
    wait("端口空出后开始监听", || {
        Ok(lab.invoke(&["trigger", "list"], 0)?["webhook"]["error"] == Value::Null)
    })?;
    assert_eq!(post(port, id, &token, "")?, 202);
    Ok(())
}
