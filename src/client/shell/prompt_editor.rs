use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::text_editor::TextEditor;

/// Client-owned text. Ordinary rename/search fields retain their single-line policy.
#[derive(Debug)]
pub(super) struct PromptEditor {
    buffer: TextEditor,
    preferred_column: Option<usize>,
}

impl Default for PromptEditor {
    fn default() -> Self {
        Self {
            buffer: TextEditor::multiline(64 * 1024),
            preferred_column: None,
        }
    }
}

#[derive(Debug)]
struct Row {
    start: usize,
    end: usize,
}

impl PromptEditor {
    pub(super) fn text(&self) -> &str {
        self.buffer.as_str()
    }
    pub(super) fn clear(&mut self) {
        self.buffer.clear();
        self.preferred_column = None;
    }
    pub(super) fn insert(&mut self, text: &str) -> bool {
        self.preferred_column = None;
        self.buffer.insert(text)
    }

    fn rows(&self, width: u16) -> Vec<Row> {
        let width = usize::from(width.max(1));
        let mut rows = Vec::new();
        let mut start = 0;
        let mut cells = 0;
        for (index, grapheme) in self.text().grapheme_indices(true) {
            if grapheme == "\n" {
                rows.push(Row { start, end: index });
                start = index + 1;
                cells = 0;
            } else {
                let size = grapheme.width();
                if cells + size > width && index > start {
                    rows.push(Row { start, end: index });
                    start = index;
                    cells = 0;
                }
                cells += size;
            }
        }
        rows.push(Row {
            start,
            end: self.text().len(),
        });
        rows
    }

    fn cursor_row(&self, rows: &[Row]) -> usize {
        rows.iter()
            .rposition(|row| row.start <= self.buffer.cursor_byte())
            .unwrap_or(0)
    }

    fn column_byte(&self, row: &Row, column: usize) -> usize {
        let mut cells = 0;
        for (index, grapheme) in self.text()[row.start..row.end].grapheme_indices(true) {
            if cells + grapheme.width() > column {
                return row.start + index;
            }
            cells += grapheme.width();
        }
        row.end
    }

    pub(super) fn handle_key(&mut self, key: &crate::input::TerminalKey, width: u16) -> bool {
        if key.modifiers.is_empty()
            && matches!(
                key.code,
                KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End
            )
        {
            let rows = self.rows(width);
            let current = self.cursor_row(&rows);
            let column = self.preferred_column.unwrap_or_else(|| {
                self.text()[rows[current].start..self.buffer.cursor_byte()].width()
            });
            let target = match key.code {
                KeyCode::Up => self.column_byte(&rows[current.saturating_sub(1)], column),
                KeyCode::Down => self.column_byte(&rows[(current + 1).min(rows.len() - 1)], column),
                KeyCode::Home => rows[current].start,
                _ => rows[current].end,
            };
            self.preferred_column =
                matches!(key.code, KeyCode::Up | KeyCode::Down).then_some(column);
            self.buffer.set_cursor_byte(target);
            return false;
        }
        if key.code == KeyCode::Enter
            && matches!(key.modifiers, KeyModifiers::SHIFT | KeyModifiers::ALT)
        {
            return self.insert("\n");
        }
        self.preferred_column = None;
        self.buffer.handle_key(key).unwrap_or(false)
    }

    pub(super) fn render(
        &self,
        buffer: &mut Buffer,
        area: Rect,
        style: Style,
    ) -> Option<crate::protocol::CursorState> {
        if area.is_empty() {
            return None;
        }
        let rows = self.rows(area.width);
        let current = self.cursor_row(&rows);
        let first = current.saturating_sub(usize::from(area.height).saturating_sub(1));
        for (offset, row) in rows
            .iter()
            .skip(first)
            .take(usize::from(area.height))
            .enumerate()
        {
            buffer.set_stringn(
                area.x,
                area.y + offset as u16,
                &self.text()[row.start..row.end],
                usize::from(area.width),
                style,
            );
        }
        let column = self.text()[rows[current].start..self.buffer.cursor_byte()].width();
        Some(crate::protocol::CursorState {
            x: area.x + (column as u16).min(area.width - 1),
            y: area.y + (current - first) as u16,
            visible: true,
            shape: 5,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiline_preserves_lines_and_grapheme_editing() {
        let mut editor = PromptEditor::default();
        editor.insert("你好🙂\r\nsecond");
        assert_eq!(editor.text(), "你好🙂\nsecond");
        editor.handle_key(
            &crate::input::TerminalKey::new(KeyCode::Home, KeyModifiers::NONE),
            80,
        );
        editor.handle_key(
            &crate::input::TerminalKey::new(KeyCode::Backspace, KeyModifiers::NONE),
            80,
        );
        assert_eq!(editor.text(), "你好🙂second");
    }
    #[test]
    fn multiline_soft_wrap_and_vertical_motion_use_terminal_cells() {
        let mut editor = PromptEditor::default();
        editor.insert("中文ab\n12345");
        editor.handle_key(
            &crate::input::TerminalKey::new(KeyCode::Up, KeyModifiers::NONE),
            5,
        );
        let mut buffer = Buffer::empty(Rect::new(0, 0, 5, 3));
        let cursor = editor
            .render(&mut buffer, Rect::new(0, 0, 5, 3), Style::default())
            .unwrap();
        assert!(cursor.x < 5 && cursor.y < 3);
        assert_eq!(editor.text(), "中文ab\n12345");
    }
}
