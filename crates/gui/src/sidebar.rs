use crate::space::volume::{self, Reading};
use crate::{App, Language, Settings, Theme, View, bytes};
use eframe::egui::{self, Align, Align2, FontId, Layout, RichText, Ui, vec2};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

impl View {
    const PAGES: &'static [Self] = &[
        Self::Extract,
        Self::Manager,
        Self::Pack,
        #[cfg(windows)]
        Self::Queue,
        Self::Resume,
        Self::Integrity,
        Self::Salvage,
        Self::Settings,
    ];

    fn label(self, lang: Language) -> Cow<'static, str> {
        match self {
            Self::Extract => lang.text("Extract", "الاستخراج"),
            Self::Manager => lang.text("Manage archives", "إدارة الأرشيف"),
            Self::Pack => lang.text("Pack", "الضغط"),
            #[cfg(windows)]
            Self::Queue => lang.text("Queue", "قائمة الانتظار"),
            Self::Resume => lang.text("Recovery", "مركز الاستعادة"),
            Self::Integrity => lang.text("Integrity check", "سلامة الأرشيف"),
            Self::Salvage => lang.text("Salvage", "الإنقاذ"),
            Self::Settings => lang.text("Settings", "الإعدادات"),
        }
    }

    fn glyph(self) -> char {
        match self {
            Self::Extract => '\u{e896}',
            Self::Manager => '\u{e838}',
            Self::Pack => '\u{e7b8}',
            #[cfg(windows)]
            Self::Queue => '\u{e8fd}',
            Self::Resume => '\u{e81c}',
            Self::Integrity => '\u{ea18}',
            Self::Salvage => '\u{e90f}',
            Self::Settings => '\u{e713}',
        }
    }
}

impl Language {
    pub fn align(self) -> Align {
        if self.arabic() {
            Align::Max
        } else {
            Align::Min
        }
    }

    pub fn opposite_row(self) -> Layout {
        if self.arabic() {
            Layout::left_to_right(Align::Center)
        } else {
            Layout::right_to_left(Align::Center)
        }
    }
}

pub fn symbol_font(ui: &Ui) -> Option<FontId> {
    let family = egui::FontFamily::Name("symbols".into());
    ui.fonts(|fonts| fonts.families().contains(&family))
        .then(|| FontId::new(18.0, family))
}

fn navigation_item(ui: &mut Ui, lang: Language, page: View, current: View, compact: bool) -> bool {
    let label = page.label(lang);
    let selected = page == current;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 43.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            &label,
        )
    });
    let visuals = ui.visuals();
    let ink = if selected {
        visuals.hyperlink_color
    } else {
        visuals.text_color()
    };
    if selected || response.hovered() {
        let fill = if selected {
            visuals.selection.bg_fill
        } else {
            visuals.widgets.hovered.weak_bg_fill
        };
        ui.painter().rect_filled(rect, 9, fill);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            9,
            (1.5, visuals.hyperlink_color),
            egui::StrokeKind::Inside,
        );
    }
    let anchor = |offset: f32| {
        egui::pos2(
            if lang.arabic() {
                rect.right() - offset
            } else {
                rect.left() + offset
            },
            rect.center().y,
        )
    };
    let font = symbol_font(ui);
    if let Some(font) = &font {
        let pos = if compact { rect.center() } else { anchor(23.0) };
        ui.painter()
            .text(pos, Align2::CENTER_CENTER, page.glyph(), font.clone(), ink);
    }
    if !compact {
        ui.painter().text(
            anchor(if font.is_some() { 45.0 } else { 12.0 }),
            Align2([lang.align(), Align::Center]),
            &label,
            FontId::proportional(15.0),
            ink,
        );
    }
    response.on_hover_text(label).clicked()
}

const DISK_REFRESH: Duration = Duration::from_secs(5);

#[derive(PartialEq, Eq)]
struct DiskPaths {
    output: PathBuf,
    archive: Option<PathBuf>,
}

#[derive(Default)]
pub struct DiskUsage {
    paths: Option<DiskPaths>,
    updated: Option<Instant>,
    sample: Option<Reading>,
}

impl DiskUsage {
    fn refresh(
        &mut self,
        paths: Option<DiskPaths>,
        now: Instant,
        read: impl FnOnce(&Path, Option<&Path>) -> std::io::Result<Reading>,
    ) -> bool {
        if self.paths == paths
            && self
                .updated
                .is_none_or(|updated| now - updated < DISK_REFRESH)
        {
            return false;
        }
        self.sample = paths
            .as_ref()
            .and_then(|paths| read(&paths.output, paths.archive.as_deref()).ok());
        self.updated = paths.as_ref().map(|_| now);
        self.paths = paths;
        true
    }

    fn show(&self, ui: &mut Ui, lang: Language) {
        if self.paths.is_none() {
            return;
        }
        ui.with_layout(Layout::top_down(lang.align()), |ui| {
            ui.strong(lang.text("Destination volume", "وحدة تخزين الوجهة"));
            let Some(sample) = &self.sample else {
                ui.weak(lang.text("Space unavailable", "تعذّر قراءة المساحة"));
                return;
            };
            ui.add(egui::Label::new(&sample.destination.label).truncate())
                .on_hover_text(&sample.destination.label);
            let fraction = 1.0 - sample.free as f32 / sample.total.max(1) as f32;
            ui.add(
                egui::ProgressBar::new(fraction.clamp(0.0, 1.0))
                    .desired_height(5.0)
                    .fill(ui.visuals().hyperlink_color),
            );
            let space = format!("{} / {}", bytes(sample.free), bytes(sample.total));
            let label = lang.text("Free", "المتاح");
            let free = if lang.arabic() {
                format!("{space}   {label}")
            } else {
                format!("{label}   {space}")
            };
            ui.label(RichText::new(free).size(12.5).weak());
            if let Some(source) = &sample.source {
                let label = lang.text("Source volume", "وحدة تخزين المصدر");
                let text = if lang.arabic() {
                    format!("{}   {label}", source.label)
                } else {
                    format!("{label}   {}", source.label)
                };
                ui.add(egui::Label::new(RichText::new(&text).weak()).truncate())
                    .on_hover_text(text);
            }
        });
    }
}

impl App {
    fn disk_paths(&self) -> Option<DiskPaths> {
        let fields = |archive: &str, output: &str| {
            (!output.trim().is_empty()).then(|| DiskPaths {
                output: output.trim().into(),
                archive: (!archive.trim().is_empty()).then(|| archive.trim().into()),
            })
        };
        match self.view {
            View::Extract => {
                #[cfg(windows)]
                if self.batch.is_some() {
                    return None;
                }
                if let Some(report) = &self.preflight {
                    return Some(DiskPaths {
                        output: self
                            .completed_output
                            .as_ref()
                            .unwrap_or(&report.output)
                            .clone(),
                        archive: Some(report.archive.clone()),
                    });
                }
                if let Some(output) = &self.operation_output {
                    return Some(DiskPaths {
                        output: output.clone(),
                        archive: Some(self.archive.trim().into()),
                    });
                }
                fields(&self.archive, &self.output)
            }
            View::Resume => self.recovery.as_ref().map(|status| DiskPaths {
                output: status.output.clone(),
                archive: Some(status.archive.clone()),
            }),
            View::Salvage => fields(&self.salvage_archive, &self.salvage_output),
            _ => None,
        }
    }

    pub(crate) fn destination_volume(&self, output: &Path) -> Option<&str> {
        self.disk
            .paths
            .as_ref()
            .filter(|paths| paths.output == output)
            .and(self.disk.sample.as_ref())
            .map(|reading| reading.destination.label.as_str())
    }

    pub fn refresh_disk(&mut self, ctx: &egui::Context) {
        let paths = self.disk_paths();
        let now = Instant::now();
        if self.disk.refresh(paths, now, volume::read) {
            ctx.request_repaint();
        }
        if let Some(updated) = self.disk.updated {
            ctx.request_repaint_after(DISK_REFRESH.saturating_sub(now - updated));
        }
    }

    pub fn disk_in_content(ctx: &egui::Context) -> bool {
        let size = ctx.content_rect().size();
        size.x < 900.0 || size.y < 730.0
    }

    pub fn show_disk(&mut self, ui: &mut Ui) {
        self.refresh_disk(ui.ctx());
        self.disk.show(ui, self.language);
    }
}

impl App {
    pub fn sidebar(&mut self, ctx: &egui::Context, busy: bool) {
        let lang = self.language;
        let side = if lang.arabic() {
            egui::SidePanel::right("navigation")
        } else {
            egui::SidePanel::left("navigation")
        };
        let frame = egui::Frame::new()
            .fill(ctx.style().visuals.window_fill)
            .inner_margin(10);
        let enabled = !busy;
        #[cfg(windows)]
        let enabled = enabled && !self.queue.exclusive();
        let narrow = ctx.content_rect().width() < 900.0;
        side.exact_width(if narrow { 72.0 } else { 218.0 })
            .resizable(false)
            .frame(frame)
            .show(ctx, |ui| {
                let compact = narrow && symbol_font(ui).is_some();
                if narrow && !compact {
                    ui.set_width(154.0);
                }
                ui.spacing_mut().item_spacing.y = 5.0;
                let height = ui.available_height();
                egui::ScrollArea::vertical()
                    .id_salt("navigation_scroll")
                    .show(ui, |ui| {
                        let bottom = ui.next_widget_position().y + height;
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if let Some(logo) = &self.logo {
                                ui.image((logo.id(), vec2(40.0, 40.0)));
                            }
                            if !compact {
                                ui.label(RichText::new("ArcSafe").size(23.0).strong());
                            }
                        });
                        ui.add_space(16.0);
                        ui.add_enabled_ui(enabled, |ui| {
                            for &page in View::PAGES {
                                if page == View::Settings {
                                    let room = bottom - ui.next_widget_position().y;
                                    if !Self::disk_in_content(ctx) && self.disk_paths().is_some() {
                                        ui.add_space((room - 160.0).max(0.0));
                                        self.show_disk(ui);
                                    } else {
                                        ui.add_space((room - 67.0).max(0.0));
                                    }
                                    ui.separator();
                                } else if !compact && matches!(page, View::Extract | View::Resume) {
                                    if page == View::Resume {
                                        ui.separator();
                                    }
                                    ui.with_layout(Layout::top_down(lang.align()), |ui| {
                                        ui.weak(if page == View::Extract {
                                            lang.text("Workspace", "مساحة العمل")
                                        } else {
                                            lang.text("Archive tools", "أدوات الأرشيف")
                                        });
                                    });
                                }
                                if navigation_item(ui, lang, page, self.view, compact)
                                    && self.view != page
                                {
                                    self.switch_view(page);
                                }
                            }
                        });
                    });
            });
    }

    pub fn toolbar(&mut self, ui: &mut Ui) {
        let lang = self.language;
        ui.horizontal(|ui| {
            if ui.available_width() > 490.0 {
                let (dot, _) = ui.allocate_exact_size(vec2(9.0, 9.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot.center(), 4.0, ui.visuals().hyperlink_color);
                ui.weak(lang.text("Local workspace", "مساحة عمل محلية"));
                ui.small(concat!("v", env!("CARGO_PKG_VERSION")));
            }
            ui.with_layout(lang.opposite_row(), |ui| {
                let theme = if self.settings.theme == Theme::Obsidian {
                    Theme::Light
                } else {
                    Theme::Obsidian
                };
                let name = if theme == Theme::Light {
                    "Light"
                } else {
                    "Obsidian"
                };
                let toggle = match symbol_font(ui) {
                    Some(font) => RichText::new(if theme == Theme::Light {
                        "\u{e706}"
                    } else {
                        "\u{e708}"
                    })
                    .font(font),
                    None => RichText::new(name),
                };
                if ui.button(toggle).on_hover_text(name).clicked()
                    && self.save_settings(
                        ui.ctx(),
                        Settings {
                            theme,
                            ..self.settings
                        },
                    )
                {
                    self.draft_settings.theme = theme;
                }
                let mut language = lang;
                egui::ComboBox::from_id_salt("interface_language")
                    .selected_text(lang.name())
                    .width(104.0)
                    .show_ui(ui, |ui| {
                        for choice in Language::ALL {
                            ui.selectable_value(&mut language, choice, choice.name());
                        }
                    });
                if language != lang {
                    if !self.save_settings(
                        ui.ctx(),
                        Settings {
                            language,
                            ..self.settings
                        },
                    ) {
                        self.language = language;
                    }
                    self.draft_settings.language = language;
                }
            });
        });
        #[cfg(windows)]
        self.updates
            .show(ui, lang, self.messages.is_none() && !self.queue.exclusive());
        ui.separator();
    }

    pub fn page_title(&mut self, ui: &mut Ui, busy: bool) {
        let lang = self.language;
        ui.horizontal_wrapped(|ui| {
            let label = if self.view == View::Extract {
                lang.text("Extract archive", "استخراج الأرشيف")
            } else {
                self.view.label(lang)
            };
            ui.heading(RichText::new(label).size(26.0).strong());
            if self.view == View::Extract
                && !self.archive.is_empty()
                && ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(lang.text("New extraction", "استخراج جديد")),
                    )
                    .clicked()
            {
                self.new_extraction();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    fn reading(destination: &str, source: Option<&str>) -> Reading {
        let volume = |label: &str| volume::Volume::new(label.into(), label.into());
        Reading {
            destination: volume(destination),
            source: source.map(volume),
            free: 64 * 1024 * 1024,
            total: 128 * 1024 * 1024,
        }
    }

    #[test]
    fn destination_refresh_follows_edits_and_the_selected_task() {
        let mut app = App {
            archive: r"R:\archives\sample.zip".into(),
            output: r"R:\out\sample".into(),
            salvage_archive: r"R:\other.zip".into(),
            salvage_output: r"C:\salvage\new".into(),
            ..App::default()
        };
        let now = Instant::now();
        let probe = |output: &Path, archive: Option<&Path>| {
            let sample = match (output.to_str().unwrap(), archive.unwrap().to_str().unwrap()) {
                (r"R:\out\sample", r"R:\archives\sample.zip") => reading("R:", None),
                (r"C:\new\sample", r"R:\archives\sample.zip")
                | (r"C:\salvage\new", r"R:\other.zip") => reading("C:", Some("R:")),
                _ => panic!("Unexpected task paths"),
            };
            Ok(sample)
        };
        assert!(app.disk.refresh(app.disk_paths(), now, probe));
        assert_eq!(app.disk.sample.as_ref().unwrap().destination.label, "R:");
        assert!(app.disk.sample.as_ref().unwrap().source.is_none());
        assert!(
            !app.disk
                .refresh(app.disk_paths(), now, |_, _| unreachable!())
        );

        app.output = r"C:\new\sample".into();
        assert!(app.disk.refresh(app.disk_paths(), now, probe));
        let sample = app.disk.sample.as_ref().unwrap();
        assert_eq!(sample.destination.label, "C:");
        assert_eq!(sample.source.as_ref().unwrap().label, "R:");

        app.view = View::Salvage;
        assert!(app.disk.refresh(app.disk_paths(), now, probe));
        assert!(
            app.disk
                .refresh(app.disk_paths(), now + DISK_REFRESH, |_, _| {
                    Err(io::ErrorKind::NotConnected.into())
                })
        );
        assert!(app.disk.sample.is_none());

        app.view = View::Resume;
        assert!(
            app.disk
                .refresh(app.disk_paths(), now + DISK_REFRESH, |_, _| unreachable!())
        );
        assert!(app.disk.paths.is_none());
    }

    #[test]
    fn destination_meter_renders_with_mirrored_alignment_and_clears_unavailable_space() {
        let now = Instant::now();
        let mut disk = DiskUsage::default();
        let paths = || {
            Some(DiskPaths {
                output: r"R:\out".into(),
                archive: None,
            })
        };
        disk.refresh(paths(), now, |_, _| {
            Ok(reading(
                r"R:\a-long-mounted-volume-name-for-the-sidebar\",
                Some("C:"),
            ))
        });
        let context = egui::Context::default();
        let _logo = crate::appearance::setup(&context, Theme::Obsidian);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(198.0, 230.0));
        let render = |lang: Language, disk: &DiskUsage| {
            context
                .run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| disk.show(ui, lang));
                    },
                )
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Text(text) => Some((
                        text.galley.job.text.clone(),
                        text.galley.rect.translate(text.pos.to_vec2()),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for (language, title) in [
            (Language::English, "Destination volume"),
            (Language::Arabic, "وحدة تخزين الوجهة"),
            (Language::Spanish, "Volumen de destino"),
            (Language::French, "Volume de destination"),
        ] {
            let shapes = render(language, &disk);
            let title = if language.arabic() {
                language.text("Destination volume", title)
            } else {
                Cow::Borrowed(title)
            };
            let (_, rect) = shapes.iter().find(|(text, _)| text == &title).unwrap();
            assert_eq!(rect.center().x > screen.center().x, language.arabic());
            assert!(shapes.iter().any(|(text, _)| text.contains("64.0 MiB")));
            assert!(shapes.iter().any(|(text, _)| text.contains("C:")));
            assert!(shapes.iter().all(|(_, rect)| screen.contains_rect(*rect)));
        }
        disk.refresh(paths(), now + DISK_REFRESH, |_, _| {
            Err(io::ErrorKind::NotConnected.into())
        });
        let shapes = render(Language::English, &disk);
        assert!(shapes.iter().any(|(text, _)| text == "Space unavailable"));
        assert!(
            !shapes
                .iter()
                .any(|(text, _)| text.contains("MiB") || text.contains("R:"))
        );
    }
}
