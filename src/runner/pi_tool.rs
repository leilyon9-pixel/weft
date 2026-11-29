use super::{Pipe, external};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{Arc, atomic::AtomicBool, mpsc::Sender},
};

const EXTENSION: &str = include_str!("../../assets/pi-configured-tool.mjs");

pub(super) struct ConfiguredTool {
    _extension_dir: tempfile::TempDir,
    token: String,
    request_title: String,
    invocation: Option<external::Invocation>,
}

impl ConfiguredTool {
    pub(super) fn attach(cmd: &mut Command, invocation: external::Invocation) -> Result<Self> {
        let extension_dir = tempfile::Builder::new().prefix("pinode-pi-").tempdir()?;
        let token = extension_dir
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("无法创建 Pi 工具请求标识")?
            .to_owned();
        let extension_path = extension_dir.path().join("pinode-configured-tool.mjs");
        fs::write(&extension_path, EXTENSION)?;
        cmd.arg("--extension")
            .arg(extension_path)
            .env("PINODE_EXTERNAL_TOOL_TOKEN", &token);
        Ok(Self {
            _extension_dir: extension_dir,
            request_title: format!("PiNode configured tool {token}"),
            token,
            invocation: Some(invocation),
        })
    }

    pub(super) fn confirm_loaded(&self, pipe: &mut Pipe) -> Result<()> {
        pipe.send(json!({"type":"get_state", "id":"pinode-tool-state"}))?;
        let mut ready = false;
        loop {
            let event = pipe.next()?;
            match event["type"].as_str() {
                Some("extension_ui_request")
                    if event["method"] == "setStatus"
                        && event["statusKey"] == "pinode-configured-tool"
                        && event["statusText"] == self.token =>
                {
                    ready = true;
                }
                Some("extension_ui_request") => {
                    pipe.send(cancelled_dialog(&event))?;
                }
                Some("response") if event["id"] == "pinode-tool-state" => {
                    ensure!(ready && event["success"] == true, "Pi 未加载本轮启用的工具");
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    pub(super) fn response(
        &mut self,
        event: &Value,
        worktree: &Path,
        cancel: Arc<AtomicBool>,
        live: &Sender<String>,
    ) -> Value {
        if event["method"] != "input"
            || event["title"] != self.request_title
            || !event["id"].is_string()
        {
            return cancelled_dialog(event);
        }

        let result = self
            .invocation
            .take()
            .context("本轮已经调用了配置的工具")
            .and_then(|invocation| {
                let results = external::results_dir(worktree)?;
                let root = results.parent().context("找不到工具结果上级目录")?;
                external::ensure_directory(root)?;
                invocation.run_at(worktree, &results.join("call-1"), cancel, live)
            });
        let output = match result {
            Ok(text) => json!({"ok":true,"text":text}),
            Err(error) => json!({"ok":false,"text":format!("{error:#}")}),
        };
        json!({"type":"extension_ui_response","id":event["id"],"value":output.to_string()})
    }
}

pub(super) fn cancelled_dialog(event: &Value) -> Value {
    json!({"type":"extension_ui_response","id":event["id"],"cancelled":true})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{project::command, runner::packaged};
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        sync::{atomic::Ordering, mpsc},
        thread,
        time::{Duration, Instant},
    };

    fn request(tool: &ConfiguredTool) -> Value {
        json!({
            "type":"extension_ui_request",
            "method":"input",
            "id":"test-call",
            "title":tool.request_title,
        })
    }

    fn result(response: &Value) -> Result<Value> {
        assert_eq!(response["type"], "extension_ui_response");
        assert_eq!(response["id"], "test-call");
        Ok(serde_json::from_str(
            response["value"].as_str().context("missing result")?,
        )?)
    }

    fn get_connection(listener: TcpListener) -> Result<TcpStream> {
        listener.set_nonblocking(true)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    ensure!(Instant::now() < deadline, "fixture timed out");
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(error.into()),
            }
        };
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut buffer = String::new();
        BufReader::new(&socket).read_line(&mut buffer)?;
        assert!(buffer.starts_with("GET /configured HTTP/"));
        Ok(socket)
    }

    #[test]
    fn matches_one_request_and_keeps_result_and_trace() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let dir = parent.path().join("42");
        fs::create_dir(&dir)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let instance = format!("http://{}/configured", listener.local_addr()?);
        let mut tool = ConfiguredTool::attach(
            &mut command("unused"),
            external::Invocation::web(&instance)?,
        )?;
        let cancel = Arc::new(AtomicBool::new(false));
        let (live, trace) = mpsc::channel();
        let mut unbound = request(&tool);
        unbound["title"] = json!("other extension");
        assert_eq!(
            tool.response(&unbound, &dir, cancel.clone(), &live)["cancelled"],
            true
        );

        let fixture = thread::spawn(move || -> Result<()> {
            let mut socket = get_connection(listener)?;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 12\r\nConnection: close\r\n\r\nfixture body")?;
            Ok(())
        });
        let request = request(&tool);
        let response = result(&tool.response(&request, &dir, cancel.clone(), &live))?;
        fixture.join().unwrap()?;
        assert_eq!(response["ok"], true);
        assert!(response["text"].as_str().unwrap().contains("fixture body"));
        let saved = external::results_dir(&dir)?.join("call-1");
        let record = external::Record::load(&saved)?.context("missing tool record")?;
        assert!(record.ok);
        assert!(
            record
                .provenance
                .iter()
                .any(|(_, value)| value == &instance)
        );
        assert_eq!(
            fs::read_to_string(record.files[0].resolve(&dir, &saved)?)?,
            "fixture body"
        );
        let events: Vec<String> = trace.try_iter().collect();
        assert_eq!(events.len(), 2);
        assert!(events[1].contains("完成"));

        let duplicate = result(&tool.response(&request, &dir, cancel, &live))?;
        assert_eq!(duplicate["ok"], false);
        assert!(duplicate["text"].as_str().unwrap().contains("已经调用"));
        assert_eq!(fs::read_dir(saved.parent().unwrap())?.count(), 1);
        Ok(())
    }

    #[test]
    fn cancellation_stops_active_call_and_persists_failure() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let dir = parent.path().join("76");
        fs::create_dir(&dir)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let instance = format!("http://{}/configured", listener.local_addr()?);
        let mut tool = ConfiguredTool::attach(
            &mut command("unused"),
            external::Invocation::web(&instance)?,
        )?;
        let request = request(&tool);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (done, wait) = mpsc::channel();
        let fixture = thread::spawn(move || -> Result<()> {
            let _socket = get_connection(listener)?;
            stop.store(true, Ordering::Relaxed);
            wait.recv_timeout(Duration::from_secs(3))?;
            Ok(())
        });
        let response = tool.response(&request, &dir, cancel, &mpsc::channel().0);
        done.send(())?;
        fixture.join().unwrap()?;
        let response = result(&response)?;
        assert_eq!(response["ok"], false);
        assert!(response["text"].as_str().unwrap().contains("停止"));
        let saved = external::results_dir(&dir)?.join("call-1");
        let record = external::Record::load(&saved)?.context("missing cancellation record")?;
        assert!(!record.ok);
        assert!(record.summary.contains("停止"));
        Ok(())
    }

    #[test]
    #[ignore = "uses a locally installed Pi runtime without a model call"]
    fn loads_extension_in_packaged_pi_rpc() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut cmd = packaged("pi")?;
        cmd.args(["--mode", "rpc", "--no-session", "--no-extensions"]);
        let tool =
            ConfiguredTool::attach(&mut cmd, external::Invocation::web("https://example.com")?)?;
        let mut pipe = Pipe::open(cmd, dir.path(), Arc::new(AtomicBool::new(false)))?;
        tool.confirm_loaded(&mut pipe)
    }
}
