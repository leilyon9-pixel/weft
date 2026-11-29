mod presets;

use crate::{
    project::command,
    runner::{
        Route,
        external::{self, Invocation},
    },
};
use anyhow::{Context, Result, bail, ensure};
use eframe::egui::{self, ColorImage, TextEdit, TextureHandle, TextureOptions, Ui, vec2};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) struct ToolSettings {
    web_url: String,
    mcp_program: String,
    mcp_args: String,
    mcp_tool: String,
    mcp_input: String,
    blend_program: String,
    blend_source: String,
    blend_output: String,
    presets: presets::Editor,
}

impl Default for ToolSettings {
    fn default() -> Self {
        Self {
            web_url: String::new(),
            mcp_program: String::new(),
            mcp_args: "[]".into(),
            mcp_tool: String::new(),
            mcp_input: "{}".into(),
            blend_program: String::new(),
            blend_source: String::new(),
            blend_output: "asset.glb".into(),
            presets: presets::Editor::default(),
        }
    }
}

impl ToolSettings {
    pub(super) fn draw(&mut self, ui: &mut Ui, route: Route) {
        if matches!(route, Route::Mcp | Route::Blender) {
            self.draw_presets(ui, route);
        }
        match route {
            Route::WebRead => {
                field(ui, "网页地址", &mut self.web_url, "https://example.com/");
                ui.small("读取网页正文并保存来源。");
            }
            Route::Mcp => {
                field(
                    ui,
                    "MCP 服务程序",
                    &mut self.mcp_program,
                    "可执行文件名或完整路径",
                );
                field(
                    ui,
                    "启动参数 · JSON 数组",
                    &mut self.mcp_args,
                    r#"["server.js"]"#,
                );
                field(
                    ui,
                    "MCP 工具名称",
                    &mut self.mcp_tool,
                    "留空可查看服务提供的工具",
                );
                if !self.mcp_tool.trim().is_empty() {
                    ui.label("工具参数 · JSON 对象");
                    ui.add(
                        TextEdit::multiline(&mut self.mcp_input)
                            .code_editor()
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                }
            }
            Route::Blender => {
                field(
                    ui,
                    "源场景 · .blend",
                    &mut self.blend_source,
                    "例如 assets/scene.blend",
                );
                field(
                    ui,
                    "导出路径 · .glb",
                    &mut self.blend_output,
                    "例如 assets/scene.glb",
                );
                ui.small("相对于工作副本根目录。请使用 / 分隔目录，并选择已有的输出目录。");
                ui.collapsing("Blender 安装位置", |ui| {
                    field(ui, "程序完整路径", &mut self.blend_program, "留空自动查找");
                });
            }
            _ => {}
        }
    }

    pub(super) fn invocation(&self, route: Route) -> Result<Invocation> {
        match route {
            Route::WebRead => Invocation::web(&self.web_url),
            Route::Mcp => {
                let program = self.mcp_program.trim();
                ensure!(!program.is_empty(), "请填写 MCP 服务程序");
                let args = self.mcp_launch_args()?;
                let name = optional(&self.mcp_tool).map(str::to_owned);
                let arguments: Value = if name.is_none() || self.mcp_input.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&self.mcp_input).context("工具参数需为 JSON 对象")?
                };
                ensure!(arguments.is_object(), "工具参数需为 JSON 对象");
                Ok(Invocation::Mcp {
                    program: program.into(),
                    args,
                    name,
                    arguments,
                })
            }
            Route::Blender => {
                let source = self.blend_source.trim();
                let output = self.blend_output.trim();
                ensure!(
                    source.to_ascii_lowercase().ends_with(".blend"),
                    "请填写 .blend 源文件路径"
                );
                ensure!(
                    output.to_ascii_lowercase().ends_with(".glb"),
                    "请填写 .glb 导出路径"
                );
                Ok(Invocation::Blender {
                    program: optional(&self.blend_program).map(PathBuf::from),
                    source: source.into(),
                    output: output.into(),
                })
            }
            _ => bail!("请先选择外部工具"),
        }
    }

    fn mcp_launch_args(&self) -> Result<Vec<String>> {
        if self.mcp_args.trim().is_empty() {
            Ok(Vec::new())
        } else {
            serde_json::from_str(&self.mcp_args).context("启动参数需为 JSON 字符串数组")
        }
    }
}

fn field(ui: &mut Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add(
        TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(f32::INFINITY),
    );
}

fn optional(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

pub(super) fn draw_result(ui: &mut Ui, worktree: &Path) {
    let records = match external::records(worktree) {
        Ok(records) => records,
        Err(error) => {
            ui.small(format!("无法读取工具记录：{error:#}"));
            return;
        }
    };
    for (dir, record) in records {
        ui.push_id(&dir, |ui| {
            egui::CollapsingHeader::new(format!(
                "{} · {}",
                if record.ok {
                    "工具结果"
                } else {
                    "工具失败"
                },
                record.title
            ))
            .default_open(true)
            .show(ui, |ui| {
                for (label, value) in record.provenance {
                    ui.small(format!("{label} · {value}"));
                }
                if !record.ok {
                    ui.label(record.summary);
                }
                for file in record.files {
                    match file.resolve(worktree, &dir) {
                        Ok(path) => {
                            if file.path == "preview.png" && !file.in_worktree {
                                match preview(ui, &path) {
                                    Ok(texture) => {
                                        ui.add(
                                            egui::Image::new(&texture)
                                                .max_size(vec2(ui.available_width(), 260.)),
                                        );
                                    }
                                    Err(error) => {
                                        ui.small(format!("预览加载失败：{error:#}"));
                                    }
                                }
                            }
                            let id = ui.id().with((&file.path, "open-error"));
                            if ui.small_button(format!("打开{}", file.label)).clicked() {
                                let error = open_file(&path)
                                    .err()
                                    .map(|error| format!("打开失败：{error:#}"));
                                ui.ctx().data_mut(|data| data.insert_temp(id, error));
                            }
                            if let Some(error) = ui
                                .ctx()
                                .data_mut(|data| data.get_temp::<Option<String>>(id))
                                .flatten()
                            {
                                ui.small(error);
                            }
                        }
                        Err(error) => {
                            ui.small(format!("{} · {error:#}", file.label));
                        }
                    }
                }
            });
        });
    }
}

fn preview(ui: &Ui, path: &Path) -> Result<TextureHandle> {
    let key = egui::Id::new(("pinode-tool-preview", path));
    if let Some(texture) = ui
        .ctx()
        .data_mut(|data| data.get_temp::<TextureHandle>(key))
    {
        return Ok(texture);
    }
    let mut decoder = image::ImageReader::open(path)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(8 * 1024 * 1024);
    decoder.limits(limits);
    let image = decoder.decode()?.into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let texture = ui.ctx().load_texture(
        path.display().to_string(),
        ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
        TextureOptions::LINEAR,
    );
    ui.ctx()
        .data_mut(|data| data.insert_temp(key, texture.clone()));
    Ok(texture)
}

fn open_file(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let display_path = path.display().to_string();
        let path = display_path
            .strip_prefix(r"\\?\UNC\")
            .map(|suffix| format!(r"\\{suffix}"))
            .unwrap_or_else(|| {
                display_path
                    .strip_prefix(r"\\?\")
                    .unwrap_or(&display_path)
                    .to_owned()
            });
        match Path::new(&path).extension().and_then(|ext| ext.to_str()) {
            Some("txt" | "json") => {
                command("notepad.exe").arg(path).spawn()?;
            }
            Some(ext) if ext.eq_ignore_ascii_case("glb") => {
                command("explorer.exe")
                    .arg(format!("/select,{path}"))
                    .spawn()?;
            }
            Some("png") => {
                command("explorer.exe").arg(path).spawn()?;
            }
            _ => bail!("未知的工具产物格式"),
        }
    }
    #[cfg(target_os = "macos")]
    command("open").arg(path).spawn()?;
    #[cfg(not(any(windows, target_os = "macos")))]
    command("xdg-open").arg(path).spawn()?;
    Ok(())
}
