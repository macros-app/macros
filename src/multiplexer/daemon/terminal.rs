//! Headless PTY terminal wrapper for [`super::SessionCore`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::multiplexer::protocol::WireTermSnapshot;
use crate::multiplexer::term_wire::{
    TermDeltaTracker, TerminalResizeTracker, build_wire_term_snapshot,
};

/// One live PTY terminal owned by [`SessionCore`] (powered by pure-Rust `rustty`).
pub struct HeadlessTerminal {
    pub session: Arc<rustty::TerminalSession>,
    pub _observation: rustty::TerminalObservation,
    pub auto_rename: bool,
    pub launched_executable: String,
    pub launched_args: Vec<String>,
    pub is_shell_launch: bool,
    pub foreground_args: Vec<String>,
    pub last_command: Option<String>,
    pub last_command_from_shell: bool,
    pub command_running: bool,
    pub command_started_at: Option<std::time::Instant>,
    pub current_command_reported: bool,
    pub agent_prompt: crate::terminal_name::AgentPromptTracker,
    pub agent_uses_osc99: bool,
    pub wire_notified_since_input: bool,
    pub last_fg_poll: Option<std::time::Instant>,
    pub title: String,
    pub cwd: Option<String>,
    pub exited: bool,
    pub delta_tracker: TermDeltaTracker,
    pub resize_tracker: TerminalResizeTracker,
}

impl HeadlessTerminal {
    pub(super) fn refresh_foreground_args(&mut self, force: bool) {
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);
        if self.exited {
            return;
        }
        let now = std::time::Instant::now();
        if !force
            && self
                .last_fg_poll
                .is_some_and(|prev| now.duration_since(prev) < POLL_INTERVAL)
        {
            return;
        }
        self.last_fg_poll = Some(now);
        self.foreground_args = self.session.foreground_process_args();
        self.record_foreground_command();
        self.sync_active_agent();
    }

    pub(super) fn record_foreground_command(&mut self) {
        if self.last_command_from_shell {
            return;
        }
        if let Some(cmd) = crate::terminal_name::format_foreground_command(&self.foreground_args) {
            self.last_command = Some(cmd);
            self.last_command_from_shell = false;
        }
    }

    fn name_input(&self) -> crate::terminal_name::TerminalNameInput<'_> {
        let cwd = self.cwd.as_deref().map(Path::new);
        crate::terminal_name::TerminalNameInput {
            launched_executable: &self.launched_executable,
            launched_args: &self.launched_args,
            is_shell_launch: self.is_shell_launch,
            foreground_args: &self.foreground_args,
            title: &self.title,
            last_command: self.last_command.as_deref(),
            last_agent_command: self.agent_prompt.last_command(),
            command_running: self.command_running && self.current_command_reported,
            cwd,
        }
    }

    pub(super) fn sync_active_agent(&mut self) {
        let prev = self.agent_prompt.active_agent();
        let agent = crate::terminal_name::detect_active_agent(&self.name_input());
        self.agent_prompt.sync_agent(agent);
        if agent != prev {
            let returned_to_shell = agent.is_none()
                && crate::terminal_name::is_interactive_shell_args(&self.foreground_args);
            let switched_agent = prev.is_some() && agent.is_some();
            if returned_to_shell || switched_agent {
                self.agent_uses_osc99 = false;
            }
        }
    }

    pub(super) fn record_input_bytes(&mut self, bytes: &[u8]) -> bool {
        if self.agent_prompt.active_agent().is_none() {
            self.refresh_foreground_args(false);
        }
        self.wire_notified_since_input = false;
        self.agent_prompt.record_input_bytes(bytes)
    }

    pub(super) fn record_paste_text(&mut self, text: &str) {
        if self.agent_prompt.active_agent().is_none() {
            self.refresh_foreground_args(false);
        }
        self.wire_notified_since_input = false;
        self.agent_prompt.record_paste(text);
    }

    pub(super) fn desired_name(&self) -> String {
        crate::terminal_name::format_terminal_name(self.name_input())
    }
}

pub(super) fn snapshot_headless_terminal(
    term: &HeadlessTerminal,
    blobs: &mut HashMap<String, Vec<u8>>,
) -> WireTermSnapshot {
    let snap = term.session.snapshot();
    let mut register = |sha: String, png: Vec<u8>| {
        if blobs.len() > 64 {
            blobs.clear();
        }
        blobs.entry(sha).or_insert(png);
    };
    build_wire_term_snapshot(
        &snap,
        term.title.clone(),
        term.exited,
        term.cwd.clone(),
        &mut register,
    )
}
