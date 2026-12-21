use desktop_ui::bridge::{BridgeRequest, GuiBridge};
use eframe::egui;
use hft_app::{ReplayCommand, ReplaySpeed, ReplayState, ReplayView};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct ReplayPanel {
    manifest: String,
    view: Option<ReplayView>,
    pending: Option<(u64, Instant)>,
    last_poll: Option<Instant>,
    feedback: Option<ReplayFeedback>,
    speed: usize,
}

enum ReplayFeedback {
    ResponseTimedOut,
    Failed(String),
}

const SPEEDS: [(&str, ReplaySpeed); 5] = [
    ("1×", ReplaySpeed::One),
    ("¼×", ReplaySpeed::Quarter),
    ("½×", ReplaySpeed::Half),
    ("2×", ReplaySpeed::Two),
    ("4×", ReplaySpeed::Four),
];

impl ReplayPanel {
    pub fn market_now_ms(&self) -> Option<u64> {
        self.view.as_ref().map(|view| view.clock_ms)
    }

    fn submit(&mut self, bridge: &mut GuiBridge, command: ReplayCommand) -> bool {
        if let Some(id) = bridge.send_request(BridgeRequest::Replay(command)) {
            self.pending = Some((id, Instant::now()));
            return true;
        }
        false
    }

    pub fn poll(&mut self, bridge: &mut GuiBridge, now: Instant, timeout: Duration) {
        if self.pending.is_some_and(|(_, sent)| now.duration_since(sent) >= timeout) {
            self.pending = None;
            self.feedback = Some(ReplayFeedback::ResponseTimedOut);
        }
        if self.pending.is_none()
            && self.last_poll.is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
            && self.submit(bridge, ReplayCommand::Inspect)
        {
            self.last_poll = Some(now);
        }
    }

    pub fn accept(&mut self, id: u64, view: Option<ReplayView>) -> bool {
        if !self.pending.is_some_and(|(pending, _)| pending == id) {
            return false;
        }
        let updated = self.view.as_ref().map(|view| (view.run_id, view.frames_applied, view.clock_ms))
            != view.as_ref().map(|view| (view.run_id, view.frames_applied, view.clock_ms));
        self.view = view;
        self.pending = None;
        if matches!(self.feedback, Some(ReplayFeedback::ResponseTimedOut)) {
            self.feedback = None;
        }
        updated
    }

    pub fn fail(&mut self, id: u64, message: &str) -> bool {
        if !self.pending.is_some_and(|(pending, _)| pending == id) {
            return false;
        }
        self.pending = None;
        self.feedback = Some(ReplayFeedback::Failed(message.to_string()));
        true
    }

    pub fn render(&mut self, ui: &mut egui::Ui, bridge: &mut GuiBridge) {
        egui::CollapsingHeader::new("Offline replay").show(ui, |ui| {
            ui.label("Inspect recorded market data. Order matching is unavailable in this mode.");
            let mut action = None;
            let ready = self.pending.is_none();
            if let Some(view) = &self.view {
                ui.label(format!(
                    "Run {} · {:?} · {:?} · {:?}",
                    view.run_id, view.source_class, view.state, view.session_status,
                ));
                ui.label(format!(
                    "Calendar: {} · {} frames · {} gaps",
                    view.calendar_version, view.frames_applied, view.gaps,
                ));
                ui.label(format!("SHA-256: {}", view.dataset_sha256));
                if let Some(fault) = &view.fault {
                    ui.label(format!("Replay fault: {fault}"));
                }
                let playable = matches!(view.state, ReplayState::Ready | ReplayState::Paused);
                let ended = matches!(view.state, ReplayState::Stopped | ReplayState::Finished);
                ui.horizontal_wrapped(|ui| {
                    egui::ComboBox::from_label("Playback speed").selected_text(SPEEDS[self.speed].0)
                        .show_ui(ui, |ui| {
                            for (index, (label, _)) in SPEEDS.iter().enumerate() {
                                ui.selectable_value(&mut self.speed, index, *label);
                            }
                        });
                    for (label, allowed, command) in [
                        ("Play", playable, ReplayCommand::Play(SPEEDS[self.speed].1)),
                        ("Pause", view.state == ReplayState::Running, ReplayCommand::Pause),
                        ("Step", playable, ReplayCommand::Step),
                        ("Stop", !ended, ReplayCommand::Stop),
                        ("Rewind", ended, ReplayCommand::Rewind),
                        ("Close", true, ReplayCommand::Close),
                    ] {
                        if ui.add_enabled(ready && allowed, egui::Button::new(label)).clicked() {
                            action = Some(command);
                        }
                    }
                });
            } else {
                ui.label("Replay manifest (absolute JSON path)");
                ui.add(egui::TextEdit::singleline(&mut self.manifest).char_limit(4096));
                if ui.add_enabled(ready && !self.manifest.trim().is_empty(), egui::Button::new("Load replay")).clicked() {
                    action = Some(ReplayCommand::LoadManifest(PathBuf::from(self.manifest.trim())));
                }
            }
            if let Some(command) = action {
                self.feedback = if self.submit(bridge, command) {
                    None
                } else {
                    Some(ReplayFeedback::Failed("Service busy. Try again.".into()))
                };
            }
            if self.pending.is_some() {
                ui.spinner();
            }
            match &self.feedback {
                Some(ReplayFeedback::ResponseTimedOut) => {
                    ui.label("Replay response unavailable; checking the service.");
                }
                Some(ReplayFeedback::Failed(error)) => {
                    ui.label(error);
                }
                None => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_replay_reply_clears_timeout_but_preserves_command_error() {
        let mut panel = ReplayPanel {
            pending: Some((2, Instant::now())),
            feedback: Some(ReplayFeedback::ResponseTimedOut),
            ..ReplayPanel::default()
        };
        panel.accept(1, None);
        assert!(matches!(panel.feedback, Some(ReplayFeedback::ResponseTimedOut)));
        panel.accept(2, None);
        assert!(panel.feedback.is_none());

        panel.pending = Some((3, Instant::now()));
        assert!(panel.fail(3, "fixture manifest rejected"));
        panel.pending = Some((4, Instant::now()));
        panel.accept(4, None);
        assert!(matches!(&panel.feedback, Some(ReplayFeedback::Failed(message))
            if message == "fixture manifest rejected"));
    }
}
