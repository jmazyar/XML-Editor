//! Scrolls through any number of rows.
//!
//! egui measures in 32-bit numbers, which are too coarse for the height of
//! millions of rows. So this counts rows instead, in 64-bit numbers.

use eframe::egui;
use egui::{Key, Rect, Response, Sense, Ui, pos2};

/// The width of a scroll bar.
pub const BAR: f32 = 12.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Scroll {
    /// The row at the top edge, with the part of it that is out of sight.
    pub top: f64,
    /// Where on the handle it was grabbed.
    grab: f32,
}

impl Scroll {
    /// Moves so that `row` is in sight.
    pub fn show_row(&mut self, row: u64, in_view: f64) {
        let row = row as f64;
        if row < self.top {
            self.top = row;
        } else if row + 1.0 > self.top + in_view {
            self.top = row + 1.0 - in_view;
        }
    }

    pub fn wheel(&mut self, ui: &Ui, body: &Response, row_height: f32) {
        if body.contains_pointer() {
            let delta = ui.input(|i| i.smooth_scroll_delta().y);
            self.top -= f64::from(delta / row_height);
        }
    }

    pub fn limit(&mut self, rows: u64, in_view: f64) {
        self.top = self.top.min(rows as f64 - in_view).max(0.0);
    }

    /// Draws the bar in `track`, and follows its handle.
    pub fn bar(&mut self, ui: &Ui, track: Rect, rows: u64, in_view: f64) {
        let hidden = rows as f64 - in_view;
        if hidden <= 0.0 {
            return;
        }
        let height = (f64::from(track.height()) * in_view / rows as f64) as f32;
        let height = height.max(28.0).min(track.height());
        let room = (track.height() - height).max(1.0);
        let handle_at = |top: f64| track.top() + (top / hidden) as f32 * room;
        let id = ui.scope_id().with("rows scroll bar");
        let response = ui.interact(track, id, Sense::click_and_drag());
        if let Some(at) = response.interact_pointer_pos()
            && response.is_pointer_button_down_on()
        {
            if ui.input(|i| i.pointer.primary_pressed()) {
                let on = at.y - handle_at(self.top);
                // A press beside the handle brings its middle there.
                self.grab = if (0.0..=height).contains(&on) {
                    on
                } else {
                    height / 2.0
                };
            }
            let part = ((at.y - self.grab - track.top()) / room).clamp(0.0, 1.0);
            // A press alone must not move it, not even by rounding.
            if (handle_at(self.top) - (track.top() + part * room)).abs() > 0.01 {
                self.top = f64::from(part) * hidden;
            }
        }
        let y = handle_at(self.top);
        let handle = Rect::from_min_max(
            pos2(track.left() + 2.0, y),
            pos2(track.right() - 2.0, y + height),
        );
        paint(ui, track, handle, &response);
    }
}

pub fn paint(ui: &Ui, track: Rect, handle: Rect, response: &Response) {
    let visuals = ui.visuals();
    ui.painter()
        .rect_filled(track, 0.0, visuals.extreme_bg_color);
    let style = if response.is_pointer_button_down_on() {
        &visuals.widgets.active
    } else if response.hovered() {
        &visuals.widgets.hovered
    } else {
        &visuals.widgets.inactive
    };
    ui.painter().rect_filled(handle, 4.0, style.bg_fill);
}

/// How far the keys that were pressed move the selected row.
pub fn row_after_keys(ui: &Ui, row: u64, rows: u64, in_view: f64) -> u64 {
    let page = (in_view as u64).max(2) - 1;
    let last = rows.saturating_sub(1);
    let pressed = |key: Key| ui.input(|i| i.num_presses(key)) as u64;
    let mut row = row;
    row = row.saturating_add(pressed(Key::ArrowDown) + pressed(Key::PageDown) * page);
    row = row.saturating_sub(pressed(Key::ArrowUp) + pressed(Key::PageUp) * page);
    if pressed(Key::Home) > 0 {
        row = 0;
    }
    if pressed(Key::End) > 0 {
        row = last;
    }
    row.min(last)
}

/// `1234567` as `1,234,567`.
pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() * 4 / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The size of a file, such as `3.4 MB`.
pub fn file_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn file_sizes() {
        for (size, text) in [
            (0, "0 bytes"),
            (999, "999 bytes"),
            (10_600, "10.6 KB"),
            (3_400_000, "3.4 MB"),
            (20_000_000_000, "20.00 GB"),
        ] {
            assert_eq!(super::file_size(size), text);
        }
    }

    #[test]
    fn groups() {
        for (number, text) in [(0, "0"), (999, "999"), (1000, "1,000"), (1234567, "1,234,567")] {
            assert_eq!(super::grouped(number), text);
        }
    }
}
