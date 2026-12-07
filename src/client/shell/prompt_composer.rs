use super::*;
use crossterm::event::{KeyEventKind, MouseButton, MouseEvent, MouseEventKind};

const MAX_DRAFT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct PromptTarget {
    pub endpoint_id: ClientEndpointId,
    pub boot_id: String,
    pub pane_id: String,
}

#[derive(Debug, Default)]
pub(super) struct PromptDraft {
    pub editor: super::prompt_editor::PromptEditor,
    pub open: bool,
    pub revision: u64,
    pub pending: bool,
    pub notice: String,
}

impl ClientShellState {
    fn prompt_viewport_supported(&self) -> bool {
        self.endpoints
            .iter()
            .find(|endpoint| endpoint.endpoint_id == self.active_endpoint_id)
            .and_then(|endpoint| endpoint.methods.as_ref())
            .is_some_and(|methods| methods.contains("client.pane_insets.set"))
    }
    pub(super) fn prompt_editor_active(&self) -> bool {
        matches!(self.overlay, Some(ClientShellOverlay::PromptComposer))
            && !self.popup_pending
            && self.popup_input_target().is_none()
    }

    pub(super) fn prompt_visible(&self) -> bool {
        !self.prompt_areas.is_empty()
    }

    pub(super) fn prompt_area(&self, _cols: u16, _rows: u16) -> Rect {
        self.prompt_target
            .as_ref()
            .and_then(|target| {
                self.prompt_areas
                    .iter()
                    .find(|(candidate, _)| candidate == target)
                    .map(|(_, area)| *area)
            })
            .unwrap_or_default()
    }

    pub(super) fn update_prompt_areas(&mut self, cols: u16, rows: u16) {
        if self.prompt_drafts.is_empty() {
            return;
        }
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        let Some(surface) = self.pane_surface.as_ref() else {
            return;
        };
        self.prompt_areas.clear();
        if self.prompt_target.as_ref().is_some_and(|target| {
            !surface
                .panes
                .iter()
                .any(|pane| pane.pane_id == target.pane_id)
        }) {
            if matches!(self.overlay, Some(ClientShellOverlay::PromptComposer)) {
                self.overlay = None;
            }
            self.prompt_terminal_override = false;
        }
        let layout = self.layout(cols, rows);
        // Only reserve space after the server's authoritative viewport has actually shrunk.
        for pane in &surface.panes {
            let target = PromptTarget {
                endpoint_id: self.active_endpoint_id.clone(),
                boot_id: snapshot.boot_id.clone(),
                pane_id: pane.pane_id.clone(),
            };
            if !self
                .prompt_drafts
                .get(&target)
                .is_some_and(|draft| draft.open)
            {
                continue;
            }
            let bottom = pane
                .rect
                .y
                .saturating_add(pane.rect.height)
                .saturating_sub(1);
            let top = pane.inner_rect.y.saturating_add(pane.inner_rect.height);
            let height = bottom.saturating_sub(top).min(8);
            if height < 3 || pane.rect.width < 5 {
                continue;
            }
            self.prompt_areas.push((
                target,
                Rect::new(
                    layout
                        .pane_surface
                        .x
                        .saturating_add(pane.rect.x)
                        .saturating_add(1),
                    layout.pane_surface.y.saturating_add(top),
                    pane.rect.width.saturating_sub(2),
                    height,
                ),
            ));
        }
    }

    pub(crate) fn take_prompt_layout_input(&mut self) -> ClientShellInput {
        let mut outcome = ClientShellInput::default();
        if !self.prompt_insets_dirty
            || self.prompt_insets_in_flight
            || !self.endpoint_is_online(&self.active_endpoint_id)
            || self
                .prompt_insets_retry_at
                .is_some_and(|deadline| deadline > std::time::Instant::now())
        {
            return outcome;
        }
        let Some(snapshot) = self.snapshot.as_deref() else {
            return outcome;
        };
        if !self.prompt_viewport_supported() {
            return outcome;
        }
        let panes = self
            .prompt_drafts
            .iter()
            .filter(|(target, draft)| {
                draft.open
                    && target.endpoint_id == self.active_endpoint_id
                    && target.boot_id == snapshot.boot_id
                    && snapshot
                        .panes
                        .iter()
                        .any(|pane| pane.pane_id == target.pane_id)
            })
            .map(|(target, _)| crate::api::schema::ClientPaneInset {
                pane_id: target.pane_id.clone(),
                bottom_rows: 8,
            })
            .collect();
        if self.push_endpoint_method_with_kind(
            crate::api::schema::Method::ClientPaneInsetsSet(
                crate::api::schema::ClientPaneInsetsSetParams { panes },
            ),
            PendingEndpointKind::PaneInsetsSet,
            &mut outcome,
        ) {
            self.prompt_insets_dirty = false;
            self.prompt_insets_in_flight = true;
            self.prompt_insets_retry_at = None;
        }
        outcome
    }

    pub(super) fn open_prompt_composer(&mut self, outcome: &mut ClientShellInput) {
        if self.popup_pending || self.popup_input_target().is_some() {
            return;
        }
        if !self.prompt_viewport_supported() {
            self.set_endpoint_error("This server needs the pane input-area update first");
            outcome.repaint = true;
            return;
        }
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        let Some(pane_id) = snapshot.focused_pane_id.clone() else {
            return;
        };
        let target = PromptTarget {
            endpoint_id: self.active_endpoint_id.clone(),
            boot_id: snapshot.boot_id.clone(),
            pane_id,
        };
        self.focus_prompt_target(target, outcome);
    }

    fn focus_prompt_target(&mut self, target: PromptTarget, outcome: &mut ClientShellInput) {
        let draft = self.prompt_drafts.entry(target.clone()).or_default();
        if !draft.open {
            draft.open = true;
            self.prompt_insets_dirty = true;
        }
        self.prompt_target = Some(target.clone());
        self.prompt_terminal_override = false;
        self.prompt_local_repaint = true;
        self.overlay = Some(ClientShellOverlay::PromptComposer);
        self.mode = ClientShellMode::Terminal;
        self.selection = None;
        self.copy_mode = None;
        self.chrome_drag = None;
        if self.snapshot.as_deref().is_some_and(|snapshot| {
            snapshot.focused_pane_id.as_deref() != Some(target.pane_id.as_str())
        }) {
            self.push_endpoint_method(
                crate::api::schema::Method::PaneFocus(crate::api::schema::PaneTarget {
                    pane_id: target.pane_id,
                }),
                outcome,
            );
        }
        outcome
            .actions
            .extend(self.take_prompt_layout_input().actions);
        outcome.repaint = true;
    }

    pub(super) fn blur_prompt_composer(&mut self, outcome: &mut ClientShellInput) {
        if matches!(self.overlay, Some(ClientShellOverlay::PromptComposer)) {
            self.overlay = None;
        }
        self.prompt_terminal_override = false;
        self.prompt_local_repaint = false;
        outcome.repaint = true;
    }

    fn return_to_prompt_terminal(&mut self, outcome: &mut ClientShellInput) {
        self.blur_prompt_composer(outcome);
        self.prompt_terminal_override = true;
        if let Some(target) = self.prompt_target.clone() {
            if self.snapshot.as_deref().is_some_and(|snapshot| {
                snapshot.focused_pane_id.as_deref() != Some(target.pane_id.as_str())
            }) {
                self.push_endpoint_method(
                    crate::api::schema::Method::PaneFocus(crate::api::schema::PaneTarget {
                        pane_id: target.pane_id,
                    }),
                    outcome,
                );
            }
        }
    }

    pub(super) fn close_prompt_composer(&mut self, outcome: &mut ClientShellInput) {
        if let Some(draft) = self
            .prompt_target
            .as_ref()
            .and_then(|target| self.prompt_drafts.get_mut(target))
        {
            draft.open = false;
        }
        self.prompt_insets_dirty = true;
        self.return_to_prompt_terminal(outcome);
        outcome
            .actions
            .extend(self.take_prompt_layout_input().actions);
    }

    pub(super) fn reconcile_prompt_focus(&mut self) {
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        let valid = self.prompt_target.as_ref().is_some_and(|target| {
            target.endpoint_id == self.active_endpoint_id
                && target.boot_id == snapshot.boot_id
                && !snapshot.tabs.iter().any(|tab| {
                    Some(&tab.tab_id) == snapshot.focused_tab_id.as_ref()
                        && tab.zoomed
                        && snapshot.focused_pane_id.as_ref() != Some(&target.pane_id)
                })
                && snapshot.panes.iter().any(|pane| {
                    pane.pane_id == target.pane_id
                        && Some(&pane.tab_id) == snapshot.focused_tab_id.as_ref()
                })
        });
        if !valid {
            if matches!(self.overlay, Some(ClientShellOverlay::PromptComposer)) {
                self.overlay = None;
            }
            self.prompt_terminal_override = false;
        } else if self
            .prompt_target
            .as_ref()
            .is_some_and(|target| Some(&target.pane_id) == snapshot.focused_pane_id.as_ref())
        {
            self.prompt_terminal_override = false;
        }
    }

    pub(super) fn insert_prompt_text(&mut self, text: &str) -> bool {
        if !self.prompt_editor_active() {
            return false;
        }
        if let Some(draft) = self
            .prompt_target
            .as_ref()
            .and_then(|target| self.prompt_drafts.get_mut(target))
        {
            if draft.editor.text().len().saturating_add(text.len()) > MAX_DRAFT_BYTES {
                draft.notice = "Prompt exceeds 64 KiB; draft kept locally".into();
            } else if draft.editor.insert(text) {
                draft.revision = draft.revision.saturating_add(1);
                if !draft.pending {
                    draft.notice.clear();
                }
            }
        }
        self.prompt_local_repaint = true;
        true
    }

    pub(super) fn route_prompt_key(
        &mut self,
        key: &crate::input::TerminalKey,
        outcome: &mut ClientShellInput,
    ) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            self.return_to_prompt_terminal(outcome);
            return;
        }
        if key.code == KeyCode::Enter && key.modifiers.is_empty() {
            if key.kind == KeyEventKind::Press {
                self.submit_prompt(outcome);
            }
            return;
        }
        let width = self
            .last_composed_size
            .map(|(cols, rows)| self.prompt_area(cols, rows).width.saturating_sub(2))
            .unwrap_or(80);
        if let Some(draft) = self
            .prompt_target
            .as_ref()
            .and_then(|target| self.prompt_drafts.get_mut(target))
        {
            if draft.editor.handle_key(key, width) {
                draft.revision = draft.revision.saturating_add(1);
            }
        }
        self.prompt_local_repaint = true;
        outcome.repaint = true;
    }

    fn submit_prompt(&mut self, outcome: &mut ClientShellInput) {
        // Wait for the authoritative viewport before an unseen draft can be sent.
        if self
            .prompt_target
            .as_ref()
            .is_none_or(|target| !self.prompt_areas.iter().any(|(shown, _)| shown == target))
        {
            outcome.repaint = true;
            return;
        }
        let Some(target) = self.prompt_target.clone() else {
            return;
        };
        let valid_target = target.endpoint_id == self.active_endpoint_id
            && self.snapshot.as_deref().is_some_and(|snapshot| {
                snapshot.boot_id == target.boot_id
                    && snapshot
                        .panes
                        .iter()
                        .any(|pane| pane.pane_id == target.pane_id)
            });
        if !valid_target {
            if let Some(draft) = self.prompt_drafts.get_mut(&target) {
                draft.notice =
                    "Target changed; draft kept locally. Esc returns to the terminal.".into();
            }
            outcome.repaint = true;
            return;
        }
        let Some(draft) = self.prompt_drafts.get(&target) else {
            return;
        };
        if draft.pending || draft.editor.text().trim().is_empty() {
            return;
        }
        let revision = draft.revision;
        let method = crate::api::schema::Method::AgentPromptSubmit(
            crate::api::schema::AgentPromptSubmitParams {
                pane_id: target.pane_id.clone(),
                text: draft.editor.text().to_owned(),
            },
        );
        let sent = self.push_endpoint_method_with_kind(
            method,
            PendingEndpointKind::PromptSubmit {
                target: target.clone(),
                revision,
            },
            outcome,
        );
        if let Some(draft) = self.prompt_drafts.get_mut(&target) {
            draft.pending = sent;
            draft.notice = if sent {
                "Sending · further edits stay local"
            } else {
                "Unable to submit; draft kept locally"
            }
            .into();
        }
        self.prompt_local_repaint = true;
        outcome.repaint = true;
    }

    pub(super) fn complete_prompt_submission(
        &mut self,
        target: PromptTarget,
        revision: u64,
        result: Result<crate::api::schema::ResponseResult, ClientShellEndpointError>,
    ) {
        if let Some(draft) = self.prompt_drafts.get_mut(&target) {
            draft.pending = false;
            match result {
                Ok(crate::api::schema::ResponseResult::AgentPrompted { .. }) => {
                    if draft.revision == revision {
                        draft.editor.clear();
                    }
                    draft.notice = "Delivered to terminal · agent response appears above".into();
                }
                Ok(_) => {
                    draft.notice =
                        "Unexpected response; check the terminal before retrying. Draft kept."
                            .into()
                }
                Err(error) => {
                    draft.notice = format!(
                        "{} · draft kept; check terminal before retrying",
                        error.message
                    )
                }
            }
        }
        self.prompt_local_repaint = true;
    }

    pub(super) fn interrupt_prompt_submissions(&mut self) {
        for draft in self
            .prompt_drafts
            .values_mut()
            .filter(|draft| draft.pending)
        {
            draft.pending = false;
            draft.notice =
                "Submission interrupted; delivery unknown. Check terminal before retrying.".into();
        }
    }

    pub(super) fn render_prompt_composer(
        &self,
        buffer: &mut Buffer,
        _cols: u16,
        _rows: u16,
    ) -> Option<crate::protocol::CursorState> {
        use ratatui::widgets::{Block, Borders, Widget};
        let mut focused_cursor = None;
        for (target, area) in &self.prompt_areas {
            let area = area.intersection(buffer.area);
            if area.is_empty()
                || self
                    .hits
                    .popup
                    .as_ref()
                    .is_some_and(|popup| !area.intersection(popup.rect).is_empty())
            {
                continue;
            }
            let Some(draft) = self.prompt_drafts.get(target).filter(|draft| draft.open) else {
                continue;
            };
            let focused =
                self.prompt_editor_active() && self.prompt_target.as_ref() == Some(target);
            let palette = &self.config.palette;
            let style = Style::default().fg(palette.text).bg(palette.panel_bg);
            let label = self
                .snapshot
                .as_deref()
                .and_then(|snapshot| {
                    snapshot
                        .panes
                        .iter()
                        .find(|pane| pane.pane_id == target.pane_id)
                })
                .and_then(|pane| pane.label.as_deref())
                .unwrap_or(&target.pane_id);
            let title = format!(
                " local prompt · {label} · {} ",
                if focused { "editing" } else { "pinned" }
            );
            let block = Block::default()
                .borders(Borders::ALL)
                .title(title)
                .style(style)
                .border_style(Style::default().fg(if focused {
                    palette.accent
                } else {
                    palette.overlay0
                }));
            let inner = block.inner(area);
            ratatui::widgets::Clear.render(area, buffer);
            block.render(area, buffer);
            let editor_area = Rect::new(
                inner.x,
                inner.y,
                inner.width,
                inner.height.saturating_sub(2),
            );
            let cursor = draft.editor.render(buffer, editor_area, style);
            if focused {
                focused_cursor = cursor;
            }
            if inner.height >= 2 {
                buffer.set_stringn(
                    inner.x,
                    inner.bottom() - 2,
                    "Enter send · Shift+Enter newline · Esc terminal",
                    usize::from(inner.width),
                    Style::default().fg(palette.overlay0).bg(palette.panel_bg),
                );
                let status = if draft.notice.is_empty() {
                    "Draft stays in this pane"
                } else {
                    &draft.notice
                };
                buffer.set_stringn(
                    inner.x,
                    inner.bottom() - 1,
                    format!("[ Send ] [ Terminal ] [ Close ]  {status}"),
                    usize::from(inner.width),
                    style,
                );
            }
        }
        focused_cursor
    }

    pub(super) fn compose_prompt_fallback(
        &mut self,
        cols: u16,
        rows: u16,
    ) -> crate::client::frame_output::ComposedFrame {
        let cached = self
            .prompt_background
            .as_ref()
            .filter(|frame| frame.width == cols && frame.height == rows)
            .cloned();
        let mut frame = cached.unwrap_or_else(|| self.compose_unavailable(cols, rows));
        frame.graphics.clear();
        if let Some(mut buffer) = frame.to_ratatui_buffer() {
            let editor_cursor = self.render_prompt_composer(&mut buffer, cols, rows);
            let cursor = if self.prompt_editor_active() {
                editor_cursor
            } else {
                frame.cursor.clone()
            };
            frame.replace_from_ratatui_buffer_preserving_effects(&buffer, cursor);
        }
        frame.into()
    }

    pub(super) fn handle_prompt_mouse(
        &mut self,
        mouse: MouseEvent,
        outcome: &mut ClientShellInput,
    ) -> bool {
        if self.pane_mouse_gesture.is_some()
            || self.chrome_drag.is_some()
            || self
                .selection
                .as_ref()
                .is_some_and(crate::selection::Selection::is_in_progress)
            || self
                .word_selection_gesture
                .as_ref()
                .is_some_and(|gesture| !gesture.released)
        {
            return false;
        }
        if self.popup_pending
            || self.popup_input_target().is_some()
            || self
                .overlay
                .as_ref()
                .is_some_and(|overlay| !matches!(overlay, ClientShellOverlay::PromptComposer))
        {
            return false;
        }
        let hit = self
            .prompt_areas
            .iter()
            .find(|(_, area)| contains(*area, (mouse.column, mouse.row)))
            .cloned();
        if let Some((target, area)) = hit {
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                self.focus_prompt_target(target, outcome);
                if mouse.row == area.bottom().saturating_sub(2) {
                    let column = mouse.column.saturating_sub(area.x + 1);
                    if column < 8 {
                        self.submit_prompt(outcome);
                    } else if column < 21 {
                        self.return_to_prompt_terminal(outcome);
                    } else if column < 31 {
                        self.close_prompt_composer(outcome);
                    }
                }
            }
            return true;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            self.blur_prompt_composer(outcome);
        }
        false
    }
}
