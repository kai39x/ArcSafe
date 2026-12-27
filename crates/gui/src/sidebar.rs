use crate::{App, Language, Settings, Theme, View, bytes};
use eframe::egui::{self, Align, Align2, FontId, Layout, RichText, Ui, vec2};
use std::{borrow::Cow, time::Instant};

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

#[derive(Default)]
pub struct DiskUsage {
    updated: Option<Instant>,
    sample: Option<(String, u64, u64)>,
}

impl DiskUsage {
    fn show(&mut self, ui: &mut Ui, lang: Language) {
        if self.updated.is_none_or(|t| t.elapsed().as_secs() >= 5) {
            self.updated = Some(Instant::now());
            let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "/".into());
            let root = if cfg!(windows) {
                format!("{drive}\\")
            } else {
                drive.clone()
            };
            self.sample = fs2::statvfs(root)
                .ok()
                .map(|s| (drive, s.available_space(), s.total_space()));
        }
        if let Some((name, free, total)) = &self.sample {
            ui.strong(format!(
                "{} ({name})",
                if cfg!(windows) {
                    "Windows"
                } else {
                    std::env::consts::OS
                }
            ));
            let fraction = 1.0 - *free as f32 / (*total).max(1) as f32;
            ui.add(
                egui::ProgressBar::new(fraction)
                    .desired_height(5.0)
                    .fill(ui.visuals().hyperlink_color),
            );
            let space = format!("{} / {}", bytes(*free), bytes(*total));
            let label = lang.text("Free", "المتاح");
            ui.label(
                RichText::new(if lang.arabic() {
                    format!("{space}   {label}")
                } else {
                    format!("{label}   {space}")
                })
                .size(12.5)
                .weak(),
            );
        }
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
                                    if !compact && room > 150.0 {
                                        ui.add_space(room - 126.0);
                                        ui.with_layout(Layout::top_down(lang.align()), |ui| {
                                            self.disk.show(ui, lang)
                                        });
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
