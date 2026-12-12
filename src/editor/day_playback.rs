//! Reproduce los clips guardados el mismo día sin abrir un proyecto de edición.

use std::collections::BTreeMap;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use eframe::egui::{self, RichText, TextureHandle};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx};

use super::player::Player;
use super::{library, media};
use crate::mf::Mf;
use crate::ui_kit::theme::{button, fmt_count, Kind, BLACK, CONTROL, MUTED, WHITE};

pub(crate) const TITLE: &str = "日付で連続再生";

type Date = (u16, u16, u16);

struct Day {
    label: String,
    paths: Vec<PathBuf>,
}

struct Thumbnails {
    pending: Receiver<Option<egui::ColorImage>>,
    covers: Vec<Option<TextureHandle>>,
}

struct Clip {
    player: Player,
    frame: Option<(u64, TextureHandle)>,
}

pub(crate) struct DayPlayback {
    days: Vec<Day>,
    day: usize,
    next: usize,
    clip: Option<Clip>,
    playing: bool,
    skipped: usize,
    thumbnails: Option<Thumbnails>,
}

impl DayPlayback {
    pub(crate) fn new(root: &Path) -> Self {
        let folders = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path());
        let mut days: BTreeMap<Date, Vec<(u64, PathBuf)>> = BTreeMap::new();
        for dir in std::iter::once(root.to_path_buf()).chain(folders) {
            for path in library::videos_in(&dir) {
                let Ok(meta) = path.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let stamp = meta.last_write_time();
                if let Some(date) = local_date(stamp) {
                    days.entry(date).or_default().push((stamp, path));
                }
            }
        }
        let days = days
            .into_iter()
            .rev()
            .map(|((year, month, day), mut clips)| {
                clips.sort_unstable();
                Day {
                    label: format!("{year}年{month}月{day}日"),
                    paths: clips.into_iter().map(|(_, path)| path).collect(),
                }
            })
            .collect();
        Self {
            days,
            day: 0,
            next: 0,
            clip: None,
            playing: false,
            skipped: 0,
            thumbnails: None,
        }
    }

    fn advance(&mut self, ctx: &egui::Context, playing: bool) {
        self.clip = None;
        let _mf = Mf::init();
        let paths = &self.days[self.day].paths;
        while let Some(path) = paths.get(self.next) {
            self.next += 1;
            if let Some(probe) = media::probe(path).ok().filter(|p| p.duration > 0) {
                let player = Player::open_clip(path.clone(), &probe, ctx.clone());
                if playing {
                    player.play();
                }
                self.clip = Some(Clip {
                    player,
                    frame: None,
                });
                self.playing = playing;
                return;
            }
            self.skipped += 1;
        }
        self.playing = false;
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if let Some(clip) = &self.clip {
            let failed = clip.player.shared.error.lock().unwrap().is_some();
            if failed
                || (self.playing
                    && (!clip.player.playing() || clip.player.pos() >= clip.player.duration))
            {
                self.skipped += usize::from(failed);
                self.advance(&ctx, self.playing);
            }
        }
        if self.days.is_empty() {
            ui.label("保存済みのクリップがありません。");
            return;
        }
        let prior_day = self.day;
        egui::ComboBox::from_id_salt("clip_date")
            .selected_text(&self.days[self.day].label)
            .show_ui(ui, |ui| {
                for (index, day) in self.days.iter().enumerate() {
                    ui.selectable_value(
                        &mut self.day,
                        index,
                        format!("{}（{}件）", day.label, fmt_count(day.paths.len())),
                    );
                }
            });
        let changed_day = self.day != prior_day;
        if changed_day {
            self.clip = None;
            self.playing = false;
            self.next = 0;
            self.skipped = 0;
            self.thumbnails = None;
        }
        let paths = &self.days[self.day].paths;
        let total = paths.len();
        if let Some(clip) = &mut self.clip {
            let title = library::pretty_name(&paths[self.next - 1]);
            ui.add(
                egui::Label::new(format!(
                    "{} / {}　{title}",
                    fmt_count(self.next),
                    fmt_count(total)
                ))
                .truncate(),
            )
            .on_hover_text(title);
            clip.preview(ui);
        } else {
            let status = if self.next == 0 {
                format!("{}件のクリップ", fmt_count(total))
            } else {
                "連続再生が終了しました。".into()
            };
            ui.label(RichText::new(status).color(MUTED));
        }
        if self.skipped > 0 {
            ui.label(
                RichText::new(format!(
                    "再生できなかったクリップ：{}件",
                    fmt_count(self.skipped)
                ))
                .color(MUTED),
            );
        }
        ui.horizontal(|ui| {
            if let Some(clip) = &self.clip {
                let label = if self.playing {
                    "一時停止"
                } else {
                    "再開"
                };
                if button(ui, label, Kind::Primary).clicked() {
                    self.playing = !self.playing;
                    if self.playing {
                        clip.player.play();
                    } else {
                        clip.player.pause();
                    }
                }
                if button(ui, "次へ", Kind::Secondary).clicked() {
                    self.advance(&ctx, self.playing);
                }
            } else if button(ui, "連続再生", Kind::Primary).clicked() {
                self.next = 0;
                self.skipped = 0;
                self.advance(&ctx, true);
            }
        });
        let paths = &self.days[self.day].paths;
        let thumbnails = self
            .thumbnails
            .get_or_insert_with(|| Thumbnails::new(paths.clone(), ctx.clone()));
        thumbnails.show(ui, paths, changed_day);

        if self.playing {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}

impl Thumbnails {
    fn new(paths: Vec<PathBuf>, ctx: egui::Context) -> Self {
        let (tx, pending) = mpsc::sync_channel(2);
        std::thread::spawn(move || {
            let _mf = Mf::init();
            for path in paths {
                let cover = media::probe(&path)
                    .ok()
                    .and_then(|probe| library::cover_image(&path, &probe));
                if tx.send(cover).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Self {
            pending,
            covers: Vec::new(),
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, paths: &[PathBuf], reset_scroll: bool) {
        self.covers.extend(self.pending.try_iter().map(|cover| {
            cover.map(|image| {
                ui.ctx()
                    .load_texture("day_cover", image, egui::TextureOptions::LINEAR)
            })
        }));

        let width = 132.0_f32.min(ui.available_width());
        let height = width * 9.0 / 16.0;
        let gap = ui.spacing().item_spacing.x;
        let columns = (((ui.available_width() + gap) / (width + gap)).floor() as usize).max(1);
        let caption_height = ui.text_style_height(&egui::TextStyle::Small);
        let row_height = height + caption_height + 4.0;
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("day_covers")
            .max_height(222.0)
            .auto_shrink([false, true]);
        if reset_scroll {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show_rows(ui, row_height, paths.len().div_ceil(columns), |ui, rows| {
            for row in rows {
                ui.horizontal_top(|ui| {
                    let start = row * columns;
                    let end = (start + columns).min(paths.len());
                    for (offset, path) in paths[start..end].iter().enumerate() {
                        ui.allocate_ui_with_layout(
                            egui::vec2(width, row_height),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_width(width);
                                ui.spacing_mut().item_spacing.y = 4.0;
                                let title = library::pretty_name(path);
                                let (rect, response) = ui.allocate_exact_size(
                                    egui::vec2(width, height),
                                    egui::Sense::hover(),
                                );
                                let cover = self.covers.get(start + offset);
                                if let Some(Some(texture)) = cover {
                                    paint_frame(ui, rect, texture);
                                } else {
                                    ui.painter().rect_filled(rect, 4.0, CONTROL);
                                    ui.painter().text(
                                        rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        if cover.is_some() {
                                            "プレビューなし"
                                        } else {
                                            "読み込み中…"
                                        },
                                        egui::TextStyle::Small.resolve(ui.style()),
                                        MUTED,
                                    );
                                }
                                response.on_hover_text(&title);
                                ui.add(egui::Label::new(RichText::new(&title).small()).truncate())
                                    .on_hover_text(title);
                            },
                        );
                    }
                });
            }
        });
    }
}

impl Clip {
    fn preview(&mut self, ui: &mut egui::Ui) {
        let generation = self.player.shared.gen.load(Ordering::Relaxed);
        if self
            .frame
            .as_ref()
            .is_none_or(|(current, _)| *current != generation)
        {
            if let Some(image) = self.player.shared.frame.lock().unwrap().clone() {
                let image = egui::ImageData::Color(image);
                if let Some((current, texture)) = &mut self.frame {
                    texture.set(image, egui::TextureOptions::LINEAR);
                    *current = generation;
                } else {
                    self.frame = Some((
                        generation,
                        ui.ctx()
                            .load_texture("day_clip", image, egui::TextureOptions::LINEAR),
                    ));
                }
            }
        }
        let size = egui::vec2(
            ui.available_width(),
            (ui.ctx().screen_rect().height() * 0.42).min(320.0),
        );
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        if let Some((_, texture)) = &self.frame {
            paint_frame(ui, rect, texture);
        } else {
            ui.painter().rect_filled(rect, 0.0, BLACK);
        }
    }
}

fn paint_frame(ui: &egui::Ui, rect: egui::Rect, texture: &TextureHandle) {
    ui.painter().rect_filled(rect, 0.0, BLACK);
    let original = texture.size_vec2();
    let scale = (rect.width() / original.x).min(rect.height() / original.y);
    let image = egui::Rect::from_center_size(rect.center(), original * scale);
    ui.painter().image(
        texture.id(),
        image,
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        WHITE,
    );
}

fn local_date(stamp: u64) -> Option<Date> {
    let file = FILETIME {
        dwLowDateTime: stamp as u32,
        dwHighDateTime: (stamp >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&file, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTimeEx(None, &utc, &mut local).ok()?;
    }
    Some((local.wYear, local.wMonth, local.wDay))
}
