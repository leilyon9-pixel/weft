use super::chat::Current;
use super::panel::{Detail, PanelTab};
use super::{App, egui};
use weft::view_control::{Command, POLL_INTERVAL, Pending, ViewState};

impl App {
    pub(super) fn receive_view_command(&mut self, ctx: &egui::Context) -> Option<Pending> {
        let server = self.view_control.as_ref()?;
        ctx.request_repaint_after(POLL_INTERVAL);
        let request = server.next()?;
        if self.opening {
            if request.command == Command::Inspect {
                request.reply(Ok(ViewState {
                    page: "open".into(),
                    ..Default::default()
                }));
            } else {
                request.reply(Err("当前窗口仍在选择工程，画布未打开".into()));
            }
            return None;
        }
        match &request.command {
            Command::Focus(id) => {
                if let Err(e) = self.choose_node(id, true) {
                    request.reply(Err(e.to_string()));
                    return None;
                }
                self.layout.show(PanelTab::Workflow);
            }
            Command::Fit => {
                self.layout.show(PanelTab::Workflow);
                self.canvas.fit();
            }
            Command::Inspect => {}
        }
        Some(request)
    }

    pub(super) fn complete_view_command(&self, command: Option<Pending>) {
        if let Some(request) = command {
            let mut state = self.canvas.view_state();
            state.status = self.status.clone();
            state.workflow = self.work.dir.clone();
            state.run_id = self.work.run_id;
            state.event_count = self.work.inspect.count;
            if let Some(Current::Saved(id)) = self.chat.current {
                state.conversation = Some(id);
            }
            let layout = &self.layout;
            state.panel = Some(
                match (layout.open, layout.max) {
                    (false, _) => "closed",
                    (true, false) => "docked",
                    (true, true) => "max",
                }
                .into(),
            );
            if layout.open {
                state.tab = Some(
                    match layout.tab {
                        PanelTab::Workflow if self.page == Detail::Process => "loop",
                        PanelTab::Workflow => "definition",
                        PanelTab::Runs => "runs",
                        PanelTab::Roles => "roles",
                    }
                    .into(),
                );
            }
            request.reply(Ok(state));
        }
    }
}
