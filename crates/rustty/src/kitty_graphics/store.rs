//! In-memory Kitty Graphics image/frame/placement store and command evaluator.

use super::*;

/// Manages chunked Kitty Graphics Protocol uploads, decoded images, and active viewport placements
/// (also backing iTerm2 `OSC 1337` inline images).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyGraphicsStore {
    pub images: HashMap<u32, KittyImage>,
    pub placements: Vec<KittyImagePlacement>,
    /// Whether local file (`t=f`), temp-file (`t=t`), and shared-memory (`t=s`) transfers are allowed.
    pub allow_local_transfers: bool,
    next_auto_id: u32,
    next_revision: u64,
    pending_command: Option<KittyGraphicsCommand>,
    pending_base64: String,
}

impl Default for KittyGraphicsStore {
    fn default() -> Self {
        Self::new()
    }
}

impl KittyGraphicsStore {
    pub fn new() -> Self {
        Self {
            images: HashMap::new(),
            placements: Vec::new(),
            allow_local_transfers: true,
            next_auto_id: 1,
            next_revision: 1,
            pending_command: None,
            pending_base64: String::new(),
        }
    }

    pub fn clear(&mut self) {
        self.images.clear();
        self.placements.clear();
        self.pending_command = None;
        self.pending_base64.clear();
    }

    /// Processes a Kitty graphics command on the primary screen and returns an optional response.
    pub fn process(
        &mut self,
        cmd: KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
    ) -> Option<String> {
        self.process_on_screen(cmd, cursor_row, cursor_col, false, 0)
    }

    /// Processes a Kitty graphics command, tagging placements with screen & scrollback anchor.
    pub fn process_on_screen(
        &mut self,
        cmd: KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
        evicted_base: usize,
    ) -> Option<String> {
        self.process_with_metrics(
            cmd,
            cursor_row,
            cursor_col,
            is_alternate_screen,
            evicted_base,
            (8, 16),
        )
        .reply
    }

    /// Processes a Kitty graphics command with cell pixel metrics, returning both the optional
    /// PTY reply and any cursor advance `(cols_span, rows_span)`.
    pub fn process_with_metrics(
        &mut self,
        cmd: KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
        evicted_base: usize,
        cell_px: (usize, usize),
    ) -> GraphicsCommandOutcome {
        // Chunked transfer reassembly (`m=1` ... `m=0`) before base64 decoding.
        if self.pending_command.is_some() || cmd.more_chunks {
            if self.pending_command.is_none() {
                self.pending_base64 = cmd.base64_payload.clone();
                self.pending_command = Some(cmd.clone());
            } else if self.pending_base64.len() < MAX_IMAGE_PAYLOAD_BYTES * 2 {
                self.pending_base64.push_str(&cmd.base64_payload);
            }
            if cmd.more_chunks {
                return GraphicsCommandOutcome::default();
            }
            let Some(base) = self.pending_command.take() else {
                return GraphicsCommandOutcome::default();
            };
            let combined = std::mem::take(&mut self.pending_base64);
            let decoded = base64::decode(combined.as_bytes()).unwrap_or_default();
            return self.execute_complete(
                &base,
                decoded,
                cursor_row,
                cursor_col,
                is_alternate_screen,
                evicted_base,
                cell_px,
            );
        }

        let decoded = if cmd.base64_payload.is_empty() {
            Vec::new()
        } else {
            base64::decode(cmd.base64_payload.as_bytes()).unwrap_or_default()
        };
        self.execute_complete(
            &cmd,
            decoded,
            cursor_row,
            cursor_col,
            is_alternate_screen,
            evicted_base,
            cell_px,
        )
    }

    /// Inserts an already-decoded encoded image (e.g. from iTerm2 `OSC 1337` or Sixel)
    /// and creates an immediate placement at `(cursor_row, cursor_col)`.
    #[allow(clippy::too_many_arguments)]
    pub fn place_inline_image(
        &mut self,
        format: KittyImageFormat,
        data: Vec<u8>,
        pixel_width: usize,
        pixel_height: usize,
        cursor_row: usize,
        cursor_col: usize,
        columns: Option<usize>,
        rows: Option<usize>,
        is_alternate_screen: bool,
        evicted_base: usize,
    ) -> u32 {
        let (pw, ph) = if pixel_width > 0 && pixel_height > 0 {
            (pixel_width, pixel_height)
        } else {
            sniff_image_dimensions(&data).unwrap_or((pixel_width, pixel_height))
        };
        let id = self.alloc_auto_id();
        let rev = self.alloc_revision();
        self.images.insert(
            id,
            KittyImage {
                id,
                image_number: 0,
                format,
                pixel_width: pw,
                pixel_height: ph,
                data: Arc::new(data),
                revision: rev,
                frames: Vec::new(),
                root_gap_ms: 0,
                animation_state: KittyAnimationState::Stopped,
                current_frame: 0,
                loop_limit: 0,
                loops_completed: 0,
                elapsed_ms: 0,
            },
        );
        self.placements.push(KittyImagePlacement {
            image_id: id,
            placement_id: 0,
            row: cursor_row,
            col: cursor_col,
            columns,
            rows,
            z_index: 0,
            src_x: 0,
            src_y: 0,
            src_w: 0,
            src_h: 0,
            cell_x_offset: 0,
            cell_y_offset: 0,
            is_virtual: false,
            is_alternate_screen,
            evicted_base,
        });
        id
    }

    /// Advances all actively playing Kitty animations by `delta_ms` milliseconds.
    /// Returns `true` if any image stepped to a different frame.
    pub fn tick_animations(&mut self, delta_ms: u64) -> bool {
        if delta_ms == 0 {
            return false;
        }
        let mut changed = false;
        let mut next_rev = self.next_revision;
        for img in self.images.values_mut() {
            if img.frames.is_empty() || img.animation_state == KittyAnimationState::Stopped {
                continue;
            }
            let total = img.total_frames();
            let gap = img.frame_gap_ms(img.current_frame).unwrap_or(0);
            img.elapsed_ms = img.elapsed_ms.saturating_add(delta_ms);
            if img.elapsed_ms < gap {
                continue;
            }
            img.elapsed_ms = 0;

            // Step forward (skipping gapless negative-gap frames if any, bounded by `total`).
            let mut next_idx = img.current_frame;
            let mut stepped = false;
            for _ in 0..total {
                if next_idx + 1 < total {
                    next_idx += 1;
                } else {
                    if img.animation_state == KittyAnimationState::Loading {
                        // Loading mode pauses on the final loaded frame without looping.
                        break;
                    }
                    // Running mode: check loop limit (`0` or `1` = infinite, `n > 1` = `n - 1` loops).
                    if img.loop_limit > 1 {
                        img.loops_completed = img.loops_completed.saturating_add(1);
                        if img.loops_completed >= img.loop_limit - 1 {
                            img.animation_state = KittyAnimationState::Stopped;
                            break;
                        }
                    }
                    next_idx = 0;
                }
                if img.frame_gap_ms(next_idx).is_some() {
                    stepped = true;
                    break;
                }
            }
            if stepped && next_idx != img.current_frame {
                img.current_frame = next_idx;
                img.revision = next_rev;
                next_rev = next_rev.wrapping_add(1).max(1);
                changed = true;
            }
        }
        self.next_revision = next_rev;
        changed
    }

    /// Returns the shortest delay in milliseconds until the next active animation frame tick,
    /// or `None` if no animations are currently running.
    pub fn next_animation_delay_ms(&self) -> Option<u64> {
        let mut min_delay: Option<u64> = None;
        for img in self.images.values() {
            if img.frames.is_empty() || img.animation_state == KittyAnimationState::Stopped {
                continue;
            }
            if img.animation_state == KittyAnimationState::Loading
                && img.current_frame + 1 >= img.total_frames()
            {
                continue;
            }
            let gap = img
                .frame_gap_ms(img.current_frame)
                .unwrap_or(DEFAULT_FRAME_GAP_MS);
            let rem = gap.saturating_sub(img.elapsed_ms).max(1);
            min_delay = Some(min_delay.map_or(rem, |m| m.min(rem)));
        }
        min_delay
    }

    fn alloc_auto_id(&mut self) -> u32 {
        loop {
            let id = self.next_auto_id;
            self.next_auto_id = self.next_auto_id.wrapping_add(1).max(1);
            if !self.images.contains_key(&id) {
                return id;
            }
        }
    }

    fn alloc_revision(&mut self) -> u64 {
        let rev = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        rev
    }

    fn resolve_image_id(&self, cmd: &KittyGraphicsCommand) -> Option<u32> {
        if cmd.image_id != 0 {
            return Some(cmd.image_id);
        }
        if cmd.image_number != 0 {
            return self
                .images
                .values()
                .filter(|img| img.image_number == cmd.image_number)
                .max_by_key(|img| img.revision)
                .map(|img| img.id);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_complete(
        &mut self,
        cmd: &KittyGraphicsCommand,
        decoded_payload: Vec<u8>,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
        evicted_base: usize,
        cell_px: (usize, usize),
    ) -> GraphicsCommandOutcome {
        let format_reply = |id: u32, num: u32, p: u32, status: &str| -> String {
            let mut hdr = String::new();
            if id != 0 {
                hdr.push_str(&format!("i={id}"));
            }
            if num != 0 {
                if !hdr.is_empty() {
                    hdr.push(',');
                }
                hdr.push_str(&format!("I={num}"));
            }
            if p != 0 {
                if !hdr.is_empty() {
                    hdr.push(',');
                }
                hdr.push_str(&format!("p={p}"));
            }
            if hdr.is_empty() {
                hdr.push_str("i=1");
            }
            format!("\x1b_G{hdr};{status}\x1b\\")
        };

        match cmd.action {
            'q' => {
                let id = if cmd.image_id != 0 { cmd.image_id } else { 1 };
                GraphicsCommandOutcome {
                    reply: (cmd.quiet == 0)
                        .then(|| format_reply(id, cmd.image_number, cmd.placement_id, "OK")),
                    cursor_advance: None,
                }
            }
            't' | 'T' => {
                let raw_bytes = match self.load_transmission_payload(cmd, decoded_payload) {
                    Ok(bytes) => bytes,
                    Err(err_code) => {
                        let reply = ((cmd.image_id != 0 || cmd.image_number != 0) && cmd.quiet < 2)
                            .then(|| {
                                format_reply(
                                    cmd.image_id,
                                    cmd.image_number,
                                    cmd.placement_id,
                                    err_code,
                                )
                            });
                        return GraphicsCommandOutcome {
                            reply,
                            cursor_advance: None,
                        };
                    }
                };

                let final_bytes = match cmd.compression {
                    None => raw_bytes,
                    Some('z') => match decompress_zlib(&raw_bytes) {
                        Ok(b) => b,
                        Err(err_code) => {
                            let reply = ((cmd.image_id != 0 || cmd.image_number != 0)
                                && cmd.quiet < 2)
                                .then(|| {
                                    format_reply(
                                        cmd.image_id,
                                        cmd.image_number,
                                        cmd.placement_id,
                                        err_code,
                                    )
                                });
                            return GraphicsCommandOutcome {
                                reply,
                                cursor_advance: None,
                            };
                        }
                    },
                    Some(_) => {
                        let reply = ((cmd.image_id != 0 || cmd.image_number != 0) && cmd.quiet < 2)
                            .then(|| {
                                format_reply(
                                    cmd.image_id,
                                    cmd.image_number,
                                    cmd.placement_id,
                                    "EINVAL:unsupported compression",
                                )
                            });
                        return GraphicsCommandOutcome {
                            reply,
                            cursor_advance: None,
                        };
                    }
                };

                let (pw, ph) = if cmd.pixel_width > 0 && cmd.pixel_height > 0 {
                    (cmd.pixel_width, cmd.pixel_height)
                } else if matches!(
                    cmd.format,
                    KittyImageFormat::Png | KittyImageFormat::Encoded
                ) {
                    sniff_image_dimensions(&final_bytes)
                        .unwrap_or((cmd.pixel_width, cmd.pixel_height))
                } else {
                    (cmd.pixel_width, cmd.pixel_height)
                };

                let assigned_id = if cmd.image_id != 0 {
                    cmd.image_id
                } else {
                    self.alloc_auto_id()
                };
                let rev = self.alloc_revision();
                self.images.insert(
                    assigned_id,
                    KittyImage {
                        id: assigned_id,
                        image_number: cmd.image_number,
                        format: cmd.format,
                        pixel_width: pw,
                        pixel_height: ph,
                        data: Arc::new(final_bytes),
                        revision: rev,
                        frames: Vec::new(),
                        root_gap_ms: 0,
                        animation_state: KittyAnimationState::Stopped,
                        current_frame: 0,
                        loop_limit: 0,
                        loops_completed: 0,
                        elapsed_ms: 0,
                    },
                );

                let mut cursor_advance = None;
                if cmd.action == 'T' {
                    self.push_or_replace_placement(KittyImagePlacement {
                        image_id: assigned_id,
                        placement_id: cmd.placement_id,
                        row: cursor_row,
                        col: cursor_col,
                        columns: cmd.columns,
                        rows: cmd.rows,
                        z_index: cmd.z_index,
                        src_x: cmd.src_x,
                        src_y: cmd.src_y,
                        src_w: cmd.src_w,
                        src_h: cmd.src_h,
                        cell_x_offset: cmd.cell_x_offset,
                        cell_y_offset: cmd.cell_y_offset,
                        is_virtual: cmd.is_virtual,
                        is_alternate_screen,
                        evicted_base,
                    });
                    if !cmd.do_not_move_cursor && !cmd.is_virtual {
                        cursor_advance = compute_placement_cell_span(
                            pw,
                            ph,
                            cmd.src_w,
                            cmd.src_h,
                            cmd.columns,
                            cmd.rows,
                            cell_px,
                        );
                    }
                }
                // Per the Kitty Graphics Protocol spec, terminals must not send
                // a response when the client supplied neither `i=` nor `I=`.
                let reply = ((cmd.image_id != 0 || cmd.image_number != 0) && cmd.quiet == 0)
                    .then(|| format_reply(assigned_id, cmd.image_number, cmd.placement_id, "OK"));
                GraphicsCommandOutcome {
                    reply,
                    cursor_advance,
                }
            }
            'p' => {
                let Some(target_id) = self.resolve_image_id(cmd) else {
                    return GraphicsCommandOutcome {
                        reply: (cmd.quiet < 2).then(|| {
                            format_reply(
                                cmd.image_id,
                                cmd.image_number,
                                cmd.placement_id,
                                "ENOENT:image not found",
                            )
                        }),
                        cursor_advance: None,
                    };
                };
                let Some(img) = self.images.get(&target_id) else {
                    return GraphicsCommandOutcome {
                        reply: (cmd.quiet < 2).then(|| {
                            format_reply(
                                target_id,
                                cmd.image_number,
                                cmd.placement_id,
                                "ENOENT:image not found",
                            )
                        }),
                        cursor_advance: None,
                    };
                };
                let (pw, ph) = (img.pixel_width, img.pixel_height);
                self.push_or_replace_placement(KittyImagePlacement {
                    image_id: target_id,
                    placement_id: cmd.placement_id,
                    row: cursor_row,
                    col: cursor_col,
                    columns: cmd.columns,
                    rows: cmd.rows,
                    z_index: cmd.z_index,
                    src_x: cmd.src_x,
                    src_y: cmd.src_y,
                    src_w: cmd.src_w,
                    src_h: cmd.src_h,
                    cell_x_offset: cmd.cell_x_offset,
                    cell_y_offset: cmd.cell_y_offset,
                    is_virtual: cmd.is_virtual,
                    is_alternate_screen,
                    evicted_base,
                });
                let cursor_advance = if !cmd.do_not_move_cursor && !cmd.is_virtual {
                    compute_placement_cell_span(
                        pw,
                        ph,
                        cmd.src_w,
                        cmd.src_h,
                        cmd.columns,
                        cmd.rows,
                        cell_px,
                    )
                } else {
                    None
                };
                let reply = (cmd.quiet == 0)
                    .then(|| format_reply(target_id, cmd.image_number, cmd.placement_id, "OK"));
                GraphicsCommandOutcome {
                    reply,
                    cursor_advance,
                }
            }
            'f' => self.execute_transmit_frame(cmd, decoded_payload),
            'a' => self.execute_animate_control(cmd),
            'c' => self.execute_compose_frame(cmd),
            'd' => {
                self.execute_delete(cmd, cursor_row, cursor_col, is_alternate_screen);
                GraphicsCommandOutcome::default()
            }
            _ => GraphicsCommandOutcome::default(),
        }
    }

    /// `a=f`: Transmit or edit an animation frame on an existing image.
    fn execute_transmit_frame(
        &mut self,
        cmd: &KittyGraphicsCommand,
        decoded_payload: Vec<u8>,
    ) -> GraphicsCommandOutcome {
        let Some(target_id) = self.resolve_image_id(cmd) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={};ENOENT:image not found\x1b\\", cmd.image_id)),
                cursor_advance: None,
            };
        };
        if !self.images.contains_key(&target_id) {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:image not found\x1b\\")),
                cursor_advance: None,
            };
        }

        let raw_bytes = match self.load_transmission_payload(cmd, decoded_payload) {
            Ok(b) => b,
            Err(err) => {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2).then(|| format!("\x1b_Gi={target_id};{err}\x1b\\")),
                    cursor_advance: None,
                };
            }
        };
        let final_bytes = match cmd.compression {
            None => raw_bytes,
            Some('z') => match decompress_zlib(&raw_bytes) {
                Ok(b) => b,
                Err(err) => {
                    return GraphicsCommandOutcome {
                        reply: (cmd.quiet < 2).then(|| format!("\x1b_Gi={target_id};{err}\x1b\\")),
                        cursor_advance: None,
                    };
                }
            },
            Some(_) => {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2).then(|| {
                        format!("\x1b_Gi={target_id};EINVAL:unsupported compression\x1b\\")
                    }),
                    cursor_advance: None,
                };
            }
        };

        let rev = self.alloc_revision();
        let img = self.images.get_mut(&target_id).unwrap();
        let canvas_w = img.pixel_width.max(cmd.pixel_width).min(MAX_ANIMATION_DIM);
        let canvas_h = img
            .pixel_height
            .max(cmd.pixel_height)
            .min(MAX_ANIMATION_DIM);
        if canvas_w == 0 || canvas_h == 0 {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};EINVAL:zero frame dimensions\x1b\\")),
                cursor_advance: None,
            };
        }

        let frame_w = if cmd.pixel_width > 0 {
            cmd.pixel_width.min(MAX_ANIMATION_DIM)
        } else {
            canvas_w
        };
        let frame_h = if cmd.pixel_height > 0 {
            cmd.pixel_height.min(MAX_ANIMATION_DIM)
        } else {
            canvas_h
        };
        let src_rgba = match raw_to_rgba(cmd.format, &final_bytes, frame_w, frame_h) {
            Some(px) => px,
            None => {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2)
                        .then(|| format!("\x1b_Gi={target_id};EINVAL:invalid frame data\x1b\\")),
                    cursor_advance: None,
                };
            }
        };

        // Background color (`Y` holds 32-bit RGBA color on `a=f` per Kitty spec), base frame (`c=`),
        // edit target (`r=`), composition mode (`X=0` alpha blend, `X=1` overwrite).
        let base_frame_num = cmd.columns.unwrap_or(0);
        let edit_frame_num = cmd.rows.unwrap_or(0);
        let overwrite = cmd.cell_x_offset == 1;
        let bg_rgba = cmd.cell_y_offset.to_be_bytes();

        let mut dst_buf = if edit_frame_num > 0 {
            img.frame_rgba_copy(edit_frame_num)
                .map(|(_, _, b)| b)
                .unwrap_or_else(|| filled_rgba(canvas_w, canvas_h, bg_rgba))
        } else if base_frame_num > 0 {
            img.frame_rgba_copy(base_frame_num)
                .map(|(_, _, b)| b)
                .unwrap_or_else(|| filled_rgba(canvas_w, canvas_h, bg_rgba))
        } else {
            filled_rgba(canvas_w, canvas_h, bg_rgba)
        };
        if dst_buf.len() != canvas_w * canvas_h * 4 {
            dst_buf = filled_rgba(canvas_w, canvas_h, bg_rgba);
        }

        composite_rgba_rect(
            &mut dst_buf,
            canvas_w,
            canvas_h,
            &src_rgba,
            frame_w,
            frame_h,
            cmd.src_x as usize,
            cmd.src_y as usize,
            overwrite,
        );

        let frame_num_out: u32;
        if edit_frame_num == 1 {
            img.format = KittyImageFormat::Rgba32;
            img.pixel_width = canvas_w;
            img.pixel_height = canvas_h;
            img.data = Arc::new(dst_buf);
            if cmd.z_index != 0 {
                img.root_gap_ms = cmd.z_index;
            }
            frame_num_out = 1;
        } else if edit_frame_num >= 2 && edit_frame_num - 2 < img.frames.len() {
            let f = &mut img.frames[edit_frame_num - 2];
            f.width = canvas_w;
            f.height = canvas_h;
            f.data = Arc::new(dst_buf);
            if cmd.z_index != 0 {
                f.gap_ms = cmd.z_index;
            }
            frame_num_out = f.frame_number;
        } else {
            if img.frames.len() >= MAX_ANIMATION_FRAMES {
                return GraphicsCommandOutcome {
                    reply: (cmd.quiet < 2).then(|| {
                        format!("\x1b_Gi={target_id};ENOSPC:animation frame limit reached\x1b\\")
                    }),
                    cursor_advance: None,
                };
            }
            frame_num_out = (img.frames.len() + 2) as u32;
            img.frames.push(KittyAnimationFrame {
                frame_number: frame_num_out,
                width: canvas_w,
                height: canvas_h,
                data: Arc::new(dst_buf),
                gap_ms: cmd.z_index,
            });
        }
        img.revision = rev;

        GraphicsCommandOutcome {
            reply: (cmd.quiet == 0)
                .then(|| format!("\x1b_Gi={target_id},r={frame_num_out};OK\x1b\\")),
            cursor_advance: None,
        }
    }

    /// `a=a`: Animation playback control (`s=1|2|3`, `v=loops`, `r=frame,z=gap`, `c=current_frame`).
    fn execute_animate_control(&mut self, cmd: &KittyGraphicsCommand) -> GraphicsCommandOutcome {
        let Some(target_id) = self.resolve_image_id(cmd) else {
            return GraphicsCommandOutcome::default();
        };
        let rev = self.alloc_revision();
        let Some(img) = self.images.get_mut(&target_id) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:image not found\x1b\\")),
                cursor_advance: None,
            };
        };

        // Update frame gap (`r=frame, z=gap_ms`).
        if let Some(frame_num) = cmd.rows
            && cmd.z_index != 0
        {
            if frame_num == 1 {
                img.root_gap_ms = cmd.z_index;
            } else if frame_num >= 2
                && let Some(f) = img.frames.get_mut(frame_num - 2)
            {
                f.gap_ms = cmd.z_index;
            }
        }

        // Loop count (`v=`).
        if cmd.pixel_height > 0 {
            img.loop_limit = cmd.pixel_height as u32;
        }

        // Jump to specific 1-based current frame (`c=`).
        if let Some(cur_1based) = cmd.columns {
            let idx = cur_1based.saturating_sub(1).min(img.frames.len());
            img.current_frame = idx;
            img.elapsed_ms = 0;
            img.revision = rev;
        }

        // Animation state (`s=1` stop, `s=2` loading, `s=3` run).
        match cmd.pixel_width {
            1 => {
                img.animation_state = KittyAnimationState::Stopped;
                img.current_frame = 0;
                img.loops_completed = 0;
                img.elapsed_ms = 0;
                img.revision = rev;
            }
            2 => {
                img.animation_state = KittyAnimationState::Loading;
                img.elapsed_ms = 0;
            }
            3 => {
                img.animation_state = KittyAnimationState::Running;
                img.loops_completed = 0;
                img.elapsed_ms = 0;
            }
            _ => {}
        }

        GraphicsCommandOutcome {
            reply: (cmd.quiet == 0 && (cmd.image_id != 0 || cmd.image_number != 0))
                .then(|| format!("\x1b_Gi={target_id};OK\x1b\\")),
            cursor_advance: None,
        }
    }

    /// `a=c`: Compose a rectangle `(x, y, w, h)` from source frame `r=` onto destination frame `c=`
    /// at `(X, Y)` with alpha-blend (`C=0`) or overwrite (`C=1`).
    fn execute_compose_frame(&mut self, cmd: &KittyGraphicsCommand) -> GraphicsCommandOutcome {
        let Some(target_id) = self.resolve_image_id(cmd) else {
            return GraphicsCommandOutcome::default();
        };
        let src_frame = cmd.rows.unwrap_or(1);
        let dst_frame = cmd.columns.unwrap_or(1);
        let overwrite = cmd.do_not_move_cursor;
        let rev = self.alloc_revision();

        let Some(img) = self.images.get_mut(&target_id) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:image not found\x1b\\")),
                cursor_advance: None,
            };
        };

        let Some((sw, sh, src_rgba)) = img.frame_rgba_copy(src_frame) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:source frame not found\x1b\\")),
                cursor_advance: None,
            };
        };
        let Some((dw, dh, mut dst_rgba)) = img.frame_rgba_copy(dst_frame) else {
            return GraphicsCommandOutcome {
                reply: (cmd.quiet < 2)
                    .then(|| format!("\x1b_Gi={target_id};ENOENT:dest frame not found\x1b\\")),
                cursor_advance: None,
            };
        };

        let sx = (cmd.src_x as usize).min(sw);
        let sy = (cmd.src_y as usize).min(sh);
        let rw = if cmd.src_w > 0 {
            (cmd.src_w as usize).min(sw - sx)
        } else {
            sw - sx
        };
        let rh = if cmd.src_h > 0 {
            (cmd.src_h as usize).min(sh - sy)
        } else {
            sh - sy
        };
        let dx = cmd.cell_x_offset as usize;
        let dy = cmd.cell_y_offset as usize;

        if rw > 0 && rh > 0 {
            let mut crop = Vec::with_capacity(rw * rh * 4);
            for row in sy..(sy + rh) {
                let start = (row * sw + sx) * 4;
                crop.extend_from_slice(&src_rgba[start..start + rw * 4]);
            }
            composite_rgba_rect(&mut dst_rgba, dw, dh, &crop, rw, rh, dx, dy, overwrite);
            if dst_frame <= 1 {
                img.format = KittyImageFormat::Rgba32;
                img.pixel_width = dw;
                img.pixel_height = dh;
                img.data = Arc::new(dst_rgba);
            } else if let Some(f) = img.frames.get_mut(dst_frame - 2) {
                f.data = Arc::new(dst_rgba);
            }
            img.revision = rev;
        }

        GraphicsCommandOutcome {
            reply: (cmd.quiet == 0 && (cmd.image_id != 0 || cmd.image_number != 0))
                .then(|| format!("\x1b_Gi={target_id};OK\x1b\\")),
            cursor_advance: None,
        }
    }

    fn push_or_replace_placement(&mut self, pl: KittyImagePlacement) {
        if pl.placement_id != 0 {
            self.placements
                .retain(|p| !(p.image_id == pl.image_id && p.placement_id == pl.placement_id));
        }
        self.placements.push(pl);
    }

    fn execute_delete(
        &mut self,
        cmd: &KittyGraphicsCommand,
        cursor_row: usize,
        cursor_col: usize,
        is_alternate_screen: bool,
    ) {
        let target = cmd.delete_target.unwrap_or('a');
        let free_data = target.is_ascii_uppercase();
        let kind = target.to_ascii_lowercase();
        let mut removed_ids: Vec<u32> = Vec::new();

        match kind {
            'a' => {
                self.placements.retain(|p| {
                    if p.is_alternate_screen == is_alternate_screen {
                        removed_ids.push(p.image_id);
                        false
                    } else {
                        true
                    }
                });
                if free_data && self.placements.is_empty() {
                    self.images.clear();
                    return;
                }
            }
            'i' => {
                self.placements.retain(|p| {
                    let matches = p.image_id == cmd.image_id
                        && (cmd.placement_id == 0 || p.placement_id == cmd.placement_id);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
                if free_data && cmd.placement_id == 0 {
                    self.images.remove(&cmd.image_id);
                    return;
                }
            }
            'n' => {
                let matching_ids: Vec<u32> = self
                    .images
                    .values()
                    .filter(|img| img.image_number == cmd.image_number)
                    .map(|img| img.id)
                    .collect();
                self.placements.retain(|p| {
                    let matches = matching_ids.contains(&p.image_id)
                        && (cmd.placement_id == 0 || p.placement_id == cmd.placement_id);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'c' => {
                self.placements.retain(|p| {
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && placement_intersects_cell(p, cursor_row, cursor_col);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'p' | 'q' => {
                let target_col = (cmd.src_x as usize).saturating_sub(1);
                let target_row = (cmd.src_y as usize).saturating_sub(1);
                self.placements.retain(|p| {
                    let z_ok = kind != 'q' || p.z_index == cmd.z_index;
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && z_ok
                        && placement_intersects_cell(p, target_row, target_col);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'x' => {
                let target_col = (cmd.src_x as usize).saturating_sub(1);
                self.placements.retain(|p| {
                    let c_span = p.columns.unwrap_or(1).max(1);
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && target_col >= p.col
                        && target_col < p.col.saturating_add(c_span);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'y' => {
                let target_row = (cmd.src_y as usize).saturating_sub(1);
                self.placements.retain(|p| {
                    let r_span = p.rows.unwrap_or(1).max(1);
                    let matches = p.is_alternate_screen == is_alternate_screen
                        && target_row >= p.row
                        && target_row < p.row.saturating_add(r_span);
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'z' => {
                self.placements.retain(|p| {
                    let matches =
                        p.is_alternate_screen == is_alternate_screen && p.z_index == cmd.z_index;
                    if matches {
                        removed_ids.push(p.image_id);
                    }
                    !matches
                });
            }
            'r' => {
                let lo = cmd.src_x;
                let hi = cmd.src_y;
                if lo > 0 && lo <= hi {
                    self.placements.retain(|p| {
                        let matches = p.image_id >= lo && p.image_id <= hi;
                        if matches {
                            removed_ids.push(p.image_id);
                        }
                        !matches
                    });
                    if free_data {
                        self.images.retain(|&id, _| {
                            !(id >= lo && id <= hi)
                                || self.placements.iter().any(|p| p.image_id == id)
                        });
                        return;
                    }
                }
            }
            'f' => {
                if let Some(target_id) = self.resolve_image_id(cmd) {
                    let rev = self.alloc_revision();
                    if let Some(img) = self.images.get_mut(&target_id) {
                        img.frames.clear();
                        img.current_frame = 0;
                        img.animation_state = KittyAnimationState::Stopped;
                        img.loops_completed = 0;
                        img.elapsed_ms = 0;
                        img.revision = rev;
                    }
                }
                return;
            }
            _ => {
                self.placements.clear();
            }
        }

        if free_data {
            for id in removed_ids {
                if !self.placements.iter().any(|p| p.image_id == id) {
                    self.images.remove(&id);
                }
            }
        }
    }

    fn load_transmission_payload(
        &self,
        cmd: &KittyGraphicsCommand,
        decoded_payload: Vec<u8>,
    ) -> Result<Vec<u8>, &'static str> {
        match cmd.transmission {
            KittyTransmissionMedium::Direct => {
                if decoded_payload.len() > MAX_IMAGE_PAYLOAD_BYTES {
                    return Err("EFBIG:payload too large");
                }
                Ok(decoded_payload)
            }
            KittyTransmissionMedium::File => {
                if !self.allow_local_transfers {
                    return Err("EACCES:file transfer disabled");
                }
                let path = parse_safe_path(&decoded_payload)?;
                read_regular_file_bounded(&path, cmd.data_offset, cmd.data_size)
            }
            KittyTransmissionMedium::TempFile => {
                if !self.allow_local_transfers {
                    return Err("EACCES:file transfer disabled");
                }
                let path = parse_safe_path(&decoded_payload)?;
                let is_valid_temp = is_allowed_kitty_temp_file(&path);
                let data = read_regular_file_bounded(&path, cmd.data_offset, cmd.data_size);
                if is_valid_temp {
                    let _ = std::fs::remove_file(&path);
                }
                data
            }
            KittyTransmissionMedium::SharedMemory => {
                if !self.allow_local_transfers {
                    return Err("EACCES:shared memory transfer disabled");
                }
                read_shared_memory_bounded(&decoded_payload, cmd.data_offset, cmd.data_size)
            }
        }
    }
}
