use super::{App, egui};
use pinode::view_control::{Command, POLL_INTERVAL, Pending};

impl App {
    pub(super) fn receive_view_command(&mut self, ctx: &egui::Context) -> Option<Pending> {
        let server = self.view_control.as_ref()?;
        ctx.request_repaint_after(POLL_INTERVAL);
        if !self.opening && (!self.canvas.has_viewport() || self.canvas.is_dragging_module()) {
            return None;
        }
        let request = server.next()?;
        if self.opening {
            request.reply(Err("当前窗口仍在选择工程，画布未打开".into()));
            return None;
        }
        if let Err(err) = self.sync_view_project() {
            request.reply(Err(format!("{err:#}")));
            return None;
        }
        match request.command {
            Command::Focus(id) | Command::Expand(id) | Command::Collapse(id)
                if self.node(Some(id)).is_none() =>
            {
                request.reply(Err(format!("找不到节点 #{id}")));
                return None;
            }
            Command::Focus(id) => self.show_node(id),
            Command::Expand(id) => self.canvas.expand(id),
            Command::Collapse(id) => self.canvas.collapse(id),
            Command::Fit => self.canvas.fit(),
            Command::Inspect => {}
        }
        Some(request)
    }

    fn sync_view_project(&mut self) -> anyhow::Result<()> {
        if self.p()?.data_version()? != self.data_version {
            self.reload()?;
        }
        Ok(())
    }

    pub(super) fn complete_view_command(&self, command: Option<Pending>) {
        if let Some(request) = command {
            request.reply(Ok(self.canvas.view_state(&self.nodes, self.selected)));
        }
    }
}
