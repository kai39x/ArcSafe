use crate::locale::forms;
use eframe::egui::{self, Color32, Galley, Id, Key, Modifiers, Pos2, Rect, Response, TextEdit, Ui};
use egui::{
    text::{CCursor, CCursorRange, LayoutJob},
    text_edit::TextEditState,
};
use unicode_bidi::{BidiClass, BidiInfo, bidi_class};

pub fn field(ui: &mut Ui, value: &mut String, hint: impl Into<egui::WidgetText>) -> Response {
    let id = ui.next_auto_id();
    let line = Line::new(value);
    let incoming_arabic = ui.memory(|memory| memory.has_focus(id))
        && ui.input(|input| {
            input.events.iter().any(|event| match event {
                    egui::Event::Text(text)
                    | egui::Event::Paste(text)
                    | egui::Event::Ime(
                        egui::ImeEvent::Preedit(text) | egui::ImeEvent::Commit(text),
                    ) => Line::has_arabic(text),
                    _ => false,
                })
        });
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, _| {
        let job = LayoutJob::simple_singleline(
            text.as_str().to_owned(),
            font.clone(),
            Color32::TRANSPARENT,
        );
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    };

    // Keep egui's actual text buffer and edit history in logical Unicode order.
    let edit = TextEdit::singleline(value)
        .id(id)
        .desired_width(f32::INFINITY)
        .hint_text(hint);
    if line.is_none() && !incoming_arabic {
        let response = edit.show(ui).response;
        if response.changed() && Line::has_arabic(value) {
            ui.ctx().request_repaint();
        }
        return response;
    }

    let color = ui.visuals().widgets.inactive.text_color();
    let highlight = ui.visuals().selection.bg_fill;
    let caret = ui.visuals().text_cursor.stroke;
    let previous = TextEditState::load(ui.ctx(), id).and_then(|state| state.cursor.char_range());
    if let (Some(line), Some(previous)) = (&line, previous) {
        navigate(ui, id, line, previous);
    }
    let mut output = ui
        .scope(|ui| {
            let visuals = ui.visuals_mut();
            visuals.selection.bg_fill = Color32::TRANSPARENT;
            visuals.text_cursor.stroke.color = Color32::TRANSPARENT;
            visuals.text_cursor.preview = false;
            visuals.text_cursor.blink = false;
            edit.layouter(&mut layouter).show(ui)
        })
        .inner;

    let updated = if output.response.changed() {
        Line::new(value)
    } else {
        line
    };
    let visual = updated
        .as_ref()
        .map_or_else(|| value.clone(), |line| line.text.clone());
    let galley = ui.painter().layout_no_wrap(visual, font, color);
    let rect = output.text_clip_rect;
    let offset_id = id.with("bidi_scroll");
    let max_offset = (galley.rect.width() - rect.width()).max(0.0);
    let mut offset = ui
        .data(|data| data.get_temp::<f32>(offset_id))
        .unwrap_or(0.0)
        .min(max_offset);
    let right_align = updated.as_ref().is_some_and(|line| line.rtl);
    let padding = if right_align {
        (rect.width() - galley.rect.width()).max(0.0)
    } else {
        0.0
    };
    let origin_x = rect.left() + padding;
    let mut selection = output.cursor_range;
    if let Some(line) = &updated
        && let Some(pointer) = output.response.interact_pointer_pos()
        && let Some(cursor) = line.at_x(&galley, pointer.x - origin_x + offset)
    {
        let (pressed, shift) =
            ui.input(|input| (input.pointer.primary_pressed(), input.modifiers.shift));
        let range = if output.response.triple_clicked() {
            Some(CCursorRange::two(
                CCursor::new(0),
                CCursor::new(line.order.len()),
            ))
        } else if output.response.double_clicked() {
            Some(word_at(value, cursor))
        } else if output.response.dragged() || (pressed && shift) {
            Some(CCursorRange::two(
                previous.map_or(cursor, |range| range.secondary),
                cursor,
            ))
        } else if pressed {
            Some(CCursorRange::one(cursor))
        } else {
            None
        };
        if let Some(range) = range {
            selection = Some(range);
            output.state.cursor.set_char_range(selection);
            output.state.store(ui.ctx(), id);
        }
    }

    let caret_at = selection.map(|range| {
        let col = updated
            .as_ref()
            .map_or(range.primary.index, |line| line.column(range.primary));
        column_x(&galley, col)
    });
    if let Some(x) = caret_at {
        offset = offset.max(x - rect.width()).min(x).clamp(0.0, max_offset);
    }
    ui.data_mut(|data| data.insert_temp(offset_id, offset));

    let pos = Pos2::new(
        origin_x - offset,
        rect.center().y - galley.rect.height() / 2.0,
    );
    let painter = ui.painter_at(rect.expand(1.0));
    if let Some(range) = selection {
        let indices = range.as_sorted_char_range();
        for visual in 0..value.chars().count() {
            let logical = updated.as_ref().map_or(visual, |line| line.order[visual]);
            if indices.contains(&logical) {
                let left = pos.x + column_x(&galley, visual);
                let right = pos.x + column_x(&galley, visual + 1);
                painter.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(left, rect.top()),
                        Pos2::new(right, rect.bottom()),
                    ),
                    0.0,
                    highlight,
                );
            }
        }
    }
    painter.galley(pos, galley, color);
    if let Some(x) = caret_at
        && output.response.has_focus()
    {
        let x = pos.x + x;
        let top = Pos2::new(x, rect.top());
        let bottom = Pos2::new(x, rect.bottom());
        if ui.input(|input| input.focused) {
            painter.line_segment([top, bottom], caret);
        }
        let to_global = ui
            .ctx()
            .layer_transform_to_global(ui.layer_id())
            .unwrap_or_default();
        ui.ctx().output_mut(|out| {
            if let Some(ime) = &mut out.ime {
                ime.cursor_rect = to_global * Rect::from_min_max(top, bottom);
            }
        });
    }
    output.response
}

fn column_x(galley: &Galley, column: usize) -> f32 {
    galley.rows.first().map_or(0.0, |row| row.x_offset(column))
}

fn word_at(value: &str, cursor: CCursor) -> CCursorRange {
    let chars: Vec<_> = value.chars().collect();
    let word = |ch: char| ch.is_alphanumeric() || ch == '_' || bidi_class(ch) == BidiClass::NSM;
    let index = cursor.index.min(chars.len());
    let before = chars[..index]
        .iter()
        .rev()
        .take_while(|&&ch| word(ch))
        .count();
    let after = chars[index..].iter().take_while(|&&ch| word(ch)).count();
    CCursorRange::two(CCursor::new(index - before), CCursor::new(index + after))
}

fn navigate(ui: &Ui, id: Id, line: &Line, range: CCursorRange) {
    if !ui.memory(|memory| memory.has_focus(id)) {
        return;
    }
    let (direction, extend) = ui.input_mut(|input| {
        if input.modifiers.alt || input.modifiers.ctrl || input.modifiers.command {
            return (0, false);
        }
        let extend = input.modifiers.shift;
        let modifiers = if extend {
            Modifiers::SHIFT
        } else {
            Modifiers::NONE
        };
        let direction = if input.consume_key(modifiers, Key::ArrowLeft) {
            -1
        } else if input.consume_key(modifiers, Key::ArrowRight) {
            1
        } else {
            0
        };
        (direction, extend)
    });
    if direction == 0 {
        return;
    }
    let column = line.column(range.primary);
    let secondary = line.column(range.secondary);
    let next = if !extend && !range.is_empty() {
        if (direction < 0 && column < secondary) || (direction > 0 && column > secondary) {
            range.primary
        } else {
            range.secondary
        }
    } else if direction < 0 && column > 0 {
        line.edge(column - 1, false)
    } else if direction > 0 && column < line.order.len() {
        line.edge(column, true)
    } else {
        range.primary
    };
    let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
    state.cursor.set_char_range(Some(if extend {
        CCursorRange::two(range.secondary, next)
    } else {
        CCursorRange::one(next)
    }));
    state.store(ui.ctx(), id);
}

struct Line {
    text: String,
    order: Vec<usize>,
    columns: Vec<usize>,
    right_to_left: Vec<bool>,
    rtl: bool,
}

impl Line {
    fn has_arabic(text: &str) -> bool {
        text.chars().any(|ch| forms(ch)[0] != '\0') && !text.contains('\n')
    }

    fn new(text: &str) -> Option<Self> {
        if !Self::has_arabic(text) {
            return None;
        }
        let bidi = BidiInfo::new(text, None);
        let paragraph = bidi.paragraphs.first()?;
        if paragraph.range.end != text.len() {
            return None;
        }
        let levels = bidi.reordered_levels_per_char(paragraph, paragraph.range.clone());
        let order = BidiInfo::reorder_visual(&levels);
        let characters: Vec<_> = text.chars().collect();
        let mut connections = vec![false; characters.len()];
        let mut after = false;
        for (index, &ch) in characters.iter().enumerate().rev() {
            connections[index] = after;
            if bidi_class(ch) != BidiClass::NSM {
                after = forms(ch)[1] != '\0' || ch == '\u{200d}';
            }
        }
        let mut before = false;
        let shaped: Vec<_> = characters
            .iter()
            .zip(connections)
            .map(|(&ch, after)| {
                let cell = forms(ch);
                let shaped = cell[usize::from(before && cell[1] != '\0')
                    + 2 * usize::from(after && cell[2] != '\0')];
                if bidi_class(ch) != BidiClass::NSM {
                    before = cell[2] != '\0' || ch == '\u{200d}';
                }
                if shaped == '\0' { ch } else { shaped }
            })
            .collect();
        let mut columns = vec![0; order.len()];
        for (column, &logical) in order.iter().enumerate() {
            columns[logical] = column;
        }
        Some(Self {
            text: order.iter().map(|&i| shaped[i]).collect(),
            order,
            columns,
            right_to_left: levels.iter().map(|level| level.is_rtl()).collect(),
            rtl: paragraph.level.is_rtl(),
        })
    }

    fn column(&self, cursor: CCursor) -> usize {
        let next =
            cursor.index == 0 || (cursor.prefer_next_row && cursor.index < self.columns.len());
        let logical = if next {
            cursor.index
        } else {
            cursor.index.saturating_sub(1).min(self.columns.len() - 1)
        };
        self.columns[logical] + usize::from(self.right_to_left[logical] == next)
    }

    fn edge(&self, column: usize, right: bool) -> CCursor {
        let logical = self.order[column];
        let leading = self.right_to_left[logical] == right;
        CCursor {
            index: logical + usize::from(!leading),
            prefer_next_row: leading,
        }
    }

    fn at_x(&self, galley: &Galley, x: f32) -> Option<CCursor> {
        let row = galley.rows.first()?;
        let right = row
            .glyphs
            .partition_point(|glyph| glyph.logical_rect().center().x < x);
        let column = right.min(self.order.len() - 1);
        let from_left = x < column_x(galley, column);
        Some(if from_left && column > 0 {
            self.edge(column - 1, true)
        } else {
            self.edge(column, right > column)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arabic_joins_and_caret_boundaries_keep_logical_indices() {
        let word = Line::new("مجلد").unwrap();
        assert_eq!(word.text, "ﺪﻠﺠﻣ");
        assert_eq!(word.column(CCursor::new(0)), 4);
        assert_eq!(word.column(CCursor::new(4)), 0);
        let mixed = Line::new(r"C:\مجلد\test.zip").unwrap();
        assert_eq!(mixed.text, r"C:\ﺪﻠﺠﻣ\test.zip");
        for column in 0..mixed.order.len() {
            assert_eq!(mixed.column(mixed.edge(column, false)), column);
            assert_eq!(mixed.column(mixed.edge(column, true)), column + 1);
        }
    }
}
