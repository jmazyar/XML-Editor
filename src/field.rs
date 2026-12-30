//! A text field with a menu for cutting, copying, and pasting.

use eframe::egui;
use egui::text::CCursorRange;
use egui::{Key, KeyboardShortcut, Modifiers, PointerButton, Popup, Response, Ui, ViewportCommand};

/// Shows a text field, and its menu after a click with the right button.
pub fn show(ui: &mut Ui, edit: egui::TextEdit<'_>) -> Response {
    let ctx = ui.ctx().clone();
    // A click in its own menu must not take the keyboard away from the field.
    let own = egui::Id::unique("menu of a text field");
    let is_open = ctx
        .data(|d| d.get_temp::<egui::Id>(own))
        .is_some_and(|menu| Popup::is_id_open(&ctx, menu));
    let before = ctx.options(|o| o.input_options.surrender_focus_on);
    if is_open {
        ctx.options_mut(|o| o.input_options.surrender_focus_on = egui::SurrenderFocusOn::Never);
    }
    let output = edit.show(ui);
    ctx.options_mut(|o| o.input_options.surrender_focus_on = before);

    let response = output.response.response;
    let galley = output.galley;
    let mut state = output.state;

    // Any button that is pressed clears the selection, but the menu is for what is selected.
    let kept = response.id.with("selection");
    let right_button = ui.input(|i| {
        let button = PointerButton::Secondary;
        i.pointer.button_down(button)
            || i.pointer.button_pressed(button)
            || i.pointer.button_released(button)
    });
    if !right_button {
        let range = state.cursor.range(&galley).unwrap_or_default();
        ctx.data_mut(|d| d.insert_temp(kept, range));
    } else if let Some(range) = ctx.data(|d| d.get_temp::<CCursorRange>(kept))
        && !range.is_empty()
        && state.cursor.char_range() != Some(range)
    {
        state.cursor.set_char_range(Some(range));
        state.clone().store(&ctx, response.id);
        ctx.request_repaint();
    }

    let selected = state.cursor.range(&galley).is_some_and(|r| !r.is_empty());
    let was_open = response.context_menu_opened();
    let mut chosen = false;
    response.context_menu(|ui| {
        let mut item = |ui: &mut Ui, enabled: bool, text: &str, key: Key| {
            let keys = KeyboardShortcut::new(Modifiers::COMMAND, key);
            let keys = ui.ctx().format_shortcut(&keys);
            let button = egui::Button::new(text).shortcut_text(keys);
            let clicked = ui.add_enabled(enabled, button).clicked();
            if clicked {
                chosen = true;
                ui.close();
            }
            clicked
        };
        // The field gets these as if the keys were pressed.
        if item(ui, selected, "Cut", Key::X) {
            ui.ctx().send_viewport_cmd(ViewportCommand::RequestCut);
        }
        if item(ui, selected, "Copy", Key::C) {
            ui.ctx().send_viewport_cmd(ViewportCommand::RequestCopy);
        }
        if item(ui, true, "Paste", Key::V) {
            ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
        }
        ui.separator();
        if item(ui, !galley.text().is_empty(), "Select all", Key::A) {
            let all = CCursorRange::select_all(&galley);
            state.cursor.set_char_range(Some(all));
            state.clone().store(ui.ctx(), response.id);
            ui.ctx().data_mut(|d| d.insert_temp(kept, all));
        }
    });

    // Escape closes only the menu, and the keyboard stays with the field.
    let is_open = response.context_menu_opened();
    if is_open {
        let menu = Popup::default_response_id(&response);
        ctx.data_mut(|d| d.insert_temp(own, menu));
    }
    let keep = is_open
        || chosen
        || was_open && ctx.memory(|m| m.focused().is_none());
    if keep && !response.has_focus() {
        response.request_focus();
    }
    response
}
