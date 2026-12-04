use eframe::egui::{
    self, Align, Color32, CursorIcon, Layout, Panel, PointerButton, Role, Sense, Stroke,
    StrokeKind, ViewportCommand, WidgetInfo, viewport::ResizeDirection,
};

// Match the dimensions of the Smithay Wayland fallback frame.
const HEIGHT: f32 = 24.0;
const EDGE: f32 = 4.0;
const TITLE_HEIGHT: f32 = HEIGHT + EDGE;
const ICON_SIZE: f32 = 12.0;
const ICON_WEIGHT: f32 = 3.0;
const DRAG_WIDTH: f32 = 28.0;
const NAVIGATION_PADDING: f32 = 6.0;
// Match the Wayland fallback frame colors.
const ACTIVE_BACKGROUND: Color32 = Color32::from_gray(0x3a);
const INACTIVE_BACKGROUND: Color32 = Color32::from_gray(0x24);
const BUTTON_HIGHLIGHT: Color32 = Color32::from_gray(0x80);
const ICON_COLOR: Color32 = Color32::from_gray(0xcc);
const ICON_STROKE: Stroke = Stroke {
    width: ICON_WEIGHT,
    color: ICON_COLOR,
};

enum WindowButton {
    Close,
    Maximize { restore: bool },
    Minimize,
}

pub(super) fn visible(ui: &egui::Ui) -> bool {
    !ui.input(|input| input.viewport().fullscreen.unwrap_or(false))
}

pub(super) fn show(
    ui: &mut egui::Ui,
    divider: bool,
    navigation: impl FnOnce(&mut egui::Ui),
) -> f32 {
    let (maximized, focused) = ui.input(|input| {
        let viewport = input.viewport();
        (
            viewport.maximized.unwrap_or(false),
            viewport.focused.unwrap_or(input.focused),
        )
    });
    let frame = egui::Frame::new()
        .fill(if focused {
            ACTIVE_BACKGROUND
        } else {
            INACTIVE_BACKGROUND
        })
        .inner_margin(egui::Margin {
            left: EDGE as i8,
            right: EDGE as i8,
            top: EDGE as i8,
            ..egui::Margin::ZERO
        });
    Panel::top("window-title-bar")
        .frame(frame)
        .min_size(TITLE_HEIGHT)
        .default_size(TITLE_HEIGHT)
        .show_separator_line(divider)
        .show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                window_button(ui, WindowButton::Close);
                window_button(ui, WindowButton::Maximize { restore: maximized });
                window_button(ui, WindowButton::Minimize);
                let free = ui.available_rect_before_wrap();
                let drag = egui::Rect::from_min_size(free.min, egui::vec2(free.width(), HEIGHT));
                // Register the title surface first so interactive navigation takes priority.
                let response =
                    ui.interact(drag, ui.scope_id().with("drag"), Sense::click_and_drag());
                let mut nav = free;
                nav.max.x = (nav.max.x - DRAG_WIDTH).max(nav.min.x);
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(nav)
                        .layout(Layout::top_down(Align::Min)),
                    |ui| {
                        ui.spacing_mut().interact_size.y = HEIGHT;
                        ui.spacing_mut().button_padding.x = NAVIGATION_PADDING;
                        ui.spacing_mut().item_spacing.x = 2.0;
                        navigation(ui);
                    },
                );
                drag_or_maximize(&response);
            });
        })
        .response
        .rect
        .height()
}

fn drag_or_maximize(response: &egui::Response) {
    let command = if response.double_clicked_by(PointerButton::Primary) {
        let maximized = response
            .ctx
            .input(|input| input.viewport().maximized.unwrap_or(false));
        ViewportCommand::Maximized(!maximized)
    } else if response.drag_started_by(PointerButton::Primary) {
        // The compositor takes over the pointer and can consume the release event.
        response.ctx.stop_dragging();
        ViewportCommand::StartDrag
    } else {
        return;
    };
    response.ctx.send_viewport_cmd(command);
}

fn window_button(ui: &mut egui::Ui, button: WindowButton) {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(HEIGHT), Sense::click());
    let painter = ui.painter();
    if response.hovered() || response.has_focus() {
        painter.rect_filled(rect, 0.0, BUTTON_HIGHLIGHT);
    }
    let icon = egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(ICON_SIZE));
    let (label, command) = match button {
        WindowButton::Close => {
            painter.rect_filled(icon, 0.0, ICON_COLOR);
            ("Close window", ViewportCommand::Close)
        }
        WindowButton::Maximize { restore } => {
            painter.rect_stroke(icon, 0.0, ICON_STROKE, StrokeKind::Inside);
            (
                if restore {
                    "Restore window"
                } else {
                    "Maximize window"
                },
                ViewportCommand::Maximized(!restore),
            )
        }
        WindowButton::Minimize => {
            let underline = egui::Rect::from_min_max(
                egui::pos2(icon.left(), icon.bottom() - ICON_WEIGHT),
                icon.right_bottom(),
            );
            painter.rect_filled(underline, 0.0, ICON_COLOR);
            ("Minimize window", ViewportCommand::Minimized(true))
        }
    };
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    if response.on_hover_text(label).clicked() {
        ui.ctx().send_viewport_cmd(command);
    }
}

pub(super) fn resize(ctx: &egui::Context) {
    let edge = ctx.input(|input| {
        let viewport = input.viewport();
        if viewport.fullscreen.unwrap_or(false) || viewport.maximized.unwrap_or(false) {
            return None;
        }
        let position = input.pointer.hover_pos()?;
        let (direction, cursor) = resize_edge(input.viewport_rect(), position)?;
        Some((direction, cursor, input.pointer.primary_pressed()))
    });
    if let Some((direction, cursor, pressed)) = edge {
        ctx.set_cursor_icon(cursor);
        if pressed {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}

fn resize_edge(rect: egui::Rect, pos: egui::Pos2) -> Option<(ResizeDirection, CursorIcon)> {
    if !rect.contains(pos) {
        return None;
    }
    let left = pos.x < rect.left() + EDGE;
    let right = pos.x > rect.right() - EDGE;
    let top = pos.y < rect.top() + EDGE;
    let bottom = pos.y > rect.bottom() - EDGE;
    use CursorIcon as Cursor;
    use ResizeDirection as Direction;
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => (Direction::NorthWest, Cursor::ResizeNorthWest),
        (true, _, _, true) => (Direction::SouthWest, Cursor::ResizeSouthWest),
        (_, true, true, _) => (Direction::NorthEast, Cursor::ResizeNorthEast),
        (_, true, _, true) => (Direction::SouthEast, Cursor::ResizeSouthEast),
        (true, _, _, _) => (Direction::West, Cursor::ResizeWest),
        (_, true, _, _) => (Direction::East, Cursor::ResizeEast),
        (_, _, true, _) => (Direction::North, Cursor::ResizeNorth),
        (_, _, _, true) => (Direction::South, Cursor::ResizeSouth),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_title_bar_keeps_window_controls_and_edge_resize() {
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(680.0, 420.0));
        let frame = |focused, maximized, events| {
            let mut input = egui::RawInput {
                screen_rect: Some(rect),
                focused,
                events,
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .maximized = Some(maximized);
            let mut output = ctx.run_ui(input, |ui| {
                let height = show(ui, false, |_| {});
                assert_eq!(height, TITLE_HEIGHT);
                resize(ui.ctx());
            });
            output.textures_delta.clear();
            output
        };
        let _ = frame(true, false, Vec::new());
        let output = frame(true, false, Vec::new());
        let symbols = |output: &egui::FullOutput| {
            let square = output
                .shapes
                .iter()
                .find_map(|entry| {
                    let egui::Shape::Rect(shape) = &entry.shape else {
                        return None;
                    };
                    (shape.stroke == ICON_STROKE).then_some(shape.rect)
                })
                .expect("maximize outline");
            assert_eq!(square.size(), egui::Vec2::splat(ICON_SIZE));
            let filled_icon = |size| {
                output
                    .shapes
                    .iter()
                    .find_map(|entry| {
                        let egui::Shape::Rect(shape) = &entry.shape else {
                            return None;
                        };
                        (shape.fill == ICON_COLOR && shape.rect.size() == size)
                            .then_some(shape.rect.center())
                    })
                    .expect("filled window icon")
            };
            [
                filled_icon(egui::vec2(ICON_SIZE, ICON_WEIGHT)),
                square.center(),
                filled_icon(egui::Vec2::splat(ICON_SIZE)),
            ]
        };
        let [minimize, maximize, close] = symbols(&output);
        assert_eq!(maximize.x - minimize.x, HEIGHT);
        assert_eq!(close.x - maximize.x, HEIGHT);
        assert_eq!(close.y, EDGE + HEIGHT * 0.5);
        assert_eq!(maximize.y, close.y);
        assert_eq!(minimize.y - close.y, (ICON_SIZE - ICON_WEIGHT) * 0.5);
        assert!(
            output
                .shapes
                .iter()
                .all(|entry| !matches!(entry.shape, egui::Shape::Text(_)))
        );
        let restored = frame(false, true, Vec::new());
        let has_fill = |output: &egui::FullOutput, color| {
            output.shapes.iter().any(
                |entry| matches!(&entry.shape, egui::Shape::Rect(shape) if shape.fill == color),
            )
        };
        assert!(has_fill(&output, ACTIVE_BACKGROUND));
        assert!(has_fill(&restored, INACTIVE_BACKGROUND));
        let [_, restore, _] = symbols(&restored);
        for (pos, maximized, command) in [
            (minimize, false, ViewportCommand::Minimized(true)),
            (maximize, false, ViewportCommand::Maximized(true)),
            (restore, true, ViewportCommand::Maximized(false)),
            (close, false, ViewportCommand::Close),
        ] {
            let response = frame(
                true,
                maximized,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            assert!(
                response.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&command)
            );
        }
        assert_eq!(
            resize_edge(rect, egui::pos2(1.0, 1.0)).map(|(direction, _)| direction),
            Some(ResizeDirection::NorthWest),
        );
        assert_eq!(
            resize_edge(rect, egui::pos2(679.0, 200.0)).map(|(direction, _)| direction),
            Some(ResizeDirection::East),
        );
        assert!(resize_edge(rect, rect.center()).is_none());
    }

    #[test]
    fn title_navigation_leaves_a_separate_drag_area() {
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(680.0, 420.0));
        let frame = |events| {
            let mut clicked = false;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    events,
                    ..Default::default()
                },
                |ui| {
                    show(ui, false, |ui| clicked = ui.button("Library").clicked());
                },
            );
            output.textures_delta.clear();
            (clicked, output)
        };
        let (_, output) = frame(Vec::new());
        let library = output
            .shapes
            .iter()
            .find_map(|entry| {
                if let egui::Shape::Text(text) = &entry.shape {
                    return Some(text.visual_bounding_rect().center());
                }
                None
            })
            .expect("navigation button");
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (clicked, output) = frame(vec![
            egui::Event::PointerMoved(library),
            press(library, true),
            press(library, false),
        ]);
        assert!(clicked);
        assert!(
            !output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::StartDrag)
        );

        let _ = frame(vec![press(library, true)]);
        let moved = library + egui::vec2(20.0, 0.0);
        let (clicked, output) = frame(vec![egui::Event::PointerMoved(moved)]);
        assert!(!clicked);
        assert!(
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::StartDrag)
        );
        let (clicked, _) = frame(vec![press(moved, false)]);
        assert!(!clicked);

        let blank = egui::pos2(550.0, HEIGHT * 0.5);
        let _ = frame(vec![egui::Event::PointerMoved(blank), press(blank, true)]);
        let (clicked, output) = frame(vec![egui::Event::PointerMoved(
            blank - egui::vec2(20.0, 0.0),
        )]);
        assert!(!clicked);
        assert!(
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::StartDrag)
        );

        // The next press must work even if Wayland consumed the previous release.
        let _ = frame(vec![egui::Event::PointerGone]);
        let _ = frame(vec![egui::Event::PointerMoved(blank), press(blank, true)]);
        let (clicked, output) = frame(vec![egui::Event::PointerMoved(
            blank + egui::vec2(20.0, 0.0),
        )]);
        assert!(!clicked);
        assert!(
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::StartDrag)
        );
    }
}
