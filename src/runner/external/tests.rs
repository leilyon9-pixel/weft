use super::*;
use crate::project::command;
use std::{sync::mpsc, time::Duration};

fn new_turn() -> Result<(tempfile::TempDir, PathBuf)> {
    let root = tempfile::tempdir()?;
    let worktree = root.path().join("17");
    fs::create_dir(&worktree)?;
    Ok((root, worktree))
}

fn empty_cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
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
