//! One wrapping rule for editing, cursor placement and drawing. Keep borrowed
//! slices of the draft until the final visible rows need display sanitization.
use std::collections::VecDeque;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::InputState;

pub(crate) struct Viewport<'a> {
    pub rows: VecDeque<&'a str>,
    pub cursor: (usize, usize),
}

#[derive(Clone, Copy)]
struct Row<'a> {
    text: &'a str,
    start: usize,
    end: usize,
    wraps: bool,
}

fn cells(cluster: &str) -> usize {
    match cluster {
        "\t" => 4,
        _ if cluster.starts_with(char::is_control) => 1,
        _ => cluster.width(),
    }
}

fn display_width(text: &str) -> usize {
    text.graphemes(true).map(cells).sum()
}

impl Row<'_> {
    fn column(self, cursor: usize) -> Option<usize> {
        // At a soft wrap the insertion point is the start of the next row.
        if cursor < self.start || cursor > self.end || (self.wraps && cursor == self.end) {
            return None;
        }
        Some(display_width(&self.text[..cursor - self.start]))
    }

    fn position(self, column: usize) -> usize {
        let mut used = 0;
        for (offset, cluster) in self.text.grapheme_indices(true) {
            used += cells(cluster);
            if used > column || (self.wraps && offset + cluster.len() == self.text.len()) {
                return self.start + offset;
            }
        }
        self.end
    }
}

fn rows(text: &str, width: usize) -> impl Iterator<Item = Row<'_>> {
    let width = width.max(1);
    let mut offset = 0;
    text.split('\n').flat_map(move |line| {
        let mut start = offset;
        offset += line.len() + 1;
        let mut remaining = Some(line);
        // Long single-line pastes are common. Printable ASCII can be sliced
        // directly at cell offsets, including the final partial row.
        let ascii = line.is_ascii() && !line.as_bytes().iter().any(u8::is_ascii_control);
        std::iter::from_fn(move || {
            let line = remaining.take()?;
            let len = if ascii {
                width.min(line.len())
            } else {
                let mut used = 0;
                line.grapheme_indices(true)
                    .find_map(|(i, cluster)| {
                        used += cells(cluster);
                        (i > 0 && used > width).then_some(i)
                    })
                    .unwrap_or(line.len())
            };
            let (text, rest) = line.split_at(len);
            let wraps = !rest.is_empty();
            remaining = wraps.then_some(rest);
            let row = Row {
                text,
                start,
                end: start + len,
                wraps,
            };
            start += len;
            Some(row)
        })
    })
}

impl InputState {
    pub fn visual_line_count(&self, width: usize) -> usize {
        rows(&self.buffer, width).count()
    }

    pub(crate) fn height_up_to(&self, width: usize, limit: usize) -> usize {
        rows(&self.buffer, width).take(limit).count()
    }

    pub fn visual_cursor_position(&self, width: usize) -> (usize, usize) {
        rows(&self.buffer, width)
            .enumerate()
            .find_map(|(i, row)| row.column(self.cursor_byte).map(|col| (i, col)))
            .unwrap_or_default()
    }

    pub fn visible_visual_cursor_position(&self, width: usize, max_rows: usize) -> (usize, usize) {
        self.viewport(width, max_rows).cursor
    }

    pub(crate) fn viewport(&self, width: usize, max_rows: usize) -> Viewport<'_> {
        let limit = max_rows.max(1);
        let mut visible = VecDeque::new();
        // Earlier hard lines cannot contribute to a window of this size.
        let start = self.buffer[..self.cursor_byte]
            .rmatch_indices('\n')
            .nth(limit - 1)
            .map_or(0, |(i, _)| i + 1);
        let cursor = self.cursor_byte - start;
        let mut caret = None;
        for row in rows(&self.buffer[start..], width) {
            if visible.len() == limit {
                if let Some((ref mut y, _)) = caret {
                    if *y <= limit / 2 {
                        break;
                    }
                    *y -= 1;
                }
                visible.pop_front();
            }
            if let Some(col) = row.column(cursor) {
                caret = Some((visible.len(), col));
            }
            visible.push_back(row.text);
        }
        Viewport {
            rows: visible,
            cursor: caret.unwrap_or_default(),
        }
    }

    pub fn move_cursor_vertical(&mut self, delta: isize, width: usize) -> bool {
        if delta == 0 {
            return false;
        }
        let mut lines = rows(&self.buffer, width);
        let mut previous = VecDeque::new();
        // The public cursor is a character index. Map it once, then navigate
        // in bytes, measuring the desired column in display cells.
        let cursor = super::char_to_byte_index(&self.buffer, self.cursor);
        while let Some(row) = lines.next() {
            if let Some(col) = row.column(cursor) {
                let target = if delta < 0 {
                    previous
                        .len()
                        .checked_sub(delta.unsigned_abs())
                        .map(|i| previous[i])
                } else {
                    lines.nth(delta as usize - 1)
                };
                let Some(target) = target else {
                    return false;
                };
                let preferred = *self.preferred_column.get_or_insert(col);
                self.cursor_byte = target.position(preferred);
                self.cursor = self.buffer[..self.cursor_byte].chars().count();
                return true;
            }
            if delta < 0 {
                if previous.len() == delta.unsigned_abs() {
                    previous.pop_front();
                }
                previous.push_back(row);
            }
        }
        false
    }
}
