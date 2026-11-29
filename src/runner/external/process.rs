use crate::project::command;
use anyhow::{Context, Result, ensure};
use std::{
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(super) struct ChildGuard(pub Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            #[cfg(windows)]
            let _ = command("taskkill")
                .args(["/PID", &self.0.id().to_string(), "/T", "/F"])
                .output();
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

pub(super) fn check(cancel: &AtomicBool, deadline: Instant) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "用户已停止任务");
    ensure!(Instant::now() < deadline, "外部工具执行超时");
    Ok(())
}

pub(super) fn read_limit(reader: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "工具输出超过 {} KiB", limit / 1024);
    Ok(bytes)
}

pub(super) fn run(
    mut cmd: Command,
    dir: &Path,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    check(cancel, deadline)?;
    let mut child = ChildGuard(
        cmd.current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("无法启动 {}", cmd.get_program().to_string_lossy()))?,
    );
    let stdout = child.0.stdout.take().context("缺少工具标准输出")?;
    let stderr = child.0.stderr.take().context("缺少工具错误输出")?;
    let (sender, results) = mpsc::channel();
    let sender_out = sender.clone();
    thread::spawn(move || {
        let _ = sender_out.send((false, read_limit(stdout, 256 * 1024)));
    });
    thread::spawn(move || {
        let _ = sender.send((true, read_limit(stderr, 256 * 1024)));
    });
    let mut log = None;
    let mut errors = None;
    while log.is_none() || errors.is_none() {
        check(cancel, deadline)?;
        match results.recv_timeout(Duration::from_millis(50)) {
            Ok((false, result)) => log = Some(result?),
            Ok((true, result)) => errors = Some(result?),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(error) => return Err(error).context("工具输出线程已停止"),
        }
    }
    let log = log.unwrap();
    let errors = errors.unwrap();
    loop {
        check(cancel, deadline)?;
        if let Some(status) = child.0.try_wait()? {
            ensure!(
                status.success(),
                "{} 执行失败（{}）\n{}{}",
                cmd.get_program().to_string_lossy(),
                status,
                String::from_utf8_lossy(&errors)
                    .chars()
                    .take(2000)
                    .collect::<String>(),
                String::from_utf8_lossy(&log)
                    .chars()
                    .take(2000)
                    .collect::<String>(),
            );
            return Ok(log);
        }
        thread::sleep(Duration::from_millis(50));
    }
}
