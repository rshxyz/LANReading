use super::*;
use eframe::egui::{Align, Rect, Sense, pos2};
use std::{
    borrow::Cow,
    time::{SystemTime, UNIX_EPOCH},
};

const SORTS: [(Sort, &str); 9] = [
    (Sort::Name, "Name A–Z"),
    (Sort::NameDescending, "Name Z–A"),
    (Sort::ComicTitle, "Comic title A–Z"),
    (Sort::Library, "Library A–Z"),
    (Sort::LibraryDescending, "Library Z–A"),
    (Sort::Smallest, "Smallest file first"),
    (Sort::Largest, "Largest file first"),
    (Sort::ModifiedNewest, "Last modified (newest first)"),
    (Sort::ModifiedOldest, "Last modified (oldest first)"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LibraryView {
    List,
    Thumbnails,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LibraryColumn {
    Name,
    Library,
    Size,
    LastModified,
}

impl LibraryColumn {
    const ALL: [Self; 4] = [Self::Name, Self::Library, Self::Size, Self::LastModified];

    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Library => "Library",
            Self::Size => "File size",
            Self::LastModified => "Last modified",
        }
    }

    fn base_width(self) -> f32 {
        match self {
            Self::Name => 176.0,
            Self::Library => 132.0,
            Self::Size => 88.0,
            Self::LastModified => 148.0,
        }
    }

    fn sort_orders(self) -> (Sort, Sort) {
        match self {
            Self::Name => (Sort::Name, Sort::NameDescending),
            Self::Library => (Sort::Library, Sort::LibraryDescending),
            Self::Size => (Sort::Smallest, Sort::Largest),
            Self::LastModified => (Sort::ModifiedOldest, Sort::ModifiedNewest),
        }
    }

    fn text(self, entry: &Entry) -> Cow<'_, str> {
        match self {
            Self::Name => Cow::Borrowed(&entry.name),
            Self::Library => entry.library_name(),
            Self::Size => Cow::Owned(library::size_label(entry.size)),
            Self::LastModified => entry.modified.map_or(Cow::Borrowed("—"), |timestamp| {
                Cow::Owned(modified_label(timestamp))
            }),
        }
    }
}

pub(super) fn default_columns() -> BTreeSet<LibraryColumn> {
    BTreeSet::from([
        LibraryColumn::Name,
        LibraryColumn::Library,
        LibraryColumn::Size,
        LibraryColumn::LastModified,
    ])
}

fn modified_label(timestamp: SystemTime) -> String {
    // Even the largest Duration fits in i128 when expressed in nanoseconds.
    let nanos = match timestamp.duration_since(UNIX_EPOCH) {
        Ok(offset) => offset.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    };
    let seconds = nanos.div_euclid(1_000_000_000);
    let seconds_today = seconds.rem_euclid(86_400);
    let hour = seconds_today / 3_600;
    let minute = (seconds_today / 60) % 60;

    // Gregorian date from days since the epoch, using March-based 400-year cycles.
    // https://howardhinnant.github.io/date_algorithms.html#civil_from_days
    let days = seconds.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12 + 1;
    let year = era * 400 + year_of_era + i128::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
}

#[derive(Default)]
pub(super) struct LibraryItems<'a> {
    pub(super) open: Option<&'a Entry>,
    pub(super) visible_covers: Range<usize>,
    pub(super) sort: Option<Sort>,
}

impl ReaderApp {
    pub(super) fn library_view_controls(&mut self, ui: &mut egui::Ui) {
        let mut view = self.library_layout;
        ui.selectable_value(&mut view, LibraryView::List, "List");
        if ui
            .add_enabled(
                self.thumbnail_view_enabled,
                Button::selectable(view == LibraryView::Thumbnails, "Thumbnails"),
            )
            .on_hover_text("Browse comic covers in a grid")
            .on_disabled_hover_text("Enable thumbnail view in Settings")
            .clicked()
        {
            view = LibraryView::Thumbnails;
        }
        let mut sort = self.sort;
        ComboBox::from_id_salt("library-sort")
            .selected_text(
                SORTS
                    .iter()
                    .find(|(mode, _)| *mode == sort)
                    .map_or("Name", |(_, name)| *name),
            )
            .show_ui(ui, |ui| {
                for (mode, label) in SORTS {
                    ui.selectable_value(&mut sort, mode, label);
                }
            });
        self.set_library_sort(sort);

        let mut columns = self.library_columns.clone();
        if view == LibraryView::List {
            ui.menu_button("Columns", |ui| {
                for column in LibraryColumn::ALL {
                    let mut visible = columns.contains(&column);
                    if ui
                        .add_enabled(
                            !visible || columns.len() > 1,
                            egui::Checkbox::new(&mut visible, column.label()),
                        )
                        .changed()
                    {
                        if visible {
                            columns.insert(column);
                        } else {
                            columns.remove(&column);
                        }
                    }
                }
            });
        }
        let view_changed = view != self.library_layout;
        let columns_changed = columns != self.library_columns;
        if !view_changed && !columns_changed {
            return;
        }
        match self.edit_settings(|settings| {
            if view_changed {
                settings.library.view = view;
            }
            if columns_changed {
                settings.library.columns.clone_from(&columns);
            }
            Ok(())
        }) {
            Ok(()) => {
                self.library_layout = view;
                self.library_columns = columns;
            }
            Err(error) => self.report(error),
        }
    }

    pub(super) fn library_items<'a>(
        &self,
        ui: &mut egui::Ui,
        entries: &[&'a Entry],
    ) -> LibraryItems<'a> {
        let width = (ui.available_width() - ui.spacing().scroll.allocated_width()).max(1.0);
        match self.library_layout {
            LibraryView::List => self.library_list(ui, entries, width),
            LibraryView::Thumbnails => self.library_grid(ui, entries, width),
        }
    }

    fn library_list<'a>(
        &self,
        ui: &mut egui::Ui,
        entries: &[&'a Entry],
        width: f32,
    ) -> LibraryItems<'a> {
        let mut items = LibraryItems::default();
        let row_height = 28.0;
        let widths = list_column_widths(&self.library_columns, width);
        let (header, _) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::hover());
        let columns: Vec<_> =
            column_cells(header, &widths, ui.spacing().button_padding.x).collect();
        for &(column, cell) in &columns {
            let (ascending, descending) = column.sort_orders();
            let (indicator, next) = if self.sort == ascending {
                (Some(true), descending)
            } else if self.sort == descending {
                (Some(false), ascending)
            } else if column == LibraryColumn::LastModified {
                (None, descending)
            } else {
                (None, ascending)
            };
            let label = column.label();
            let id = ui.make_persistent_id(("sort-column", label));
            let response = ui
                .interact(cell, id, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.has_focus() {
                ui.painter().hline(
                    cell.x_range(),
                    cell.bottom() - 1.0,
                    ui.visuals().selection.stroke,
                );
            }
            let mut text_cell = cell;
            if indicator.is_some() {
                text_cell.max.x = (cell.right() - 14.0).max(cell.left());
            }
            let heading = cell_label(ui, text_cell, RichText::new(label).strong(), Align::LEFT);
            if let Some(ascending) = indicator {
                let x = heading.rect.right().min(text_cell.right()) + 7.0;
                let y = cell.center().y;
                let rise = if ascending { 2.0 } else { -2.0 };
                ui.painter().add(egui::Shape::line(
                    vec![
                        pos2(x - 4.0, y + rise),
                        pos2(x, y - rise),
                        pos2(x + 4.0, y + rise),
                    ],
                    egui::Stroke::new(1.5, ui.visuals().strong_text_color()),
                ));
            }
            if response.clicked() {
                items.sort = Some(next);
            }
        }
        panel_separator(ui);
        ScrollArea::vertical()
            .id_salt("library-list")
            .auto_shrink([false; 2])
            .show_rows(ui, row_height, entries.len(), |ui, rows| {
                for row in rows {
                    let entry = entries[row];
                    ui.push_id(&entry.path, |ui| {
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::new(width, row_height), Sense::click());
                        if response.hovered() || response.has_focus() {
                            ui.painter().rect_filled(
                                rect,
                                3.0,
                                ui.visuals().widgets.hovered.bg_fill,
                            );
                        } else if row % 2 == 1 {
                            ui.painter()
                                .rect_filled(rect, 3.0, ui.visuals().faint_bg_color);
                        }
                        for &(column, heading_cell) in &columns {
                            let cell =
                                Rect::from_x_y_ranges(heading_cell.x_range(), rect.y_range());
                            cell_label(ui, cell, RichText::new(column.text(entry)), Align::LEFT);
                        }
                        if response
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            items.open = Some(entry);
                        }
                    });
                }
            });
        items
    }

    fn library_grid<'a>(
        &self,
        ui: &mut egui::Ui,
        entries: &[&'a Entry],
        width: f32,
    ) -> LibraryItems<'a> {
        const MIN_TILE_WIDTH: f32 = 132.0;
        const TILE_HEIGHT: f32 = 171.0;
        let mut items = LibraryItems::default();
        let gap = ui.spacing().item_spacing.x;
        let columns = (((width + gap) / (MIN_TILE_WIDTH + gap)) as usize).max(1);
        let tile_width = (width - gap * (columns - 1) as f32) / columns as f32;
        ScrollArea::vertical()
            .id_salt("library-thumbnails")
            .auto_shrink([false; 2])
            .show_rows(
                ui,
                TILE_HEIGHT,
                entries.len().div_ceil(columns),
                |ui, rows| {
                    for row in rows {
                        let start = row * columns;
                        let end = (start + columns).min(entries.len());
                        ui.horizontal(|ui| {
                            for (offset, &entry) in entries[start..end].iter().enumerate() {
                                ui.push_id(&entry.path, |ui| {
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(tile_width, TILE_HEIGHT),
                                        Sense::click(),
                                    );
                                    let background = if response.hovered() || response.has_focus() {
                                        ui.visuals().widgets.hovered.bg_fill
                                    } else {
                                        ui.visuals().faint_bg_color
                                    };
                                    ui.painter().rect_filled(rect, 6.0, background);
                                    let caption_top = rect.bottom() - 24.0;
                                    let cover = Rect::from_min_max(
                                        rect.min + Vec2::splat(8.0),
                                        pos2(rect.right() - 8.0, caption_top),
                                    );
                                    // show_rows also lays out an extra offscreen row.
                                    if ui.is_rect_visible(cover) {
                                        if items.visible_covers.is_empty() {
                                            items.visible_covers.start = start + offset;
                                        }
                                        items.visible_covers.end = start + offset + 1;
                                    }
                                    self.paint_cover(ui, entry, cover);
                                    let caption = Rect::from_min_max(
                                        pos2(cover.left(), caption_top),
                                        pos2(cover.right(), rect.bottom() - 2.0),
                                    );
                                    let caption_label = cell_label(
                                        ui,
                                        caption,
                                        RichText::new(&entry.name),
                                        Align::Center,
                                    );
                                    let response = if caption_label
                                        .intrinsic_size()
                                        .is_some_and(|size| size.x > caption.width())
                                        && response
                                            .hover_pos()
                                            .is_some_and(|pos| cover.contains(pos))
                                    {
                                        response.on_hover_text(&entry.name)
                                    } else {
                                        response
                                    };
                                    if response
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        items.open = Some(entry);
                                    }
                                });
                            }
                        });
                    }
                },
            );
        items
    }

    fn paint_cover(&self, ui: &egui::Ui, entry: &Entry, area: Rect) {
        let Some(texture) = self.covers.get(&entry.path).and_then(CachedCover::texture) else {
            let size = Vec2::new(area.width().min(area.height() * 0.68), area.height());
            ui.painter().rect_filled(
                Rect::from_center_size(area.center(), size),
                3.0,
                ui.visuals().extreme_bg_color,
            );
            return;
        };
        let size = texture.resolution_vec2();
        let scale = (area.width() / size.x).min(area.height() / size.y);
        ui.painter().image(
            texture.id(),
            Rect::from_center_size(area.center(), size * scale),
            Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
}

fn list_column_widths(visible: &BTreeSet<LibraryColumn>, width: f32) -> Vec<(LibraryColumn, f32)> {
    let base_total: f32 = visible.iter().map(|column| column.base_width()).sum();
    let scale = (width / base_total).min(1.0);
    let extra = (width - base_total).max(0.0);
    visible
        .iter()
        .map(|&column| {
            let base = column.base_width() * scale;
            let width = if column == LibraryColumn::Name {
                base + extra
            } else {
                base
            };
            (column, width)
        })
        .collect()
}

fn column_cells(
    rect: Rect,
    columns: &[(LibraryColumn, f32)],
    padding: f32,
) -> impl Iterator<Item = (LibraryColumn, Rect)> + '_ {
    columns
        .iter()
        .scan(rect.left(), move |left, &(column, width)| {
            let cell =
                Rect::from_min_size(pos2(*left, rect.top()), Vec2::new(width, rect.height()));
            *left += width;
            Some((
                column,
                cell.shrink2(Vec2::new(padding.min(width / 2.0), 0.0)),
            ))
        })
}

fn cell_label(ui: &mut egui::Ui, rect: Rect, text: RichText, align: Align) -> egui::Response {
    let layout = match align {
        Align::Min => egui::Layout::left_to_right(Align::Center),
        Align::Max => egui::Layout::right_to_left(Align::Center),
        Align::Center => egui::Layout::centered_and_justified(egui::Direction::TopDown),
    };
    ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout))
        .add(
            egui::Label::new(text)
                .truncate()
                .selectable(false)
                .halign(align),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_column_gets_the_extra_width() {
        let all = LibraryColumn::ALL.into_iter().collect();
        let narrow = list_column_widths(&all, 650.0);
        let wide = list_column_widths(&all, 1_050.0);
        assert!(narrow[1..].iter().all(|(_, width)| *width < narrow[0].1));
        assert_eq!(narrow[1..], wide[1..]);
        assert_eq!(wide[0].1 - narrow[0].1, 400.0);
    }

    #[test]
    fn formats_modified_time_in_utc() {
        let cases = [
            (UNIX_EPOCH, "1970-01-01 00:00 UTC"),
            (UNIX_EPOCH - Duration::from_nanos(1), "1969-12-31 23:59 UTC"),
            (
                UNIX_EPOCH + Duration::from_secs(1_709_210_040),
                "2024-02-29 12:34 UTC",
            ),
        ];
        for (timestamp, expected) in cases {
            assert_eq!(modified_label(timestamp), expected);
        }
    }

    #[test]
    fn visible_covers_include_partial_rows_but_exclude_offscreen_rows() {
        let directory = tempfile::tempdir().expect("temporary library");
        for n in 0..16 {
            std::fs::write(directory.path().join(format!("{n}.cbz")), []).expect("fixture");
        }
        let scan = library::scan(&[directory.path().to_owned()]).expect("index fixtures");
        let entries: Vec<_> = scan.entries.iter().collect();
        let ctx = egui::Context::default();
        let app = ReaderApp::with_storage(&ctx, None, None, None);
        let render = |scroll| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(300.0, 240.0));
            let mut events = vec![egui::Event::PointerMoved(screen.center())];
            if scroll {
                events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0.0, -600.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut visible = 0..0;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    CentralPanel::default().show(ui, |ui| {
                        visible = app.library_grid(ui, &entries, 280.0).visible_covers;
                    });
                },
            );
            output.textures_delta.clear();
            visible
        };
        render(false);
        assert_eq!(
            render(false),
            0..4,
            "two columns, second row partly visible"
        );
        render(true);
        for _ in 0..16 {
            if render(false).start >= 4 {
                return;
            }
        }
        panic!("scrolling should move both initial rows out of view");
    }

    #[test]
    fn hovering_a_cover_shows_a_truncated_filename() {
        let directory = tempfile::tempdir().expect("temporary library");
        let long = "A very long filename that cannot fit under this thumbnail.cbz";
        let short = "Short.cbz";
        for name in [long, short] {
            std::fs::write(directory.path().join(name), []).expect("create archive fixture");
        }
        let mut entries = library::scan(&[directory.path().to_path_buf()])
            .expect("scan fixtures")
            .entries;
        library::sort(&mut entries, Sort::Name);
        let entries: Vec<_> = entries.iter().collect();
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });
        let app = ReaderApp::with_storage(&ctx, None, None, None);
        let render = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(300.0, 420.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    CentralPanel::default().show(ui, |ui| app.library_grid(ui, &entries, 280.0));
                },
            );
            output.textures_delta.clear();
            output
        };
        let painted_names = |frame: &egui::FullOutput, name: &str| {
            frame.shapes.iter().filter(|entry| {
                matches!(&entry.shape, egui::Shape::Text(text) if text.galley.text() == name && !text.galley.elided)
            }).count()
        };
        assert_eq!(painted_names(&render(Vec::new()), long), 0);
        let _ = render(vec![egui::Event::PointerMoved(pos2(40.0, 40.0))]);
        assert_eq!(painted_names(&render(Vec::new()), long), 1);
        let _ = render(vec![egui::Event::PointerMoved(pos2(180.0, 40.0))]);
        assert_eq!(painted_names(&render(Vec::new()), short), 1);
    }
}
