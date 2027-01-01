//! Host file saves, image uploads, remote LSP requests, decoration snapshots, and wire builders.

use super::*;

impl Editor {
    pub(in crate::editor) fn multiplexer_uploads_dir(&self) -> PathBuf {
        self.multiplexer_host
            .as_ref()
            .and_then(|h| h.sync.lock().unwrap().uploads_dir_override.clone())
            .unwrap_or_else(|| crate::multiplexer::multiplexer_cache_dir().join("uploads"))
    }

    pub(super) fn multiplexer_upload_buffer_image(
        &mut self,
        buf_id: BufferId,
        filename: &str,
        bytes: &[u8],
        cx: &mut Context<Self>,
    ) -> Result<UploadResponse, (ErrorCode, String)> {
        let doc_path = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return Err((
                    ErrorCode::BufferNotFound,
                    format!("buffer {buf_id} not found"),
                ));
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return Err((ErrorCode::Forbidden, "buffer is private".into()));
            }
            if doc.read_only {
                return Err((
                    ErrorCode::ReadOnlyOrNarrowed,
                    format!("buffer {} is read-only", doc.name),
                ));
            }
            doc.path.clone()
        };

        let asset_dir = cx
            .global::<crate::settings::Settings>()
            .prose_image_dir()
            .to_string();
        let uploads_dir = self.multiplexer_uploads_dir();
        let resp = validate_and_place_buffer_image(
            doc_path.as_deref(),
            &asset_dir,
            &uploads_dir,
            filename,
            bytes,
        )?;

        // Pre-register the uploaded bytes in the host blob cache so any
        // subscribed client can immediately fetch `/v1/blobs/{sha256}`.
        if let Some(host) = &self.multiplexer_host {
            let mut sync = host.sync.lock().unwrap();
            insert_blob_bounded(&mut sync.blobs, resp.sha256.clone(), bytes.to_vec(), 128);
        }
        Ok(resp)
    }

    pub(super) fn multiplexer_save_buffer_as_by_id(
        &mut self,
        buf_id: BufferId,
        raw_path: &str,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: "save path cannot be empty".into(),
                client_op_id: None,
            }];
        }
        let mut target = PathBuf::from(expand_path(trimmed));
        {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: None,
                }];
            }
            if doc.special.is_some() || doc.grid.is_some() || doc.hex.is_some() {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("buffer {} does not support save-as", doc.name),
                    client_op_id: None,
                }];
            }
            if trimmed.ends_with('/') || target.is_dir() {
                let name = doc
                    .path
                    .as_deref()
                    .and_then(Path::file_name)
                    .map_or_else(|| doc.name.clone(), |n| n.to_string_lossy().into());
                target.push(name);
            }
        }

        // Prevent overwriting a file visited by another buffer on the host.
        let target_id = super::buffers::file_identity(&target);
        let conflict = [&self.active]
            .into_iter()
            .chain(self.inactive.iter())
            .find(|d| d.id != buf_id && super::buffers::visits_identity(d, &target_id))
            .map(|d| d.name.clone());
        if let Some(other) = conflict {
            return vec![ServerMsg::Error {
                code: ErrorCode::InvalidRequest,
                message: format!("{} is already visited by {other}", target.display()),
                client_op_id: None,
            }];
        }

        // Check exclusion patterns for the new path.
        if let Some(host) = &self.multiplexer_host {
            let sync = host.sync.lock().unwrap();
            let base = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let path_str = target.to_string_lossy();
            if is_excluded_buffer(&base, Some(&path_str), &sync.exclude_patterns) {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: format!("path '{}' is excluded by host policy", target.display()),
                    client_op_id: None,
                }];
            }
        }

        let new_base = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty());
        let unique_name = new_base.map(|base| self.unique_buffer_name(&base, &target));

        let old_name = self.doc_by_id(buf_id).map(|d| d.name.clone());
        if let Some(doc) = self.doc_by_id_mut(buf_id) {
            doc.path = Some(target.clone());
        }
        if let (Some(old), Some(new)) = (old_name, unique_name)
            && old != new
        {
            let _ = self.rename_buffer_named(&old, &new, cx);
        }

        let replies = self.multiplexer_save_buffer_by_id(buf_id, cx);
        if replies.is_empty() {
            // Ensure all subscribed clients receive the updated visited path & metadata.
            self.multiplexer_host_on_doc_replaced(buf_id);
        }
        replies
    }

    pub(super) fn multiplexer_save_buffer_by_id(
        &mut self,
        buf_id: BufferId,
        cx: &mut Context<Self>,
    ) -> Vec<ServerMsg> {
        let (path, is_prose) = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            let allowed = self
                .multiplexer_host
                .as_ref()
                .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
            if !allowed {
                return vec![ServerMsg::Error {
                    code: ErrorCode::Forbidden,
                    message: "buffer is private".into(),
                    client_op_id: None,
                }];
            }
            let Some(path) = doc.path.clone() else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::InvalidRequest,
                    message: format!("buffer {} has no file path", doc.name),
                    client_op_id: None,
                }];
            };
            let is_prose = doc.prose.is_some() || is_prose_major_mode(doc.modes.major());
            (path, is_prose)
        };

        // Relocate any staged Writer images into `<doc_dir>/<prose-image-dir>/`
        // and rewrite their Markdown links before writing the buffer to disk.
        let mut relocated_any = false;
        if is_prose {
            let staged_root = self.multiplexer_uploads_dir();
            let asset_dir = cx
                .global::<crate::settings::Settings>()
                .prose_image_dir()
                .to_string();
            let current_text = self
                .doc_by_id(buf_id)
                .map(|d| d.buffer.full_text())
                .unwrap_or_default();
            let (updated, relocated) = crate::prose::image::relocate_staged_images_in_markdown(
                &current_text,
                &staged_root,
                &path,
                &asset_dir,
            );
            if !relocated.is_empty() {
                relocated_any = true;
                if let Some(doc) = self.doc_by_id_mut(buf_id) {
                    let len = doc.buffer.len();
                    doc.buffer.replace(0..len, &updated);
                    let clamped_start = doc.selected_range.start.min(doc.buffer.len());
                    let clamped_end = doc.selected_range.end.min(doc.buffer.len());
                    doc.selected_range = clamped_start..clamped_end;
                    if let Some(p) = doc.prose.as_deref_mut() {
                        p.sync(&updated);
                    }
                }
                if let Some(host) = &self.multiplexer_host {
                    let mut sync = host.sync.lock().unwrap();
                    for r in &relocated {
                        if let Ok(bytes) = std::fs::read(&r.dest_path) {
                            sync.blobs.entry(r.sha256.clone()).or_insert(bytes);
                        }
                    }
                }
            }
        }

        let bytes = {
            let Some(doc) = self.doc_by_id(buf_id) else {
                return vec![ServerMsg::Error {
                    code: ErrorCode::BufferNotFound,
                    message: format!("buffer {buf_id} not found"),
                    client_op_id: None,
                }];
            };
            match doc.save_bytes() {
                Ok(b) => b,
                Err(e) => {
                    return vec![ServerMsg::Error {
                        code: ErrorCode::Internal,
                        message: format!("save failed: {e}"),
                        client_op_id: None,
                    }];
                }
            }
        };
        let ticket = crate::save::ticket(&path);
        if let Err(e) = crate::save::write_sequenced(&ticket, &path, &bytes) {
            return vec![ServerMsg::Error {
                code: ErrorCode::Internal,
                message: format!("write {}: {e}", path.display()),
                client_op_id: None,
            }];
        }
        let saved_uri = if let Some(doc) = self.doc_by_id_mut(buf_id) {
            doc.mark_saved();
            Some(document_uri(doc))
        } else {
            None
        };
        if let Some(uri) = saved_uri {
            self.lsp_did_save(&uri);
        }
        self.rewatch_file(&path, cx);
        if relocated_any {
            self.multiplexer_host_on_doc_replaced(buf_id);
        }
        if let Some(summary) = self.multiplexer_summary_for_id(buf_id)
            && let Some(host) = &self.multiplexer_host
        {
            host.hub.broadcast_all(ServerMsg::BufferUpdated { summary });
        }
        cx.notify();
        Vec::new()
    }

    // ── Host-side LSP diagnostics / hover fallback ──────────────────────────

    pub(super) fn multiplexer_handle_lsp_request(
        &self,
        buf_id: BufferId,
        point: usize,
        kind: RemoteLspKind,
    ) -> RemoteLspResult {
        let Some(doc) = self.doc_by_id(buf_id) else {
            return RemoteLspResult::Error {
                message: "buffer not found".into(),
            };
        };
        let allowed = self
            .multiplexer_host
            .as_ref()
            .is_some_and(|h| h.sync.lock().unwrap().is_buffer_allowed(doc));
        if !allowed {
            return RemoteLspResult::Error {
                message: "buffer is private".into(),
            };
        }
        match kind {
            RemoteLspKind::Hover => {
                let uri = document_uri(doc);
                let (line, _) = doc.buffer.byte_to_position(point.min(doc.buffer.len()));
                let diags: Vec<String> = self
                    .diagnostics
                    .get(&uri)
                    .into_iter()
                    .flatten()
                    .filter(|d| d.start.line <= line && line <= d.end.line)
                    .map(|d| d.message.clone())
                    .collect();
                RemoteLspResult::Hover {
                    text: (!diags.is_empty()).then(|| diags.join("\n")),
                }
            }
            RemoteLspKind::Complete => RemoteLspResult::Completions { items: Vec::new() },
            RemoteLspKind::Definition | RemoteLspKind::References => RemoteLspResult::Locations {
                locations: Vec::new(),
            },
            RemoteLspKind::CodeAction => RemoteLspResult::Actions { titles: Vec::new() },
            RemoteLspKind::Rename { .. } => RemoteLspResult::Renamed { files_changed: 0 },
        }
    }

    // ── Decoration & Blob serialization ─────────────────────────────────────

    pub(super) fn build_decorations(
        &self,
        doc: &Document,
        sync: &mut HostSyncStore,
    ) -> DecorationState {
        let mut line_images = Vec::new();
        for (&line, (path, width)) in &doc.line_images {
            if let Ok(bytes) = std::fs::read(path) {
                let sha = crate::util::hex_encode(Sha256::digest(&bytes));
                sync.blobs.entry(sha.clone()).or_insert(bytes);
                line_images.push(WireLineImage {
                    line,
                    sha256: sha,
                    width: *width,
                });
            }
        }
        let prose_images = if doc.prose.is_some() || is_prose_major_mode(doc.modes.major()) {
            let text = doc.buffer.full_text();
            collect_prose_images(&text, doc.path.as_deref(), &mut sync.blobs, 128)
        } else {
            HashMap::new()
        };
        let uri = document_uri(doc);
        let diagnostics = self
            .diagnostics
            .get(&uri)
            .map(|list| {
                list.iter()
                    .map(|d| WireDiagnostic {
                        start_line: d.start.line,
                        start_col: d.start.character,
                        end_line: d.end.line,
                        end_col: d.end.character,
                        severity: match d.severity {
                            crate::lsp::Severity::Error => 1,
                            crate::lsp::Severity::Warning => 2,
                            crate::lsp::Severity::Info => 3,
                            crate::lsp::Severity::Hint => 4,
                        },
                        message: d.message.clone(),
                        source: None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        DecorationState {
            line_faces: doc
                .line_faces
                .iter()
                .map(|(&l, f)| (l, f.to_string()))
                .collect(),
            line_icons: doc
                .line_icons
                .iter()
                .map(|(&l, icons)| {
                    (
                        l,
                        icons
                            .iter()
                            .map(|(col, asset, tint)| {
                                (
                                    *col,
                                    asset.to_string(),
                                    tint.as_ref().map(|t| t.to_string()),
                                )
                            })
                            .collect(),
                    )
                })
                .collect(),
            gutter_dots: doc
                .gutter_dots
                .iter()
                .map(|(&l, f)| (l, f.to_string()))
                .collect(),
            diff_marks: doc
                .diff_marks
                .iter()
                .map(|(&l, m)| {
                    let s = match m {
                        DiffMark::Added => "added",
                        DiffMark::Modified => "modified",
                        DiffMark::Removed => "removed",
                    };
                    (l, s.to_string())
                })
                .collect(),
            line_images,
            prose_images,
            overlay_faces: doc
                .overlays
                .faces
                .iter()
                .map(|(r, f)| (r.start, r.end, f.to_string()))
                .collect(),
            hidden_ranges: doc
                .overlays
                .hidden
                .iter()
                .map(|r| (r.start, r.end))
                .collect(),
            folds: doc
                .overlays
                .folds
                .iter()
                .map(|r| (r.start, r.end))
                .collect(),
            suffixes: doc
                .overlays
                .suffixes
                .iter()
                .map(|(&l, (t, f))| (l, (t.to_string(), f.to_string())))
                .collect(),
            indents: doc.overlays.indents.clone(),
            scales: doc.overlays.scales.clone(),
            fold_markers: doc.overlays.fold_markers.clone(),
            diagnostics,
        }
    }
}

// ── Pure helpers ────────────────────────────────────────────────────────────

pub(super) fn build_text_meta(doc: &Document) -> TextMeta {
    TextMeta {
        name: doc.name.clone(),
        path: doc.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
        major_mode: doc.modes.major().to_string(),
        minor_modes: doc
            .modes
            .minor_names()
            .into_iter()
            .map(str::to_string)
            .collect(),
        modified: doc.modified,
        read_only: doc.read_only,
        special_mode: doc.special.clone(),
        narrow: doc.narrow.as_ref().map(|r| (r.start, r.end)),
        locals: doc.locals.clone(),
    }
}

pub(super) fn build_syntax_highlights_for_doc(
    doc: &Document,
    buf_id: BufferId,
    rev: u64,
    start_byte: usize,
    end_byte: usize,
) -> ServerMsg {
    let language = doc.modes.active_language().map(str::to_string).or_else(|| {
        (doc.highlighter.is_some() && doc.modes.major() == "anvil-repl-mode")
            .then(|| "scheme".to_string())
    });
    build_syntax_highlights_from_parts(
        buf_id,
        rev,
        &doc.buffer,
        doc.highlighter.as_ref(),
        language,
        start_byte,
        end_byte,
    )
}

pub(super) fn snapshot_terminal(
    term: &Terminal,
    blobs: &mut HashMap<String, Vec<u8>>,
) -> WireTermSnapshot {
    let snap = term.session().snapshot();
    let cwd = term.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
    let mut register = |sha: String, png: Vec<u8>| {
        blobs.entry(sha).or_insert(png);
    };
    build_wire_term_snapshot(&snap, term.title.clone(), term.exited, cwd, &mut register)
}

pub(super) fn build_grid_meta(grid: &grid::GridDoc, modified: bool, read_only: bool) -> GridMeta {
    let sheet_count = grid.wb.sheets().len();
    let sheets = (0..sheet_count)
        .map(|i| GridSheetMeta {
            name: grid.wb.sheet(i).name.clone(),
            rows: grid.wb.used_rows(i),
            cols: grid.wb.used_cols(i),
            frozen_rows: grid.view.frozen_rows,
            frozen_cols: grid.view.frozen_cols,
            col_widths: HashMap::new(),
        })
        .collect();
    GridMeta {
        active_sheet: grid.xlsx.sheet,
        sheets,
        modified,
        read_only,
    }
}

pub(super) fn wire_grid_cell(
    grid: &grid::GridDoc,
    sheet: usize,
    row: usize,
    col: usize,
) -> WireGridCell {
    wire_grid_cell_from_parts(&grid.wb, &grid.formulas, &grid.formats, sheet, row, col)
}

pub(super) fn build_grid_viewport(
    grid: &grid::GridDoc,
    sheet: usize,
    row_start: usize,
    row_end: usize,
    col_start: usize,
    col_end: usize,
) -> GridViewportData {
    wire_build_grid_viewport(
        &grid.wb,
        &grid.formulas,
        &grid.formats,
        sheet,
        sheet,
        row_start,
        row_end,
        col_start,
        col_end,
    )
}

pub(super) fn search_project_files(
    root: &str,
    query: &str,
    max_hits: usize,
    exclude_patterns: &[String],
) -> Vec<SearchHit> {
    if query.is_empty() {
        return Vec::new();
    }
    let root_path = Path::new(root);
    let root_base = root_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string());
    if is_excluded_buffer(&root_base, Some(root), exclude_patterns) {
        return Vec::new();
    }
    if let Ok(canon) = std::fs::canonicalize(root_path) {
        let cstr = canon.to_string_lossy();
        let cbase = canon
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| cstr.to_string());
        if is_excluded_buffer(&cbase, Some(&cstr), exclude_patterns) {
            return Vec::new();
        }
    }
    let Ok(matcher) = grep_regex::RegexMatcher::new(query) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    let mut searcher = grep_searcher::Searcher::new();
    for entry in ignore::WalkBuilder::new(root).build().flatten() {
        if hits.len() >= max_hits {
            break;
        }
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path_str = entry.path().to_string_lossy().into_owned();
        let base = entry
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone());
        if is_excluded_buffer(&base, Some(&path_str), exclude_patterns) {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(entry.path()) {
            let cstr = canon.to_string_lossy();
            let cbase = canon
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cstr.to_string());
            if is_excluded_buffer(&cbase, Some(&cstr), exclude_patterns) {
                continue;
            }
        }
        let _ = searcher.search_path(
            &matcher,
            entry.path(),
            grep_searcher::sinks::UTF8(|line_num, line| {
                if hits.len() < max_hits {
                    hits.push(SearchHit {
                        path: path_str.clone(),
                        line: (line_num as usize).saturating_sub(1),
                        col: 0,
                        text: line.trim_end_matches(['\r', '\n']).to_string(),
                    });
                }
                Ok(hits.len() < max_hits)
            }),
        );
    }
    hits
}
