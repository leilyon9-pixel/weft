use super::*;
use std::{
    io::{BufRead, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    thread,
};

fn new_turn() -> Result<(tempfile::TempDir, PathBuf)> {
    let root = tempfile::tempdir()?;
    let worktree = root.path().join("17");
    fs::create_dir(&worktree)?;
    Ok((root, worktree))
}

fn empty_cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn http_request(listener: &TcpListener) -> Result<TcpStream> {
    listener.set_nonblocking(true)?;
    let started = std::time::Instant::now();
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false)?;
                socket.set_read_timeout(Some(Duration::from_secs(3)))?;
                let mut request = BufReader::new(&socket);
                loop {
                    let mut line = String::new();
                    if request.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                }
                return Ok(socket);
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && started.elapsed() < Duration::from_secs(5) =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

#[test]
fn web_turn_records_redirect_and_readable_text() -> Result<()> {
    let (_root, worktree) = new_turn()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = thread::spawn(move || -> Result<()> {
        http_request(&listener)?.write_all(b"HTTP/1.1 302 Found\r\nLocation: /article\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        let html = "<html><head><script>bad_content()</script></head><body><h1>Drop &amp; roll</h1><p>6 frames</p></body></html>";
        write!(
            http_request(&listener)?,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        )?;
        Ok(())
    });
    assert!(Invocation::web("file:///C:/secret.txt").is_err());
    assert!(Invocation::web("https://user:secret@example.com/").is_err());
    let (live, _) = mpsc::channel();
    let reply = Invocation::web(&format!("{origin}/start"))?.run(&worktree, empty_cancel(), &live);
    server.join().unwrap()?;
    assert!(reply?.contains("6 frames"));
    let records = records(&worktree)?;
    assert_eq!(records.len(), 1);
    let (dir, result) = &records[0];
    assert!(result.ok);
    assert!(
        result
            .provenance
            .iter()
            .any(|(label, value)| label == "实际网址" && value == &format!("{origin}/article"))
    );
    let text = fs::read_to_string(result.files[0].resolve(&worktree, dir)?)?;
    assert!(text.contains("Drop & roll"), "{text}");
    assert!(!text.contains("bad_content"), "{text}");
    assert_eq!(fs::read_dir(&worktree)?.count(), 0);
    Ok(())
}

#[test]
fn mcp_lists_tools_and_persists_tool_error_separately() -> Result<()> {
    let (_root, worktree) = new_turn()?;
    let root = results_dir(&worktree)?;
    ensure_directory(root.parent().unwrap())?;
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp.cjs");
    let invoke = |name: Option<&str>, arguments| Invocation::Mcp {
        program: "node".into(),
        args: vec![fixture.to_string_lossy().into_owned()],
        name: name.map(str::to_owned),
        arguments,
    };
    let cancel = empty_cancel();
    let (live, _) = mpsc::channel();
    let list = invoke(None, serde_json::json!({})).run_at(
        &worktree,
        &root.join("call-1"),
        cancel.clone(),
        &live,
    )?;
    assert!(list.contains("echo") && list.contains("version"), "{list}");
    let reply = invoke(Some("echo"), serde_json::json!({"text":"swing"})).run_at(
        &worktree,
        &root.join("call-2"),
        cancel.clone(),
        &live,
    )?;
    assert!(reply.contains("swing"), "{reply}");
    let err = invoke(Some("echo"), serde_json::json!({"error":true}))
        .run_at(&worktree, &root.join("call-3"), cancel, &live)
        .unwrap_err();
    assert!(err.to_string().contains("fixture rejected"));
    let rows = records(&worktree)?;
    assert_eq!(rows.len(), 3);
    assert!(rows[1].1.ok);
    assert!(!rows[2].1.ok);
    assert!(
        fs::read_to_string(rows[2].1.files[0].resolve(&worktree, &rows[2].0)?)?
            .contains("fixture rejected")
    );
    Ok(())
}

#[test]
fn blender_rejects_worktree_escape_and_preserves_existing_export() -> Result<()> {
    let (_root, worktree) = new_turn()?;
    let results = results_dir(&worktree)?;
    ensure_directory(results.parent().unwrap())?;
    fs::write(worktree.join("source.blend"), b"file")?;
    fs::write(worktree.join("old.glb"), b"existing")?;
    let (live, _) = mpsc::channel();
    for (index, output) in ["../escape.glb", "old.glb"].into_iter().enumerate() {
        let result_path = results.join(format!("call-{index}"));
        let result = Invocation::Blender {
            program: None,
            source: "source.blend".into(),
            output: output.into(),
        }
        .run_at(&worktree, &result_path, empty_cancel(), &live);
        assert!(result.is_err());
        let record = Record::load(&result_path)?.unwrap();
        assert!(!record.ok);
        assert!(record.files.is_empty());
    }
    assert_eq!(fs::read(worktree.join("old.glb"))?, b"existing");
    assert!(!worktree.parent().unwrap().join("escape.glb").exists());
    Ok(())
}

#[test]
#[ignore = "uses the local Blender executable and rendering device"]
fn blender_exports_real_scene_and_persists_png_preview() -> Result<()> {
    let (_root, worktree) = new_turn()?;
    let executable = blender::executable(None)?;
    let mut create = command(&executable);
    create
        .args([
            "--background",
            "--factory-startup",
            "--python-exit-code",
            "7",
            "--python-expr",
            "import bpy, sys; bpy.ops.wm.save_as_mainfile(filepath=sys.argv[-1])",
            "--",
        ])
        .arg(worktree.join("scene.blend"));
    process::run(
        create,
        &worktree,
        &AtomicBool::new(false),
        Duration::from_secs(60),
    )?;
    let (live, _) = mpsc::channel();
    let reply = Invocation::Blender {
        program: None,
        source: "scene.blend".into(),
        output: "model.glb".into(),
    }
    .run(&worktree, empty_cancel(), &live)?;
    let root = results_dir(&worktree)?;
    let record = Record::load(&root)?.unwrap();
    assert!(record.ok);
    assert_eq!(&fs::read(worktree.join("model.glb"))?[..4], b"glTF");
    assert_eq!(record.files.len(), 2, "{reply}");
    let preview = image::open(record.files[1].resolve(&worktree, &root)?)?;
    assert_eq!((preview.width(), preview.height()), (360, 360));
    Ok(())
}
