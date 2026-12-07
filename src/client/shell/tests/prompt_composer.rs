//! Protect key-release ownership, exact projection pairing, and popup priority while
//! introducing a client-only editor. Existing keyboard conformance tests remain authoritative.
use super::*;
use crate::input::{TerminalKey, TextCommit};
use crossterm::event::KeyEventKind;

fn editor_shell() -> ClientShellState {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.set_endpoint_methods(Some(vec![
        "agent.prompt.submit".into(),
        "client.pane_insets.set".into(),
        "pane.focus".into(),
    ]));
    state.compose(106, 30).unwrap();
    let result = state.handle_input_bytes(b"\x02\r");
    assert!(!result.resize && result.repaint);
    assert!(
        matches!(&result.actions[..], [ClientShellAction::Endpoint { request, .. }] if matches!(request.method, crate::api::schema::Method::ClientPaneInsetsSet(_)))
    );
    assert!(state.prompt_editor_active());
    let size = state.surface_size(106, 30);
    state.set_pane_surface(docked_surface(size.cols, size.rows));
    state.compose(106, 30).unwrap();
    state
}

fn docked_surface(cols: u16, rows: u16) -> PaneSurfaceFrame {
    let mut surface = surface();
    let mut buffer = Buffer::empty(Rect::new(0, 0, cols, rows));
    if cols > 5 && rows > 3 {
        buffer.set_string(1, 1, "LIVE", Style::default());
    }
    surface.frame = FrameData::from_ratatui_buffer(
        &buffer,
        Some(crate::protocol::CursorState {
            x: 1.min(cols.saturating_sub(1)),
            y: 1.min(rows.saturating_sub(1)),
            visible: true,
            shape: 2,
        }),
    );
    surface.panes[0].rect = SurfaceRect {
        x: 0,
        y: 0,
        width: cols,
        height: rows,
    };
    surface.panes[0].inner_rect = SurfaceRect {
        x: 1.min(cols),
        y: 1.min(rows),
        width: cols.saturating_sub(2),
        height: rows
            .saturating_sub(2)
            .saturating_sub(8.min(rows.saturating_sub(5))),
    };
    surface
}

fn text(state: &ClientShellState) -> &str {
    state.prompt_drafts[&state.prompt_target.clone().unwrap()]
        .editor
        .text()
}

fn key(
    state: &mut ClientShellState,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> ClientShellInput {
    state.handle_raw_events(vec![RawInputEvent::Key(
        TerminalKey::new(code, modifiers).with_kind(kind),
    )])
}

fn prompted() -> crate::api::schema::ResponseResult {
    serde_json::from_value(serde_json::json!({
        "type":"agent_prompted", "agent": {
            "terminal_id":"term-1", "workspace_id":"ws_1", "tab_id":"tab_1",
            "pane_id":"pane_1", "focused":true, "agent_status":"idle", "revision":0
        }
    }))
    .unwrap()
}

#[test]
fn prompt_composer_types_and_pastes_locally_without_network_or_resize() {
    let mut state = editor_shell();
    let size = state.surface_size(106, 30);
    let outcome = state.handle_raw_events(vec![
        RawInputEvent::Text(TextCommit::new("中文🙂")),
        RawInputEvent::Paste("\r\nsecond\nthird".into()),
    ]);
    assert!(outcome.requests.is_empty() && outcome.actions.is_empty());
    assert!(!outcome.resize);
    assert_eq!(text(&state), "中文🙂\nsecond\nthird");
    assert_eq!(state.surface_size(106, 30), size);
    assert!(state.compose(106, 30).is_some());
    let outcome = key(
        &mut state,
        KeyCode::Enter,
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert!(outcome.requests.is_empty() && outcome.actions.is_empty());
    assert_eq!(text(&state), "中文🙂\nsecond\nthird\n");
    assert!(!state.ascii_input_source_active);
}

#[test]
fn prompt_composer_enter_submits_once_and_waits_for_confirmation() {
    let mut state = editor_shell();
    state.handle_raw_events(vec![RawInputEvent::Paste("你好\nworld".into())]);
    let target = state.prompt_target.clone().unwrap();
    let outcome = key(
        &mut state,
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    let [ClientShellAction::Endpoint {
        endpoint_id,
        boot_id,
        request,
    }] = &outcome.actions[..]
    else {
        panic!("one complete submission expected")
    };
    assert_eq!(endpoint_id, &ClientEndpointId::Local);
    assert_eq!(boot_id, "boot-1");
    assert!(
        matches!(&request.method, crate::api::schema::Method::AgentPromptSubmit(p) if p.pane_id == "pane_1" && p.text == "你好\nworld")
    );
    let request_id = request.id.clone();
    assert!(state.prompt_drafts[&target].pending);
    assert_eq!(text(&state), "你好\nworld");
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        let repeated = key(&mut state, KeyCode::Enter, KeyModifiers::NONE, kind);
        assert!(repeated.actions.is_empty() && repeated.requests.is_empty());
    }
    state.handle_endpoint_result("boot-1", &request_id, Ok(prompted()));
    assert!(!state.prompt_drafts[&target].pending);
    assert!(text(&state).is_empty());
}

#[test]
fn prompt_composer_escape_keeps_draft_and_restores_terminal_geometry_and_input() {
    let mut state = editor_shell();
    let docked = state.surface_size(106, 30);
    state.handle_input_bytes(b"keep this draft");
    let outcome = key(
        &mut state,
        KeyCode::Esc,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(!outcome.resize && !state.prompt_editor_active());
    assert_eq!(state.surface_size(106, 30), docked);
    assert!(state.prompt_drafts[&state.prompt_target.clone().unwrap()].open);
    let release = key(
        &mut state,
        KeyCode::Esc,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    assert!(release.requests.is_empty());
    state.set_pane_surface(surface());
    let terminal = state.handle_input_bytes(b"y");
    assert!(!terminal.requests.is_empty());
    state.handle_input_bytes(b"\x02\r");
    assert_eq!(text(&state), "keep this draft");
}

#[test]
fn prompt_composer_rejection_disconnect_and_old_server_keep_drafts() {
    let mut state = editor_shell();
    state.handle_input_bytes(b"draft");
    state.set_endpoint_methods(Some(Vec::new()));
    assert!(state.handle_input_bytes(b"\r").actions.is_empty());
    assert_eq!(text(&state), "draft");
    state.set_endpoint_methods(Some(vec![
        "agent.prompt.submit".into(),
        "client.pane_insets.set".into(),
        "pane.focus".into(),
    ]));
    let outcome = state.handle_input_bytes(b"\r");
    assert_eq!(outcome.actions.len(), 1);
    state.mark_endpoint_disconnected(&ClientEndpointId::Local);
    assert!(!state.prompt_drafts[&state.prompt_target.clone().unwrap()].pending);
    assert_eq!(text(&state), "draft");
    let edited = state.handle_input_bytes(b" offline");
    assert!(edited.actions.is_empty() && edited.requests.is_empty());
    assert_eq!(text(&state), "draft offline");
    let frame = state.compose(106, 30).unwrap();
    assert!(frame.cursor.is_some());
}

#[test]
fn prompt_composer_local_repaint_works_without_a_paired_remote_surface() {
    let mut state = editor_shell();
    state.invalidate_pane_surface();
    state.handle_input_bytes(b"visible while offline");
    assert!(state.pane_surface.is_none());
    let frame = state.compose(106, 30).unwrap();
    assert!(frame_rows(&frame)
        .join("\n")
        .contains("visible while offline"));
    assert!(frame.cursor.is_some());
    let mut future = surface();
    future.projection_revision = 2;
    state.set_pane_surface(future);
    state.handle_input_bytes(b"!");
    assert!(state.compose(106, 30).is_some());
}

#[test]
fn prompt_composer_switching_while_disconnected_retains_visible_terminal_output() {
    let mut state = editor_shell();
    state.close_prompt_composer(&mut ClientShellInput::default());
    state.set_pane_surface(surface());
    state.mark_endpoint_disconnected(&ClientEndpointId::Local);
    state.open_prompt_composer(&mut ClientShellInput::default());
    let opened = state.compose(106, 30).unwrap();
    assert!(frame_rows(&opened).join("\n").contains("LIVE"));
    state.close_prompt_composer(&mut ClientShellInput::default());
    let closed = state.compose(106, 30).unwrap();
    assert!(frame_rows(&closed).join("\n").contains("LIVE"));
    assert!(state.hits.panes.is_empty());
}

#[test]
fn prompt_composer_edits_during_delivery_are_not_dropped_or_cleared_by_ack() {
    let mut state = editor_shell();
    state.handle_input_bytes(b"first");
    let outcome = state.handle_input_bytes(b"\r");
    let [ClientShellAction::Endpoint { request, .. }] = &outcome.actions[..] else {
        panic!("submission")
    };
    let id = request.id.clone();
    state.handle_input_bytes(b"\x15");
    state.handle_raw_events(vec![RawInputEvent::Paste("下一条\n草稿".into())]);
    assert_eq!(text(&state), "下一条\n草稿");
    state.handle_endpoint_result("boot-1", &id, Ok(prompted()));
    assert_eq!(text(&state), "下一条\n草稿");
}

#[test]
fn prompt_composer_geometry_never_overlaps_remote_output() {
    for cols in [1, 20, 80, 106] {
        for rows in [1, 4, 8, 20, 40] {
            let mut state = editor_shell();
            let size = state.surface_size(cols, rows);
            state.prompt_local_repaint = false;
            state.set_pane_surface(docked_surface(size.cols, size.rows));
            state.compose(cols, rows).unwrap();
            let layout = state.layout(cols, rows);
            for (_, area) in &state.prompt_areas {
                let pane = &state.pane_surface.as_ref().unwrap().panes[0];
                assert!(
                    area.y >= layout.pane_surface.y + pane.inner_rect.y + pane.inner_rect.height
                );
                assert!(area.bottom() <= rows);
            }
        }
    }
}

#[test]
fn prompt_composer_popup_still_owns_committed_text() {
    let mut state = editor_shell();
    state.popup_terminal_id = Some("popup-1".into());
    let outcome = state.handle_raw_events(vec![RawInputEvent::Paste("popup text".into())]);
    assert!(
        matches!(&outcome.requests[..], [ClientMessage::ClientShellPopupInput { terminal_id, .. }] if terminal_id == "popup-1")
    );
    assert!(text(&state).is_empty());
}

#[test]
fn prompt_composer_ack_cannot_clear_a_new_revision_or_another_boot() {
    let mut state = editor_shell();
    state.handle_input_bytes(b"first");
    let target = state.prompt_target.clone().unwrap();
    let old_revision = state.prompt_drafts[&target].revision;
    state.handle_input_bytes(b" second");
    state.complete_prompt_submission(target.clone(), old_revision, Ok(prompted()));
    assert_eq!(text(&state), "first second");
    let mut next = snapshot();
    next.boot_id = "boot-2".into();
    state.set_snapshot(Box::new(next));
    assert!(!state.prompt_editor_active());
    assert_eq!(state.prompt_drafts[&target].editor.text(), "first second");
    state.open_prompt_composer(&mut ClientShellInput::default());
    assert!(text(&state).is_empty());
}

#[test]
fn prompt_composer_held_terminal_key_stops_repeating_but_releases_original_target() {
    let mut state = editor_shell();
    state.close_prompt_composer(&mut ClientShellInput::default());
    state.set_pane_surface(surface());
    let press = key(
        &mut state,
        KeyCode::Left,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(!press.requests.is_empty());
    state.open_prompt_composer(&mut ClientShellInput::default());
    let repeat = key(
        &mut state,
        KeyCode::Left,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert!(repeat.requests.is_empty());
    let release = key(
        &mut state,
        KeyCode::Left,
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    assert!(
        matches!(&release.requests[..], [ClientMessage::ClientShellPaneInput { pane_id, .. }] if pane_id == "pane_1")
    );
}

#[test]
#[ignore = "manual fixed-geometry client input scaling profile"]
fn prompt_composer_render_scale_profile() {
    for count in [1, 15] {
        let mut state = editor_shell();
        let mut projection = snapshot();
        for number in 1..count {
            let mut pane = projection.panes[0].clone();
            pane.pane_id = format!("pane_{number_plus}", number_plus = number + 1);
            projection.panes.push(pane);
        }
        state.set_snapshot(Box::new(projection));
        let size = state.surface_size(106, 30);
        let mut populated = surface();
        let mut buffer = Buffer::empty(Rect::new(0, 0, size.cols, size.rows));
        populated.panes.clear();
        for index in 0..count {
            let mut pane = surface().panes.remove(0);
            pane.pane_id = format!("pane_{}", index + 1);
            let columns = if count == 1 { 1 } else { 5 };
            let rows = if count == 1 { 1 } else { 3 };
            let width = size.cols / columns;
            let height = size.rows / rows;
            let rect = SurfaceRect {
                x: (index as u16 % columns) * width,
                y: (index as u16 / columns) * height,
                width,
                height,
            };
            pane.rect = rect;
            pane.inner_rect = SurfaceRect {
                x: rect.x.saturating_add(1),
                y: rect.y.saturating_add(1),
                width: rect.width.saturating_sub(2),
                height: rect.height.saturating_sub(2).saturating_sub(if index == 0 {
                    8.min(rect.height.saturating_sub(5))
                } else {
                    0
                }),
            };
            buffer.set_stringn(
                pane.rect.x,
                pane.rect.y,
                format!("agent {index}: ready"),
                usize::from(width),
                Style::default(),
            );
            populated.panes.push(pane);
        }
        populated.frame = FrameData::from_ratatui_buffer(&buffer, None);
        state.set_pane_surface(populated);
        state.compose(106, 30).unwrap();
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            state.handle_input_bytes(b"a");
            state.compose(106, 30).unwrap();
            state.handle_input_bytes(b"\x7f");
            state.compose(106, 30).unwrap();
        }
        eprintln!(
            "local prompt {count} panes: {:?} / 2000 redraws",
            started.elapsed()
        );
    }
}

fn two_panes(state: &mut ClientShellState, right_open: bool) {
    let mut projection = snapshot();
    let mut right = projection.panes[0].clone();
    right.pane_id = "pane_2".into();
    right.focused = false;
    projection.panes.push(right);
    state.set_snapshot(Box::new(projection));
    let size = state.surface_size(106, 30);
    let mut frame = docked_surface(size.cols, size.rows);
    let width = size.cols / 2;
    frame.panes[0].rect.width = width;
    frame.panes[0].inner_rect.width = width.saturating_sub(2);
    let mut right = frame.panes[0].clone();
    right.pane_id = "pane_2".into();
    right.focused = false;
    right.rect.x = width;
    right.rect.width = size.cols - width;
    right.inner_rect.x = width + 1;
    right.inner_rect.width = right.rect.width.saturating_sub(2);
    if !right_open {
        right.inner_rect.height = size.rows.saturating_sub(2);
    }
    frame.panes.push(right);
    state.set_pane_surface(frame);
    state.prompt_local_repaint = false;
    state.compose(106, 30).unwrap();
}

fn click(state: &mut ClientShellState, col: u16, row: u16) -> ClientShellInput {
    state.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    })])
}

#[test]
fn prompt_composer_clicking_other_pane_keeps_editor_and_forwards_focus() {
    let mut state = editor_shell();
    state.handle_input_bytes(b"left draft");
    let target = state.prompt_target.clone().unwrap();
    two_panes(&mut state, false);
    let right = state
        .hits
        .panes
        .iter()
        .find(|hit| hit.pane_id == "pane_2")
        .unwrap()
        .inner_rect;
    let result = click(&mut state, right.x + 2, right.y + 2);
    assert!(!state.prompt_editor_active());
    assert!(state.prompt_drafts[&target].open);
    assert_eq!(state.prompt_drafts[&target].editor.text(), "left draft");
    assert!(!result.resize);
    assert!(result.actions.iter().any(|action| matches!(action,ClientShellAction::Endpoint{request,..} if matches!(&request.method,crate::api::schema::Method::PaneFocus(p) if p.pane_id=="pane_2"))));
    let frame = state.compose(106, 30).unwrap();
    assert!(frame_rows(&frame).join("\n").contains("left draft"));
}

#[test]
fn prompt_composer_drafts_and_open_state_survive_tab_switches() {
    let mut state = editor_shell();
    state.handle_input_bytes(b"first tab");
    let first = state.prompt_target.clone().unwrap();
    let mut projection = snapshot();
    let mut tab = projection.tabs[0].clone();
    tab.tab_id = "tab_2".into();
    tab.number = 2;
    tab.focused = true;
    projection.tabs[0].focused = false;
    projection.tabs.push(tab);
    let mut pane = projection.panes[0].clone();
    pane.pane_id = "pane_2".into();
    pane.tab_id = "tab_2".into();
    projection.panes.push(pane);
    projection.focused_tab_id = Some("tab_2".into());
    projection.focused_pane_id = Some("pane_2".into());
    state.set_snapshot(Box::new(projection));
    assert!(!state.prompt_editor_active());
    state.open_prompt_composer(&mut ClientShellInput::default());
    state.handle_input_bytes(b"second tab");
    let second = state.prompt_target.clone().unwrap();
    state.set_snapshot(Box::new(snapshot()));
    state.open_prompt_composer(&mut ClientShellInput::default());
    assert_eq!(text(&state), "first tab");
    assert!(state.prompt_drafts[&first].open);
    assert!(state.prompt_drafts[&second].open);
    assert_eq!(state.prompt_drafts[&second].editor.text(), "second tab");
}

#[test]
fn prompt_composer_two_editors_keep_targets_and_escape_routes_to_clicked_pane() {
    let mut state = editor_shell();
    state.handle_input_bytes(b"one");
    let first = state.prompt_target.clone().unwrap();
    two_panes(&mut state, false);
    let mut projection = state.snapshot.as_deref().unwrap().clone();
    projection.focused_pane_id = Some("pane_2".into());
    state.set_snapshot(Box::new(projection));
    state.open_prompt_composer(&mut ClientShellInput::default());
    state.handle_input_bytes(b"two");
    let second = state.prompt_target.clone().unwrap();
    two_panes(&mut state, true);
    assert_eq!(state.prompt_areas.len(), 2);
    let area = state
        .prompt_areas
        .iter()
        .find(|(target, _)| target == &first)
        .unwrap()
        .1;
    click(&mut state, area.x + 1, area.y + 1);
    key(
        &mut state,
        KeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    let area = state
        .prompt_areas
        .iter()
        .find(|(target, _)| target == &second)
        .unwrap()
        .1;
    click(&mut state, area.x + 1, area.y + 1);
    key(
        &mut state,
        KeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(state.prompt_drafts[&second].editor.text(), "two");
    let area = state
        .prompt_areas
        .iter()
        .find(|(target, _)| target == &first)
        .unwrap()
        .1;
    click(&mut state, area.x + 1, area.y + 1);
    key(
        &mut state,
        KeyCode::Esc,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    let direct = state.handle_input_bytes(b"z");
    assert!(
        matches!(&direct.requests[..],[ClientMessage::ClientShellPaneInput {pane_id,..}] if pane_id=="pane_1")
    );
    assert!(state.prompt_drafts[&first].open && state.prompt_drafts[&second].open);
    state.close_prompt_composer(&mut ClientShellInput::default());
    assert!(!state.prompt_drafts[&first].open && state.prompt_drafts[&second].open);
}

#[test]
fn prompt_composer_zoom_hides_editor_focus_without_discarding_draft() {
    let mut state = editor_shell();
    state.handle_input_bytes(b"kept");
    let target = state.prompt_target.clone().unwrap();
    two_panes(&mut state, false);
    let mut projection = state.snapshot.as_deref().unwrap().clone();
    projection.tabs[0].zoomed = true;
    projection.focused_pane_id = Some("pane_2".into());
    state.set_snapshot(Box::new(projection));
    assert!(!state.prompt_editor_active());
    assert!(state.prompt_drafts[&target].open);
    assert_eq!(state.prompt_drafts[&target].editor.text(), "kept");
}

#[test]
fn prompt_composer_keeps_terminal_mouse_release_owner_across_editor_region() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let mut state = editor_shell();
    two_panes(&mut state, false);
    state.pane_surface.as_mut().unwrap().panes[0].mouse_reporting = true;
    state.compose(106, 30).unwrap();
    let inner = state.hits.panes[0].inner_rect;
    let down = click(&mut state, inner.x + 1, inner.y + 1);
    assert!(!down.requests.is_empty());
    assert!(state.pane_mouse_gesture.is_some());
    let area = state.prompt_areas[0].1;
    for kind in [
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let outcome = state.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
            kind,
            column: area.x + 1,
            row: area.y + 1,
            modifiers: KeyModifiers::NONE,
        })]);
        assert!(outcome.requests.iter().any(|request|matches!(request,ClientMessage::ClientShellPaneInput {pane_id,..} if pane_id=="pane_1")));
    }
    assert!(state.pane_mouse_gesture.is_none());
}

#[test]
fn prompt_composer_cancelled_viewport_declaration_is_replayed() {
    let mut state = editor_shell();
    let id = state
        .pending_requests
        .iter()
        .find(|(_, request)| matches!(request.kind, PendingEndpointKind::PaneInsetsSet))
        .unwrap()
        .0
        .clone();
    state.handle_endpoint_result(
        "boot-1",
        &id,
        Err(ClientShellEndpointError {
            code: Some("endpoint_cancelled".into()),
            message: "activation changed".into(),
        }),
    );
    assert!(state.prompt_insets_dirty && !state.prompt_insets_in_flight);
    state.prompt_insets_retry_at = None;
    let outcome = state.take_prompt_layout_input();
    assert!(
        matches!(&outcome.actions[..],[ClientShellAction::Endpoint {request,..}] if matches!(&request.method,crate::api::schema::Method::ClientPaneInsetsSet(p) if p.panes.len()==1))
    );
}
