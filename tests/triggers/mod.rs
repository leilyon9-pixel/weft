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
fn a_trigger_waits_for_the_executing_run_and_queues_once() -> Result<()> {
    let lab = quick()?;
    add(&lab, NEVER)?;
    // What a run being executed holds.
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.path("home/flow.lock"))?;
    lock.lock_exclusive()?;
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
