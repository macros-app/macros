//! Editor side of the edit server (src/server.rs): visiting the files a
//! `macros --client` sends, `C-x #` (`server-edit`) to finish with one, and
//! starting or stopping the server from the `server` option.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gpui::Context;

use super::Editor;
use super::buffers::file_identity;
use crate::server::{Incoming, Reply, Status};

/// A client's 1-based `+LINE[:COLUMN]`.
type Goto = (usize, Option<usize>);

/// `+LINE[:COLUMN]` for files whose read is still in flight, by file identity;
/// applied when [`Editor::open_file`] installs the buffer.
static PENDING_GOTO: Mutex<Option<HashMap<PathBuf, Goto>>> = Mutex::new(None);

/// Take the position a client asked for on `path`, if any.
pub(super) fn take_server_goto(path: &Path) -> Option<Goto> {
    let mut pending = PENDING_GOTO.lock().unwrap();
    let map = pending.as_mut().filter(|m| !m.is_empty())?;
    map.remove(&file_identity(path))
}

/// Queue a 1-based `(line, col)` jump for `path` once its async file load completes.
pub(super) fn set_pending_goto(path: &Path, line: usize, col: Option<usize>) {
    let mut pending = PENDING_GOTO.lock().unwrap();
    pending
        .get_or_insert_with(HashMap::new)
        .insert(file_identity(path), (line, col));
}

/// A buffer visiting `path` was killed: it no longer holds up any client.
pub(super) fn server_buffer_killed(path: Option<&Path>) {
    if let Some(path) = path
        && crate::server::any_waiting()
    {
        crate::server::release(&file_identity(path));
    }
}

impl Editor {
    /// Start or stop the edit server to match the `server` option. `announce`
    /// echoes the outcome (an explicit change); at startup only failures are.
    pub(crate) fn reconcile_server(&mut self, announce: bool, cx: &mut Context<Self>) {
        let enabled = cx.global::<crate::settings::Settings>().server();
        match crate::server::reconcile(enabled) {
            Ok(Status::Started(path)) if announce => {
                self.echo(format!("Edit server listening on {}", path.display()), cx)
            }
            Ok(Status::Stopped) if announce => self.echo("Edit server stopped", cx),
            Ok(Status::Unchanged) if announce && enabled => self.echo(
                format!(
                    "Edit server already running on {}",
                    crate::server::running_path()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                ),
                cx,
            ),
            Ok(Status::OtherInstance(path)) if announce => self.echo(
                format!(
                    "Edit server not started: another Macros is serving {}",
                    path.display()
                ),
                cx,
            ),
            Ok(_) => {}
            Err(e) => self.echo(format!("Edit server not started: {e}"), cx),
        }
    }

    /// Visit the files a client sent (each at its `+LINE:COLUMN`), answer it,
    /// and — when it waits — hold it until `C-x #` releases every file.
    ///
    /// Routing rules:
    /// - When `request.inside_macros` is true (invoked from an embedded Macros
    ///   terminal), keep new buffers in the terminal's tab group (shifting to
    ///   that terminal's tab group first if `request.term_id` lives in another
    ///   one). Bare `macros` (no files) opens a fresh empty buffer inside that
    ///   same tab group.
    /// - When `request.inside_macros` is false and `request.files` is empty:
    ///   if `request.new_tab_group` is true (bare `macros` from an external
    ///   shell), start a new workspace tab group (seeded at `request.cwd`);
    ///   otherwise (`--activate`), simply focus the existing window.
    /// - Directories in `request.files` (e.g. `macros .`) open in dired.
    pub fn server_visit(&mut self, incoming: Incoming, cx: &mut Context<Self>) {
        let Incoming {
            request,
            mut client,
        } = incoming;

        // If invoked from an embedded Macros terminal, make sure we operate in
        // the tab group that owns that terminal.
        if request.inside_macros
            && let Some(tid) = request.term_id
            && let Some(term_buf) = self.terminals.get(&tid).map(|t| t.buffer_name.clone())
        {
            self.switch_to_other_tab_group_for_buffer(&term_buf, false, cx);
        }

        if request.files.is_empty() {
            if request.inside_macros {
                self.new_empty_buffer(cx);
                self.sync_tab_groups();
                cx.notify();
            } else if request.new_tab_group {
                self.new_workspace_tab_in_dir(request.cwd.as_deref(), cx);
            }
            client.send(&Reply::Opened { files: 0 });
            if request.wait {
                crate::server::hold(client, HashSet::new(), HashSet::new());
            }
            return;
        }

        let mut files = HashSet::new();
        let mut created = HashSet::new();
        let mut last_dir: Option<PathBuf> = None;
        for file in &request.files {
            if file.path.is_dir() {
                last_dir = Some(file.path.clone());
                continue;
            }
            let identity = file_identity(&file.path);
            if !self.is_visiting(&identity) && !self.pending_opens.contains(&identity) {
                created.insert(identity.clone());
            }
            if let Some(line) = file.line {
                PENDING_GOTO
                    .lock()
                    .unwrap()
                    .get_or_insert_default()
                    .insert(identity.clone(), (line, file.column));
            }
            if request.inside_macros {
                self.find_file_in_current_pane(&file.path.to_string_lossy(), cx);
            } else {
                self.find_file(&file.path.to_string_lossy(), cx);
            }
            // Already open: find_file switched to it synchronously.
            if self
                .active
                .path
                .as_deref()
                .is_some_and(|p| file_identity(p) == identity)
                && let Some(goto) = take_server_goto(&file.path)
            {
                self.goto_line_column(goto, cx);
            }
            files.insert(identity);
        }
        if let Some(dir) = last_dir {
            let dir = format!("{}/", dir.to_string_lossy().trim_end_matches('/'));
            self.publish_point();
            self.script.dispatch_action("dired-in", Some(&dir));
        }
        client.send(&Reply::Opened {
            files: request.files.len(),
        });
        if request.wait {
            if !files.is_empty() {
                self.echo("When done with a buffer, type C-x #", cx);
            }
            crate::server::hold(client, files, created);
        }
    }

    /// Move point to 1-based `line` and `column` (column 1 when absent).
    pub(super) fn goto_line_column(&mut self, (line, column): Goto, cx: &mut Context<Self>) {
        if self.active.grid.is_some() {
            return;
        }
        let offset = self.active.buffer.byte_at_char_column(
            line.saturating_sub(1),
            column.unwrap_or(1).saturating_sub(1),
        );
        self.move_to(offset, cx);
    }

    /// `C-x #` (Emacs `server-edit`): save the current buffer, tell any client
    /// waiting on it that it is done, and move on to the next client buffer. A
    /// buffer the server opened just for the client is killed.
    pub(super) fn server_edit(&mut self, cx: &mut Context<Self>) {
        let identity = self.active.path.as_deref().map(file_identity);
        let Some(identity) = identity.filter(|id| crate::server::is_waited_on(id)) else {
            self.echo("No server buffers remain to edit", cx);
            return;
        };
        if self.active.modified && !self.save_active_sync(true, cx) {
            return; // the save failure is already in the echo area
        }
        let released = crate::server::release(&identity);
        if released.created {
            self.kill_active_buffer(cx);
        }
        // Emacs moves on to the next buffer a client is still waiting on.
        let next = crate::server::waited_files().into_iter().find_map(|file| {
            self.docs()
                .find(|d| d.path.as_deref().is_some_and(|p| file_identity(p) == file))
                .map(|d| d.name.clone())
        });
        if let Some(name) = next {
            self.switch_to_buffer(&name, cx);
        }
        let message = match released.finished {
            0 => "Done with this buffer; the client waits on others".to_string(),
            1 => "Client finished".to_string(),
            n => format!("{n} clients finished"),
        };
        self.echo(message, cx);
    }

    /// Install or remove the `macros` command on the user's `PATH` on a
    /// background thread (so a macOS administrator prompt never blocks the UI)
    /// and report the result in the echo area.
    pub(super) fn run_cli_install(&mut self, uninstall: bool, cx: &mut Context<Self>) {
        self.echo(
            if uninstall {
                "Removing 'macros' CLI from PATH…"
            } else {
                "Installing 'macros' CLI in PATH…"
            },
            cx,
        );
        let task = cx.background_executor().spawn(async move {
            if uninstall {
                crate::cli_install::uninstall_cli()
            } else {
                crate::cli_install::install_cli()
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |editor, cx| match result {
                Ok(outcome) => editor.echo(outcome.message(), cx),
                Err(err) => editor.echo(err, cx),
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {

    use gpui::{Entity, TestAppContext};

    use super::super::*;
    use super::{Incoming, Reply, file_identity};
    use crate::server::{FileArg, Request};

    fn setup(cx: &mut TestAppContext) -> (Entity<Editor>, PathBuf) {
        test_context(cx);
        let dir = std::env::temp_dir().join(format!("macros-server-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let editor = cx.new(Editor::new);
        editor.update(cx, |e, cx| {
            for src in crate::runtime::startup_scripts() {
                e.run_script_blocking(src, cx);
            }
            e.mark_config_loaded(cx);
        });
        settle(&editor, cx);
        (editor, dir)
    }

    fn settle(editor: &Entity<Editor>, cx: &mut TestAppContext) {
        for _ in 0..6 {
            cx.run_until_parked();
            editor.read_with(cx, |e, _| {
                let _ = e.script.eval("0");
            });
            cx.run_until_parked();
        }
    }

    fn reply(far: &mut impl std::io::BufRead) -> Reply {
        let mut line = String::new();
        far.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    }

    #[gpui::test]
    fn client_file_opens_at_position_and_c_x_hash_saves_and_releases(cx: &mut TestAppContext) {
        let (ed, dir) = setup(cx);
        let path = dir.join("COMMIT_EDITMSG");
        std::fs::write(&path, "one\ntwo words\nthree\n").unwrap();
        let (client, mut far) = crate::server::test_client();
        let request = Request {
            version: crate::server::PROTOCOL_VERSION,
            token: String::new(),
            wait: true,
            files: vec![FileArg {
                path: path.clone(),
                line: Some(2),
                column: Some(5),
            }],
            cwd: None,
            new_tab_group: false,
            inside_macros: false,
            term_id: None,
        };
        ed.update(cx, |e, cx| e.server_visit(Incoming { request, client }, cx));
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Opened { files: 1 });
        ed.read_with(cx, |e, _| {
            assert_eq!(e.active.path.as_deref(), Some(path.as_path()));
            // Line 2, column 5: just before "words".
            assert_eq!(e.active.selected_range, 8..8);
        });
        assert!(crate::server::is_waited_on(&file_identity(&path)));

        ed.update(cx, |e, cx| {
            e.edit(8..8, "more ");
            e.apply_command(EditorCommand::ServerEdit, cx);
        });
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Done);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "one\ntwo more words\nthree\n"
        );
        // The server opened the buffer for the client, so it is gone again.
        ed.read_with(cx, |e, _| {
            assert!(!e.is_visiting(&file_identity(&path)));
            assert_eq!(e.status.to_string(), "Client finished");
        });

        // Not a client buffer: nothing to finish.
        ed.update(cx, |e, cx| e.apply_command(EditorCommand::ServerEdit, cx));
        ed.read_with(cx, |e, _| {
            assert_eq!(e.status.to_string(), "No server buffers remain to edit")
        });
    }

    #[gpui::test]
    fn killing_a_client_buffer_releases_its_client(cx: &mut TestAppContext) {
        let (ed, dir) = setup(cx);
        let path = dir.join("killed.txt");
        std::fs::write(&path, "x\n").unwrap();
        let (client, mut far) = crate::server::test_client();
        let request = Request {
            version: crate::server::PROTOCOL_VERSION,
            token: String::new(),
            wait: true,
            files: vec![FileArg {
                path: path.clone(),
                line: None,
                column: None,
            }],
            cwd: None,
            new_tab_group: false,
            inside_macros: false,
            term_id: None,
        };
        ed.update(cx, |e, cx| e.server_visit(Incoming { request, client }, cx));
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Opened { files: 1 });
        ed.update(cx, |e, cx| e.apply_command(EditorCommand::KillBuffer, cx));
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Done);
    }

    #[gpui::test]
    fn bare_external_macros_starts_new_tab_group_while_activate_does_not(cx: &mut TestAppContext) {
        let (ed, dir) = setup(cx);
        let file = dir.join("existing.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        ed.update(cx, |e, cx| {
            cx.global_mut::<crate::settings::Settings>().set(
                "startup-buffer".into(),
                crate::settings::OptionValue::Str("empty".into()),
            );
            e.find_file(&file.to_string_lossy(), cx);
        });
        settle(&ed, cx);

        let initial_groups = ed.read_with(cx, |e, _| e.tab_group_snapshots().len());
        assert_eq!(initial_groups, 1);

        // `--activate` (no files, new_tab_group = false): focuses without creating a new tab group.
        let (client, mut far) = crate::server::test_client();
        let req = Request {
            version: crate::server::PROTOCOL_VERSION,
            token: String::new(),
            wait: false,
            files: Vec::new(),
            cwd: Some(dir.clone()),
            new_tab_group: false,
            inside_macros: false,
            term_id: None,
        };
        ed.update(cx, |e, cx| {
            e.server_visit(
                Incoming {
                    request: req,
                    client,
                },
                cx,
            )
        });
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Opened { files: 0 });
        ed.read_with(cx, |e, _| {
            assert_eq!(e.tab_group_snapshots().len(), 1);
            assert_eq!(e.active.path.as_deref(), Some(file.as_path()));
        });

        // Bare external `macros` (no files, new_tab_group = true): starts a new tab group.
        let (client, mut far) = crate::server::test_client();
        let req = Request {
            version: crate::server::PROTOCOL_VERSION,
            token: String::new(),
            wait: false,
            files: Vec::new(),
            cwd: Some(dir.clone()),
            new_tab_group: true,
            inside_macros: false,
            term_id: None,
        };
        ed.update(cx, |e, cx| {
            e.server_visit(
                Incoming {
                    request: req,
                    client,
                },
                cx,
            )
        });
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Opened { files: 0 });
        ed.read_with(cx, |e, _| {
            assert_eq!(e.tab_group_snapshots().len(), 2);
            assert!(e.active.name.starts_with("[No Name]"));
        });
    }

    #[gpui::test]
    fn macros_inside_terminal_keeps_new_buffers_in_current_tab_group(cx: &mut TestAppContext) {
        let (ed, dir) = setup(cx);
        let a_path = dir.join("alpha.rs");
        let b_path = dir.join("beta.rs");
        std::fs::write(&a_path, "pub fn a() {}\n").unwrap();
        std::fs::write(&b_path, "pub fn b() {}\n").unwrap();

        // Tab group 1 has alpha.rs; tab group 2 has beta.rs (simulating two groups).
        ed.update(cx, |e, cx| {
            e.find_file(&a_path.to_string_lossy(), cx);
        });
        settle(&ed, cx);
        let group1_id = ed.read_with(cx, |e, _| {
            e.tab_group_snapshots()
                .into_iter()
                .find(|g| g.active)
                .unwrap()
                .id
        });
        ed.update(cx, |e, cx| {
            e.new_workspace_tab_with_action(
                crate::editor::titlebar_menu::NewBufferMenuAction::NewEmptyBuffer,
                cx,
            );
            e.find_file(&b_path.to_string_lossy(), cx);
        });
        settle(&ed, cx);
        let group2_id = ed.read_with(cx, |e, _| {
            e.tab_group_snapshots()
                .into_iter()
                .find(|g| g.active)
                .unwrap()
                .id
        });
        assert_ne!(group1_id, group2_id);

        // 1. Bare `macros` from inside a Macros terminal in tab group 2:
        //    opens a fresh buffer inside tab group 2 (does NOT create a 3rd tab group).
        let (client, mut far) = crate::server::test_client();
        let req = Request {
            version: crate::server::PROTOCOL_VERSION,
            token: String::new(),
            wait: false,
            files: Vec::new(),
            cwd: Some(dir.clone()),
            new_tab_group: false,
            inside_macros: true,
            term_id: None,
        };
        ed.update(cx, |e, cx| {
            e.server_visit(
                Incoming {
                    request: req,
                    client,
                },
                cx,
            )
        });
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Opened { files: 0 });
        ed.read_with(cx, |e, _| {
            let groups = e.tab_group_snapshots();
            assert_eq!(groups.len(), 2);
            assert_eq!(groups.iter().find(|g| g.active).unwrap().id, group2_id);
            assert!(e.active.name.starts_with("[No Name]"));
        });

        // 2. `macros alpha.rs` from inside a Macros terminal in tab group 2:
        //    opens alpha.rs inside tab group 2 rather than shifting to tab group 1.
        let (client, mut far) = crate::server::test_client();
        let req = Request {
            version: crate::server::PROTOCOL_VERSION,
            token: String::new(),
            wait: false,
            files: vec![FileArg {
                path: a_path.clone(),
                line: None,
                column: None,
            }],
            cwd: Some(dir.clone()),
            new_tab_group: false,
            inside_macros: true,
            term_id: None,
        };
        ed.update(cx, |e, cx| {
            e.server_visit(
                Incoming {
                    request: req,
                    client,
                },
                cx,
            )
        });
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Opened { files: 1 });
        ed.read_with(cx, |e, _| {
            let groups = e.tab_group_snapshots();
            assert_eq!(groups.len(), 2);
            assert_eq!(groups.iter().find(|g| g.active).unwrap().id, group2_id);
            assert_eq!(e.active.path.as_deref(), Some(a_path.as_path()));
        });
    }

    #[gpui::test]
    fn directory_argument_opens_dired_and_does_not_block_waiting_client(cx: &mut TestAppContext) {
        let (ed, dir) = setup(cx);
        let (client, mut far) = crate::server::test_client();
        let req = Request {
            version: crate::server::PROTOCOL_VERSION,
            token: String::new(),
            wait: true,
            files: vec![FileArg {
                path: dir.clone(),
                line: None,
                column: None,
            }],
            cwd: Some(dir.clone()),
            new_tab_group: false,
            inside_macros: false,
            term_id: None,
        };
        ed.update(cx, |e, cx| {
            e.server_visit(
                Incoming {
                    request: req,
                    client,
                },
                cx,
            )
        });
        settle(&ed, cx);
        assert_eq!(reply(&mut far), Reply::Opened { files: 1 });
        // Directories don't have a saved file buffer to release via C-x #, so
        // waiting finishes immediately after opening dired.
        assert_eq!(reply(&mut far), Reply::Done);
        ed.read_with(cx, |e, _| {
            assert_eq!(e.active.name, "*dired*");
        });
    }
}
