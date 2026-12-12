//! Reproduce los clips guardados el mismo día sin abrir un proyecto de edición.

use std::collections::BTreeMap;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use eframe::egui::{self, RichText, TextureHandle};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx};

use super::library::{self, Loader};
use super::player::Player;
use crate::ui_kit::theme::{
    button, fmt_count, modal, modal_body, modal_footer, Kind, BLACK, MUTED, WHITE,
};

type Date = (u16, u16, u16);

struct Day {
    label: String,
    paths: Vec<PathBuf>,
}

struct Clip {
    player: Player,
    frame: Option<(u64, TextureHandle)>,
}

pub(super) struct DayPlayback {
    days: Vec<Day>,
    day: usize,
    next: usize,
    clip: Option<Clip>,
    playing: bool,
    skipped: usize,
}

impl DayPlayback {
    pub(super) fn new(root: &Path) -> Self {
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
        }
    }

    fn advance(&mut self, ctx: &egui::Context, loader: &Loader, playing: bool) {
        self.clip = None;
        let paths = &self.days[self.day].paths;
        while let Some(path) = paths.get(self.next) {
            self.next += 1;
            if let Some(probe) = loader.probe(path).filter(|p| p.duration > 0) {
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

    pub(super) fn show(&mut self, ctx: &egui::Context, loader: &Loader) -> bool {
        if let Some(clip) = &self.clip {
            let failed = clip.player.shared.error.lock().unwrap().is_some();
            if failed
                || (self.playing
                    && (!clip.player.playing() || clip.player.pos() >= clip.player.duration))
            {
                self.skipped += usize::from(failed);
                self.advance(ctx, loader, true);
            }
        }
        let closed = modal(
            ctx,
            "day_playback",
            "日付で連続再生",
            "",
            600.0,
            |ui| {
                modal_body(ui, |ui| {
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
                    if self.day != prior_day {
                        self.clip = None;
                        self.playing = false;
                        self.next = 0;
                        self.skipped = 0;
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
                });
                if self.days.is_empty() {
                    return;
                }
                modal_footer(ui, |ui| {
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
                            self.advance(ctx, loader, self.playing);
                        }
                    } else if button(ui, "連続再生", Kind::Primary).clicked() {
                        self.next = 0;
                        self.skipped = 0;
                        self.advance(ctx, loader, true);
                    }
                });
            },
        );
        if self.playing && !closed {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        closed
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
        ui.painter().rect_filled(rect, 0.0, BLACK);
        if let Some((_, texture)) = &self.frame {
            let original = texture.size_vec2();
            let scale = (size.x / original.x).min(size.y / original.y);
            let image = egui::Rect::from_center_size(rect.center(), original * scale);
            ui.painter().image(
                texture.id(),
                image,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                WHITE,
            );
        }
    }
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
