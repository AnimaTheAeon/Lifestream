//! Every menu page.

use eframe::egui::{self, Align, Color32, Layout, RichText};

use super::theme::{self as ff, BAD, GOOD, LABEL, TEXT, TEXT_DIM, WARN};
use super::widgets::{self as w, field, page_title, rate, row, section, toggle};
use super::{dim, open_path, App, Filter, Page, Sort};
use crate::core::{human_bytes, human_eta, human_rate, Cmd, TorrentView};
use crate::settings::{Feed, RssRule, SeedAction, SeederDisplay};

const BLUE: (Color32, Color32) = (Color32::from_rgb(30, 110, 230), Color32::from_rgb(140, 230, 255));
const GREEN: (Color32, Color32) = (Color32::from_rgb(30, 154, 70), Color32::from_rgb(160, 240, 176));
const GREY: (Color32, Color32) = (Color32::from_rgb(90, 94, 120), Color32::from_rgb(164, 168, 192));

fn status_of(t: &TorrentView, held: bool) -> (&'static str, Color32) {
    let i = &t.info;
    if held && !i.paused {
        return ("HELD", WARN());
    }
    if !i.error.is_empty() {
        return ("ERROR", BAD());
    }
    if i.moving {
        return ("MOVING", WARN());
    }
    if i.paused && t.stopped {
        return ("STOPPED", BAD());
    }
    if i.paused {
        return if i.auto_managed { ("QUEUED", TEXT_DIM()) } else { ("PAUSED", WARN()) };
    }
    match i.state {
        0 => ("CHECKING", WARN()),
        1 => ("FINDING INFO", LABEL()),
        2 => ("DOWNLOADING", GOOD()),
        _ => ("SEEDING", GOOD()),
    }
}

impl App {
    // ===================================================================== Torrents

    fn filter_matches(&self, t: &TorrentView) -> bool {
        match self.filter {
            Filter::All => true,
            Filter::Downloading => t.info.state <= 2 && !t.info.paused,
            Filter::Finished => t.info.state >= 3,
            Filter::Paused => t.info.paused,
        }
    }

    pub(super) fn page_torrents(&mut self, ui: &mut egui::Ui) {
        let paused_all = self.snap.user_paused;
        ui.horizontal(|ui| {
            ff::title(ui, "Torrents", 26.0, TEXT());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("+ Add").strong()).min_size(egui::vec2(84.0, 26.0))).clicked() {
                    self.add.error = None;
                    self.add_open = true;
                }
                let turtle = self.snap.turtle_active;
                if ui
                    .button(RichText::new(if turtle { "TURTLE: ON" } else { "TURTLE: OFF" }).color(if turtle { WARN() } else { TEXT() }).strong())
                    .on_hover_text("Switch to your slower turtle limits (set in Settings).")
                    .clicked()
                {
                    self.core.send(Cmd::SetTurtle(!turtle));
                }
                if !self.snap.torrents.is_empty()
                    && ui
                        .button("Remove all…")
                        .on_hover_text("Take every torrent off the list in one go. Their files stay where they are.")
                        .clicked()
                {
                    self.confirm_remove_all = true;
                }
                let (label, color) = if paused_all { ("ALL: PAUSED", WARN()) } else { ("ALL: RUNNING", GOOD()) };
                if ui
                    .button(RichText::new(label).color(color).strong())
                    .on_hover_text("Pause or resume every torrent at once.")
                    .clicked()
                {
                    self.core.send(if paused_all { Cmd::ResumeAll } else { Cmd::PauseAll });
                }
            });
        });
        let opener = if ff::is_green() {
            // Xbox easter egg.
            "Downloading now. No Gold membership required, and no red rings."
        } else if ff::is_glass() {
            "Your downloads."
        } else {
            "Your party of downloads."
        };
        ui.label(dim(opener))
            .on_hover_text("Click a torrent's icon for its files and details. In queue order, drag a download up or down to reorder it.");

        if self.snap.kill_hold {
            ui.add_space(4.0);
            ff::window(ui, |ui| {
                ui.set_width(ui.available_width());
                ff::title(ui, "Kill switch is holding everything", 16.0, WARN());
                ui.add(egui::Label::new(RichText::new(&self.snap.kill_reason).color(TEXT())).wrap());
                if ui.button("Go to Connection").clicked() {
                    self.page = Page::Connection;
                    self.menu_touched = true;
                }
            });
        }

        let ts = &self.snap.torrents;
        let n_dl = ts.iter().filter(|t| t.info.state <= 2 && !t.info.paused).count();
        let n_done = ts.iter().filter(|t| t.info.state >= 3).count();
        let n_paused = ts.iter().filter(|t| t.info.paused).count();
        let shown: Vec<String> = ts.iter().filter(|t| self.filter_matches(t)).map(|t| t.info.hash.clone()).collect();
        ui.add_space(6.0);
        let mut sort_wrapped = false;
        ui.horizontal_wrapped(|ui| {
            // Tick everything shown (pick Finished first to clear out completed ones).
            let all = !shown.is_empty() && shown.iter().all(|h| self.selected.contains(h));
            let mut tick = all;
            if ui
                .add_enabled(!shown.is_empty(), egui::Checkbox::without_text(&mut tick))
                .on_hover_text(if all { "Clear selection" } else { "Select all shown" })
                .changed()
            {
                if tick {
                    self.selected.extend(shown.iter().cloned());
                } else {
                    self.selected.clear();
                }
            }
            for (f, label) in [
                (Filter::All, format!("All {}", ts.len())),
                (Filter::Downloading, format!("Downloading {n_dl}")),
                (Filter::Finished, format!("Finished {n_done}")),
                (Filter::Paused, format!("Paused {n_paused}")),
            ] {
                if w::pill(ui, &label, self.filter == f).clicked() {
                    self.filter = f;
                }
            }
            // Too narrow for the sort box on this row (MC360's page pane,
            // small windows): it goes on its own row underneath instead of
            // drawing over the filter pills.
            // Width measured when it was last drawn (first frame: a safe guess).
            let need = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::new("sort-box-width"))).unwrap_or(240.0);
            // (In a wrapping row available_width() is the whole row, so use the cursor.)
            sort_wrapped = ui.max_rect().right() - ui.cursor().left() < need + 12.0;
            if !sort_wrapped {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| sort_box(ui, &mut self.sort));
            }
        });
        if sort_wrapped {
            let row = egui::vec2(ui.available_width(), 26.0);
            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| sort_box(ui, &mut self.sort));
        }
        ff::divider(ui);

        let mut list: Vec<TorrentView> = self
            .snap
            .torrents
            .iter()
            .filter(|t| self.filter_matches(t))
            .cloned()
            .collect();
        match self.sort {
            Sort::Queue => {}
            Sort::Name => list.sort_by_key(|t| t.info.name.to_lowercase()),
            Sort::Health => list.sort_by(|a, b| {
                let r = |t: &TorrentView| t.info.swarm_seeds as f32 / (t.info.swarm_peers.max(0) as f32 + 1.0);
                r(a).partial_cmp(&r(b)).unwrap_or(std::cmp::Ordering::Equal)
            }),
            Sort::DownSpeed => list.sort_by_key(|t| -t.info.dl_rate),
            Sort::Ratio => list.sort_by(|a, b| b.ratio.partial_cmp(&a.ratio).unwrap_or(std::cmp::Ordering::Equal)),
            Sort::Added => list.sort_by_key(|t| -t.info.added_time),
        }

        // Forget ticks on torrents that are gone, then the bulk-action bar.
        let present: std::collections::HashSet<&str> = self.snap.torrents.iter().map(|t| t.info.hash.as_str()).collect();
        self.selected.retain(|h| present.contains(h.as_str()));
        if !self.selected.is_empty() {
            self.selection_bar(ui, &list);
        }
        if list.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(dim(if self.snap.torrents.is_empty() {
                    "Nothing here yet. Press + Add, open a magnet link, or drop a .torrent file on this window."
                } else {
                    "Nothing matches this filter."
                }));
            });
        }

        // Only unfinished torrents have a queue spot; reorder them in queue view.
        let can_reorder = self.sort == Sort::Queue;
        if !can_reorder {
            self.drag_row = None;
        }
        egui::ScrollArea::vertical()
            .id_salt("torrents")
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR | egui::scroll_area::ScrollSource::MOUSE_WHEEL)
            .show(ui, |ui| {
                if list.is_empty() {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| {
                        ff::title(ui, if self.snap.torrents.is_empty() { "No torrents yet" } else { "Nothing here" }, 20.0, TEXT_DIM());
                        ui.label(dim("Add a magnet link or a .torrent file, or drop one onto this window."));
                    });
                }
                // (hash, queue position, row rect) for each draggable row.
                let mut slots: Vec<(String, i32, egui::Rect)> = Vec::new();
                let mut dropped = false;

                // Slide animation: when the order changes, each row starts where
                // it was drawn last frame and eases into its new spot.
                const SLIDE_SECS: f64 = 0.3;
                let now = ui.input(|i| i.time);
                let top0 = ui.cursor().top();
                let order: Vec<String> = list.iter().map(|t| t.info.hash.clone()).collect();
                let reordered = order != self.row_order;
                let mut new_y = std::collections::HashMap::new();
                let mut animating = false;

                for t in &list {
                    let h = t.info.hash.clone();
                    let y = ui.cursor().top() - top0;
                    if reordered && !self.settings.reduce_motion {
                        if let Some(prev) = self.row_y.get(&h) {
                            let off = prev - y;
                            if off.abs() > 1.0 {
                                self.row_anim.insert(h.clone(), (off, now));
                            }
                        }
                    }
                    let mut off = 0.0;
                    if let Some(&(off0, t0)) = self.row_anim.get(&h) {
                        let k = ((now - t0) / SLIDE_SECS).clamp(0.0, 1.0) as f32;
                        if k >= 1.0 {
                            self.row_anim.remove(&h);
                        } else {
                            off = off0 * (1.0 - k).powi(3); // ease out
                            animating = true;
                        }
                    }
                    new_y.insert(h, y + off);
                    let shift = egui::emath::TSTransform::from_translation(egui::vec2(0.0, off));
                    ui.with_visual_transform(shift, |ui| {
                    if can_reorder && t.info.queue_position >= 0 {
                        let h = &t.info.hash;
                        // The drag area sits under the row's contents, so its
                        // buttons still take clicks and the rest of the row drags.
                        let resp = ui
                            .scope_builder(egui::UiBuilder::new().id_salt(("queue_drag", h)).sense(egui::Sense::drag()), |ui| {
                                self.torrent_row(ui, t);
                            })
                            .response;
                        let rect = resp.rect;
                        if resp.drag_started() {
                            self.drag_row = Some(h.clone());
                            self.drag_live = false;
                            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(rect.min);
                            self.drag_grab = origin - rect.min;
                        }
                        if resp.drag_stopped() && self.drag_row.as_deref() == Some(h.as_str()) {
                            dropped = true;
                        }
                        slots.push((h.clone(), t.info.queue_position, rect));
                    } else {
                        self.torrent_row(ui, t);
                    }
                    });
                }
                self.row_order = order;
                self.row_y = new_y;
                if animating {
                    ui.ctx().request_repaint();
                }
                self.queue_drag(ui, &slots, dropped, top0);
            });
    }

    /// Paints the drop marker while a row is dragged and moves it on release.
    fn queue_drag(&mut self, ui: &mut egui::Ui, slots: &[(String, i32, egui::Rect)], dropped: bool, top0: f32) {
        let Some(hash) = self.drag_row.clone() else { return };
        let Some(from) = slots.iter().find(|s| s.0 == hash).map(|s| (s.1, s.2)) else {
            self.drag_row = None;
            return;
        };
        let Some(pointer) = ui.ctx().pointer_latest_pos() else { return };

        // Pressing a button on the row isn't a drag: wait until the mouse
        // has actually moved a few pixels before showing anything.
        if !self.drag_live {
            let moved = ui.input(|i| i.pointer.press_origin().map(|o| o.distance(pointer) > 6.0).unwrap_or(false));
            if dropped || !moved {
                if dropped {
                    self.drag_row = None;
                }
                return;
            }
            self.drag_live = true;
        }

        // Drop before the first row whose middle is below the pointer.
        let before = slots.iter().position(|s| pointer.y < s.2.center().y);
        let (target, line_y) = match before {
            Some(i) => {
                let (_, pos, rect) = &slots[i];
                let pos = if from.0 < *pos { pos - 1 } else { *pos };
                (pos, rect.top() - 6.0)
            }
            None => {
                let (_, pos, rect) = slots.last().unwrap();
                (*pos, rect.bottom() + 6.0)
            }
        };

        if dropped {
            self.drag_row = None;
            self.drag_live = false;
            if target != from.0 {
                self.core.send(Cmd::QueueSet(hash.clone(), target));
                // The dropped row glides in from where the ghost was.
                self.row_y.insert(hash.clone(), pointer.y - self.drag_grab.y - top0);
                // Show the new order right away; the next update confirms it.
                let torrents = &mut self.snap.torrents;
                if let Some(src) = torrents.iter().position(|t| t.info.hash == hash) {
                    let moved = torrents.remove(src);
                    let dest = match before {
                        Some(i) => torrents.iter().position(|t| t.info.hash == slots[i].0).unwrap_or(torrents.len()),
                        None => torrents.iter().position(|t| t.info.hash == slots.last().unwrap().0).map(|p| p + 1).unwrap_or(torrents.len()),
                    };
                    torrents.insert(dest, moved);
                }
            }
            return;
        }

        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        let accent = ff::pal().accent;
        let p = ui.painter();
        // Leave a faded gap where the row was; a ghost copy follows the mouse.
        p.rect_filled(from.1, 4.0, egui::Color32::from_black_alpha(120));
        if target != from.0 {
            let clip = ui.clip_rect();
            let line_y = line_y.clamp(clip.top() + 3.0, clip.bottom() - 3.0);
            let x0 = from.1.left();
            let x1 = from.1.right();
            p.line_segment([egui::pos2(x0, line_y), egui::pos2(x1, line_y)], egui::Stroke::new(3.0, accent));
            p.circle_filled(egui::pos2(x0, line_y), 5.0, accent);
            p.circle_filled(egui::pos2(x1, line_y), 5.0, accent);
        }

        // Scroll when dragging near the top or bottom edge.
        let clip = ui.clip_rect();
        let edge = 50.0;
        let dy = if pointer.y < clip.top() + edge {
            (clip.top() + edge - pointer.y).min(edge) * 0.3
        } else if pointer.y > clip.bottom() - edge {
            -((pointer.y - (clip.bottom() - edge)).min(edge) * 0.3)
        } else {
            0.0
        };
        if dy != 0.0 {
            ui.scroll_with_delta(egui::vec2(0.0, dy));
        }
        self.drag_ghost(ui.ctx(), &hash, from.1, pointer);
        ui.ctx().request_repaint();
    }

    /// A see-through copy of the dragged row, floating with the mouse.
    fn drag_ghost(&mut self, ctx: &egui::Context, hash: &str, row: egui::Rect, pointer: egui::Pos2) {
        let Some(t) = self.snap.torrents.iter().find(|t| t.info.hash == hash).cloned() else { return };
        let margin = 8.0;
        let at = pointer - self.drag_grab - egui::vec2(margin, margin);
        let accent = ff::pal().accent;
        egui::Area::new(egui::Id::new("queue_drag_ghost"))
            .order(egui::Order::Tooltip)
            .fixed_pos(at)
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_opacity(0.9);
                egui::Frame::new()
                    .fill(ui.visuals().window_fill)
                    .stroke(egui::Stroke::new(2.0, accent))
                    .corner_radius(6.0)
                    .inner_margin(margin)
                    .shadow(egui::epaint::Shadow { offset: [0, 10], blur: 24, spread: 0, color: egui::Color32::from_black_alpha(140) })
                    .show(ui, |ui| {
                        ui.set_width(row.width());
                        ui.set_max_height(row.height());
                        self.torrent_row(ui, &t);
                    });
            });
    }

    /// Draws one torrent and returns its rect.
    fn torrent_row(&mut self, ui: &mut egui::Ui, t: &TorrentView) -> egui::Rect {
        let i = &t.info;
        let held = self.snap.kill_hold || self.snap.user_paused;
        let (status, color) = status_of(t, held);
        let letter: String = i.name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
        let active = !i.paused && i.error.is_empty();
        let done = i.state >= 3 && i.error.is_empty();
        ui.add_space(4.0);
        let row = ui.horizontal(|ui| {
            let mut ticked = self.selected.contains(&i.hash);
            if ui.add(egui::Checkbox::without_text(&mut ticked)).on_hover_text("Select for bulk actions").changed() {
                if ticked {
                    self.selected.insert(i.hash.clone());
                } else {
                    self.selected.remove(&i.hash);
                }
            }
            let e = ff::emblem(ui, &letter, 40.0, active)
                .on_hover_text(if done { "Fully downloaded. Click for files and details." } else { "Click for files and details." });
            if done {
                ff::done_check(ui, e.rect);
            }
            if e.clicked() {
                self.popup = Some(i.hash.clone());
                self.popup_tab = 0;
                self.core.send(Cmd::WatchFiles(Some(i.hash.clone())));
            }
            ui.add_space(6.0);
            ui.vertical(|ui| {
                // Line 1: name, status, size and the two buttons. The right side is
                // laid out first, so the name only gets what is left once the status,
                // the PRIVATE tag, the size and both buttons have their real widths.
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let size = egui::vec2(84.0, 24.0);
                        egui::containers::menu::MenuButton::from_button(egui::Button::new("More").min_size(size)).ui(ui, |ui| self.torrent_menu(ui, t));
                        // One button that does the obvious thing for this torrent's state.
                        let queued = i.paused && i.auto_managed && i.error.is_empty();
                        let (label, tip, cmd) = if queued {
                            ("Start now", "Waiting its turn in the queue. Start it now anyway.", Cmd::ForceStart(i.hash.clone()))
                        } else if i.paused {
                            ("Resume", "Pick up where it left off.", Cmd::Resume(i.hash.clone()))
                        } else {
                            ("Pause", "Pause this torrent.", Cmd::Pause(i.hash.clone()))
                        };
                        if ui.add(egui::Button::new(label).min_size(size)).on_hover_text(tip).clicked() {
                            self.core.send(cmd);
                        }
                        ui.label(dim(&human_bytes(i.total_wanted)));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let gap = ui.spacing().item_spacing.x;
                            let width_of = |ui: &egui::Ui, text: &str, px: f32| ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(px), Color32::WHITE).size().x;
                            let status_w = width_of(ui, status, 12.0) + 2.0;
                            let tag_w = if i.is_private { width_of(ui, "PRIVATE", 11.0) + 16.0 + gap } else { 0.0 };
                            let avail = ui.available_width();
                            let roomy = avail - status_w - tag_w - gap * 2.0 - 6.0 >= 90.0;
                            if roomy {
                                ui.scope(|ui| {
                                    ui.set_max_width(avail - status_w - tag_w - gap * 2.0 - 6.0);
                                    ui.add(egui::Label::new(RichText::new(&i.name).color(TEXT()).size(16.0).strong()).truncate()).on_hover_text(&i.name);
                                });
                                ui.add_space(6.0);
                                ff::title(ui, status, 12.0, color);
                                if i.is_private {
                                    ff::tag(ui, "PRIVATE", WARN()).on_hover_text("From a private tracker: it only talks to its own tracker.");
                                }
                            } else {
                                // Too narrow for everything: keep a short piece of the name, then
                                // squeeze the status into what is left so nothing overlaps the size.
                                ui.scope(|ui| {
                                    ui.set_max_width(60.0_f32.min((avail - gap).max(20.0)));
                                    ui.add(egui::Label::new(RichText::new(&i.name).color(TEXT()).size(16.0).strong()).truncate()).on_hover_text(&i.name);
                                });
                                let left = (ui.available_width() - gap).max(0.0);
                                if left > 24.0 {
                                    ui.scope(|ui| {
                                        ui.set_max_width(left);
                                        ui.add(egui::Label::new(RichText::new(status).color(color).size(12.0)).truncate()).on_hover_text(status);
                                    });
                                }
                            }
                        });
                    });
                });
                // Line 2: progress, then speed / time left / seeders.
                ui.horizontal(|ui| {
                    let colors = if i.paused { GREY } else if done { GREEN } else { BLUE };
                    let bw = (ui.available_width() * 0.42).clamp(90.0, 360.0);
                    ff::stat_bar(ui, i.progress, bw, colors.0, colors.1);
                    ui.label(RichText::new(format!("{:.0}%", i.progress * 100.0)).color(TEXT()).strong());
                    let mut bits: Vec<String> = Vec::new();
                    if !i.error.is_empty() {
                        ui.colored_label(BAD(), &i.error);
                    } else if !i.paused && !held {
                        if done {
                            bits.push(format!("Up {}", human_rate(i.ul_rate as i64)));
                            bits.push(format!("Ratio {:.2}", t.ratio));
                        } else {
                            bits.push(format!("Down {}", human_rate(i.dl_rate as i64)));
                            if let Some(eta) = t.eta_secs {
                                bits.push(format!("{} left", human_eta(eta)));
                            }
                        }
                    } else if done {
                        bits.push(format!("Ratio {:.2}", t.ratio));
                    }
                    let disp = self.settings.seeder_display;
                    let fmt = |c: i32, s: i32| match disp {
                        SeederDisplay::Both => format!("{c} ({})", s.max(0)),
                        SeederDisplay::Connected => c.to_string(),
                        SeederDisplay::Swarm => s.max(0).to_string(),
                    };
                    if !i.paused {
                        bits.push(format!("S {}  L {}", fmt(i.num_seeds, i.swarm_seeds), fmt(i.num_peers, i.swarm_peers)));
                    }
                    if !bits.is_empty() {
                        ui.label(dim(&bits.join("  ·  "))).on_hover_text("S = seeders, L = leechers: connected (in the whole swarm)");
                    }
                });
            });
        });
        row.response.context_menu(|ui| self.torrent_menu(ui, t));
        ui.add_space(2.0);
        ff::divider(ui);
        row.response.rect
    }

    /// Tick boxes for bulk actions: select all / finished / none, and the
    /// same actions as a torrent's More menu, for every ticked torrent.
    fn selection_bar(&mut self, ui: &mut egui::Ui, list: &[TorrentView]) {
        ui.horizontal(|ui| {
            let n = self.selected.len();
            if n > 0 {
                ui.label(RichText::new(format!("{n} selected")).color(TEXT()).strong());
            }
            let finished: Vec<String> = list.iter().filter(|t| t.info.state >= 3 && t.info.error.is_empty()).map(|t| t.info.hash.clone()).collect();
            if !finished.is_empty()
                && ui
                    .button(format!("Select finished ({})", finished.len()))
                    .on_hover_text("Tick every torrent that's fully downloaded (green check).")
                    .clicked()
            {
                self.selected = finished.into_iter().collect();
            }
            if n > 0 {
                if ui.button("Clear").clicked() {
                    self.selected.clear();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let size = egui::vec2(96.0, 24.0);
                    if ui.add(egui::Button::new(RichText::new(format!("Remove {n}…")).color(BAD())).min_size(size)).clicked() {
                        let hashes: Vec<String> = self.selected.iter().cloned().collect();
                        self.confirm_remove = Some((hashes, format!("{n} torrents")));
                    }
                    egui::containers::menu::MenuButton::from_button(egui::Button::new("Actions").min_size(size))
                        .ui(ui, |ui| self.bulk_menu(ui));
                });
            }
        });
        ff::divider(ui);
    }

    /// The More menu's actions, for every ticked torrent.
    fn bulk_menu(&mut self, ui: &mut egui::Ui) {
        let hashes: Vec<String> = self.selected.iter().cloned().collect();
        let picked: Vec<TorrentView> = self.snap.torrents.iter().filter(|t| self.selected.contains(&t.info.hash)).cloned().collect();
        let adv = self.settings.advanced_mode;
        let each = |s: &mut Self, f: &dyn Fn(String) -> Cmd| {
            for h in &hashes {
                s.core.send(f(h.clone()));
            }
        };
        if ui.button("Start").clicked() {
            each(self, &|h| Cmd::Resume(h));
            ui.close();
        }
        if ui.button("Pause").clicked() {
            each(self, &|h| Cmd::Pause(h));
            ui.close();
        }
        ui.separator();
        if ui.button("Open folders").clicked() {
            let mut seen = std::collections::HashSet::new();
            for t in &picked {
                if seen.insert(t.info.save_path.clone()) {
                    open_path(&t.info.save_path);
                }
            }
            ui.close();
        }
        if ui.button("Copy magnet links").clicked() {
            self.core.send(Cmd::CopyMagnets(hashes.clone()));
            ui.close();
        }
        ui.separator();
        if ui.button("Download in order: ON").on_hover_text("Grabs pieces start to finish so you can watch while it downloads.").clicked() {
            each(self, &|h| Cmd::Sequential(h, true));
            ui.close();
        }
        if ui.button("Download in order: OFF").clicked() {
            each(self, &|h| Cmd::Sequential(h, false));
            ui.close();
        }
        if ui.button("First and last pieces first").clicked() {
            each(self, &|h| Cmd::FirstLast(h));
            ui.close();
        }
        if ui.button("Move to top of queue").on_hover_text("Keeps their order among themselves.").clicked() {
            // Last first, so the first ticked one ends up on top.
            let mut queued: Vec<&TorrentView> = picked.iter().collect();
            queued.sort_by_key(|t| t.info.queue_position);
            for t in queued.iter().rev() {
                self.core.send(Cmd::QueueTop(t.info.hash.clone()));
            }
            ui.close();
        }
        if adv {
            if ui.button("Super-seeding: ON").clicked() {
                each(self, &|h| Cmd::SuperSeed(h, true));
                ui.close();
            }
            if ui.button("Super-seeding: OFF").clicked() {
                each(self, &|h| Cmd::SuperSeed(h, false));
                ui.close();
            }
            if ui.button("Check files again").clicked() {
                each(self, &|h| Cmd::Recheck(h));
                ui.close();
            }
        }
        ui.separator();
        if ui.button(RichText::new("Remove…").color(BAD())).clicked() {
            let n = hashes.len();
            self.confirm_remove = Some((hashes.clone(), format!("{n} torrents")));
            ui.close();
        }
    }

    fn torrent_menu(&mut self, ui: &mut egui::Ui, t: &TorrentView) {
        let i = &t.info;
        let h = i.hash.clone();
        let adv = self.settings.advanced_mode;
        if ui.button("Show files").clicked() {
            self.popup = Some(h.clone());
            self.popup_tab = 0;
            self.core.send(Cmd::WatchFiles(Some(h.clone())));
            ui.close();
        }
        if ui.button("Open folder").clicked() {
            open_path(&i.save_path);
            ui.close();
        }
        if ui.button("Copy magnet link").clicked() {
            self.core.send(Cmd::CopyMagnet(h.clone()));
            ui.close();
        }
        ui.separator();
        if ui
            .button(if i.sequential { "Download in order: ON" } else { "Download in order: OFF" })
            .on_hover_text("Grabs pieces start to finish so you can watch a video while it downloads. A bit worse for the swarm.")
            .clicked()
        {
            self.core.send(Cmd::Sequential(h.clone(), !i.sequential));
            ui.close();
        }
        if ui
            .button("First and last pieces first")
            .on_hover_text("Video players often need the end of the file to start playing. This grabs it early.")
            .clicked()
        {
            self.core.send(Cmd::FirstLast(h.clone()));
            ui.close();
        }
        if ui.button("Move to top of queue").clicked() {
            self.core.send(Cmd::QueueTop(h.clone()));
            ui.close();
        }
        if adv {
            if ui
                .button(if i.super_seeding { "Super-seeding: ON" } else { "Super-seeding: OFF" })
                .on_hover_text("For when you're the first seeder: sends each peer a different piece so copies spread faster.")
                .clicked()
            {
                self.core.send(Cmd::SuperSeed(h.clone(), !i.super_seeding));
                ui.close();
            }
            if ui.button("Check files again").on_hover_text("Re-verifies everything on disk.").clicked() {
                self.core.send(Cmd::Recheck(h.clone()));
                ui.close();
            }
        }
        ui.separator();
        if ui.button(RichText::new("Remove…").color(BAD())).clicked() {
            self.confirm_remove = Some((vec![h], i.name.clone()));
            ui.close();
        }
    }

    pub(super) fn remove_dialog(&mut self, ctx: &egui::Context) {
        if self.confirm_remove_all {
            let n = self.snap.torrents.len();
            let mut close = false;
            egui::Area::new(egui::Id::new("remove_all_dialog"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ff::window(ui, |ui| {
                        ui.set_width(420.0);
                        ff::title(ui, "Remove all torrents?", 20.0, TEXT());
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("All {n} come off the list. Their files stay where they are.")).color(TEXT_DIM()),
                            )
                            .wrap(),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                            if ui.button("Remove all").on_hover_text("Finished downloads go to Midgar or Turks, which file them and delete the copies here. Unfinished ones are removed with their files kept.").clicked() {
                                self.core.send(Cmd::RemoveAllKeepFiles);
                                self.selected.clear();
                                self.popup = None;
                                close = true;
                            }
                        });
                    });
                });
            if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.confirm_remove_all = false;
            }
            return;
        }
        let Some((hashes, name)) = self.confirm_remove.clone() else { return };
        let many = hashes.len() > 1;
        let mut close = false;
        egui::Area::new(egui::Id::new("remove_dialog"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ff::window(ui, |ui| {
                    ui.set_width(420.0);
                    ff::title(ui, if many { "Remove torrents?" } else { "Remove torrent?" }, 20.0, TEXT());
                    ui.add(egui::Label::new(RichText::new(&name).color(TEXT_DIM())).wrap());
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new("Finished downloads go to Midgar or Turks: they put them in your library, then delete this copy.").color(TEXT_DIM()).size(12.0)).wrap());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                        let mut remove = None;
                        if ui.button("Remove, keep files").clicked() {
                            remove = Some(false);
                        }
                        if ui.button(RichText::new("Remove and delete files").color(BAD())).clicked() {
                            remove = Some(true);
                        }
                        if let Some(delete_files) = remove {
                            for hash in &hashes {
                                self.core.send(Cmd::Remove { hash: hash.clone(), delete_files, by_user: true });
                                self.selected.remove(hash);
                            }
                            close = true;
                        }
                    });
                });
            });
        if close {
            self.confirm_remove = None;
            if self.popup.as_ref().map(|p| hashes.contains(p)).unwrap_or(false) {
                self.popup = None;
            }
        }
    }

    pub(super) fn files_popup(&mut self, ctx: &egui::Context, main: egui::Rect) {
        let Some(hash) = self.popup.clone() else { return };
        let Some(t) = self.snap.torrents.iter().find(|t| t.info.hash == hash).cloned() else {
            self.popup = None;
            self.core.send(Cmd::WatchFiles(None));
            return;
        };
        let files = if self.snap.files_hash.as_deref() == Some(hash.as_str()) { self.snap.files.clone() } else { Vec::new() };
        let mut close = false;
        let adv = self.settings.advanced_mode;
        egui::Area::new(egui::Id::new("files_popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(main.min + egui::vec2(84.0, 84.0))
            .show(ctx, |ui| {
                ff::window(ui, |ui| {
                    let width = (main.width() - 140.0).clamp(360.0, 620.0);
                    ui.set_width(width);
                    ui.horizontal(|ui| {
                        ui.scope(|ui| {
                            ui.set_max_width(width - 90.0);
                            ui.add(egui::Label::new(RichText::new(&t.info.name).color(TEXT()).size(18.0).strong()).truncate());
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Close").clicked() {
                                close = true;
                            }
                        });
                    });
                    if adv {
                        ui.horizontal(|ui| {
                            for (i, name) in ["Files", "Trackers", "Info"].iter().enumerate() {
                                if w::pill(ui, name, self.popup_tab == i as u8).clicked() {
                                    self.popup_tab = i as u8;
                                }
                            }
                        });
                    }
                    ff::divider(ui);
                    match if adv { self.popup_tab } else { 0 } {
                        0 => self.popup_files(ui, &t, &files),
                        1 => self.popup_trackers(ui, &t),
                        _ => popup_info(ui, &t),
                    }
                });
            });
        if close {
            self.popup = None;
            self.core.send(Cmd::WatchFiles(None));
        }
    }

    fn popup_files(&mut self, ui: &mut egui::Ui, t: &TorrentView, files: &[crate::engine::ffi::FileEntry]) {
        if !t.info.has_metadata {
            ui.label(dim("Still finding the torrent's details from peers. Files show up once that's done."));
            return;
        }
        ui.label(dim(&format!(
            "{} file{} · {} · uncheck to skip, click the priority to change it",
            files.len(),
            if files.len() == 1 { "" } else { "s" },
            human_bytes(t.info.total_wanted)
        )));
        egui::ScrollArea::vertical().id_salt("popup_files").max_height(340.0).show(ui, |ui| {
            for f in files.iter().take(2000) {
                ui.horizontal(|ui| {
                    let mut wanted = f.priority > 0;
                    if ui.checkbox(&mut wanted, "").changed() {
                        self.core.send(Cmd::FilePriority { hash: t.info.hash.clone(), index: f.index, priority: if wanted { 4 } else { 0 } });
                    }
                    let name_w = (ui.available_width() - 250.0).max(100.0);
                    ui.scope(|ui| {
                        ui.set_max_width(name_w);
                        ui.add(egui::Label::new(RichText::new(&f.path).color(if wanted { TEXT() } else { TEXT_DIM() })).truncate())
                            .on_hover_text(&f.path);
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (label, next) = match f.priority {
                            0 => ("Skip", 4),
                            1..=3 => ("Low", 4),
                            4..=5 => ("Normal", 7),
                            _ => ("High", 1),
                        };
                        if ui.small_button(label).on_hover_text("Click to cycle Low → Normal → High").clicked() && f.priority > 0 {
                            self.core.send(Cmd::FilePriority { hash: t.info.hash.clone(), index: f.index, priority: next });
                        }
                        let pct = if f.size > 0 { f.done as f32 / f.size as f32 } else { 1.0 };
                        ui.label(dim(&format!("{:.0}%", pct * 100.0)));
                        ff::stat_bar(ui, pct, 70.0, BLUE.0, BLUE.1);
                        ui.label(dim(&human_bytes(f.size)));
                    });
                });
            }
            if files.len() > 2000 {
                ui.label(dim(&format!("…and {} more", files.len() - 2000)));
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Open folder").clicked() {
                open_path(&t.info.save_path);
            }
        });
    }

    fn popup_trackers(&mut self, ui: &mut egui::Ui, t: &TorrentView) {
        let trackers = self.snap.trackers.clone();
        if trackers.is_empty() {
            ui.label(dim("No trackers. This torrent finds peers through DHT and peer exchange."));
        }
        egui::ScrollArea::vertical().id_salt("popup_trackers").max_height(260.0).show(ui, |ui| {
            for tr in &trackers {
                ui.label(RichText::new(tr).color(TEXT()).monospace());
            }
        });
        if t.info.is_private {
            ui.label(dim("Private torrents can't take extra trackers."));
            return;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.tracker_input).margin(crate::ui::theme::input_margin()).hint_text("udp://tracker.example:1337/announce").desired_width(320.0));
            if ui.button("Add tracker").on_hover_text("Extra trackers can help slow torrents find more peers.").clicked() {
                for line in self.tracker_input.split_whitespace() {
                    self.core.send(Cmd::AddTracker(t.info.hash.clone(), line.to_string()));
                }
                self.tracker_input.clear();
            }
        });
    }

    // ===================================================================== Add

    /// The Add window: a magnet link or a .torrent file, then where to save it.
    pub(super) fn add_dialog(&mut self, ctx: &egui::Context) {
        if !self.add_open {
            return;
        }
        let typing = ctx.egui_wants_keyboard_input();
        if !typing && ctx.input(|i| i.key_pressed(egui::Key::Escape)) && self.picking.is_none() {
            self.add_open = false;
            return;
        }
        let picking = self.picking.is_some();
        let mut close = false;
        let mut add_clicked = false;
        let mut choose_file = false;
        // Dim what's behind so the window reads as the thing to deal with.
        // (Its own area, so it also blocks clicks on what's behind.)
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::new("add_dim")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(140));
        });
        egui::Area::new(egui::Id::new("add_dialog"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ff::window(ui, |ui| {
                    ui.set_width(560.0);
                    ff::title(ui, "Add a torrent", 22.0, TEXT());
                    ui.add_space(6.0);
                    if let Some((_, pv, wanted)) = self.add.preview.as_mut() {
                        ui.horizontal(|ui| {
                            ff::title(ui, &pv.name, 17.0, TEXT());
                            if pv.is_private {
                                ff::tag(ui, "PRIVATE", WARN());
                            }
                        });
                        let picked: i64 = pv.files.iter().zip(wanted.iter()).filter(|(_, w)| **w).map(|(f, _)| f.size).sum();
                        ui.label(dim(&format!("{} files · {} of {} selected", pv.files.len(), human_bytes(picked), human_bytes(pv.total_size))));
                        if pv.files.len() > 1 {
                            ui.horizontal(|ui| {
                                if ui.small_button("All").clicked() {
                                    wanted.iter_mut().for_each(|w| *w = true);
                                }
                                if ui.small_button("None").clicked() {
                                    wanted.iter_mut().for_each(|w| *w = false);
                                }
                            });
                            egui::ScrollArea::vertical().id_salt("add_files").max_height(240.0).show(ui, |ui| {
                                for (f, w) in pv.files.iter().zip(wanted.iter_mut()).take(3000) {
                                    ui.horizontal(|ui| {
                                        ui.checkbox(w, RichText::new(&f.path).color(TEXT()));
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(dim(&human_bytes(f.size))));
                                    });
                                }
                            });
                        }
                    } else {
                        ui.label(dim("Paste a magnet link, or choose a .torrent file. You can also drop .torrent files on the window."));
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let r = ui.add(egui::TextEdit::singleline(&mut self.add.magnet).margin(crate::ui::theme::input_margin()).hint_text("magnet:?xt=urn:btih:…").desired_width(400.0));
                            if self.add.magnet.is_empty() && !r.has_focus() && ui.memory(|m| m.focused().is_none()) {
                                r.request_focus();
                            }
                            if ui.button("Paste").clicked() {
                                if let Ok(t) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                                    self.add.magnet = t.trim().to_string();
                                }
                            }
                        });
                        if !self.add.magnet.trim().is_empty() && !self.add.magnet.trim().starts_with("magnet:") {
                            ui.colored_label(WARN(), "Magnet links start with magnet:");
                        }
                        ui.add_space(4.0);
                        if ui.add_enabled(!picking, egui::Button::new("Choose .torrent file…")).clicked() {
                            choose_file = true;
                        }
                    }
                    if let Some(e) = &self.add.error {
                        ui.colored_label(BAD(), e);
                    }
                    ui.add_space(10.0);
                    let can_add = self.add.preview.is_some() || self.add.magnet.trim().starts_with("magnet:");
                    ui.horizontal(|ui| {
                        let label = if picking { "Choose a folder…" } else { "Add" };
                        let mut text = RichText::new(label).size(18.0).strong();
                        let mut button = egui::Button::new(text.clone()).min_size(egui::vec2(160.0, 38.0));
                        if can_add && !picking {
                            text = text.color(ff::pal().on_accent);
                            button = egui::Button::new(text).fill(ff::pal().accent).min_size(egui::vec2(160.0, 38.0));
                        }
                        if ui
                            .add_enabled(can_add && !picking, button)
                            .on_hover_text("Asks where to save it, starting in the last folder you picked.")
                            .clicked()
                        {
                            add_clicked = true;
                        }
                        if ui.add(egui::Button::new("Cancel").min_size(egui::vec2(90.0, 38.0))).clicked() {
                            close = true;
                        }
                    });
                });
            });
        // Keep the window above its dimmed backdrop.
        ctx.move_to_top(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("add_dialog")));
        if choose_file {
            self.ask_torrent_file(ctx);
        }
        if add_clicked {
            self.ask_save_folder(ctx, super::Pick::AddWindow);
        }
        if close {
            self.add_open = false;
            self.add.preview = None;
            self.add.magnet.clear();
            self.add.error = None;
        }
    }

    // ===================================================================== RSS

    pub(super) fn page_rss(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ff::title(ui, "RSS", 26.0, TEXT());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let checking = self.snap.rss_checking;
                if ui.add_enabled(!checking, egui::Button::new(if checking { "Checking…" } else { "Check now" })).clicked() {
                    self.core.send(Cmd::RssCheckNow);
                }
                let mut on = self.settings.rss_enabled;
                if w::toggle_labeled(ui, &mut on, "AUTO-DOWNLOAD: ON", "AUTO-DOWNLOAD: OFF") {
                    self.settings.rss_enabled = on;
                    self.changed();
                }
            });
        });
        ui.label(dim("Feeds are checked on a timer. Anything that matches a rule is added for you."));
        ff::divider(ui);
        let adv = self.settings.advanced_mode;
        egui::ScrollArea::vertical().id_salt("rss").auto_shrink([false, false]).show(ui, |ui| {
            section(ui, "Feeds");
            let mut remove = None;
            let mut changed = false;
            let mut toggle_open = None;
            let mut renamed: Option<(String, String)> = None;
            let rules_snapshot: Vec<(String, Vec<String>)> = self.settings.rules.iter().map(|r| (r.name.clone(), r.feeds.clone())).collect();
            for (i, feed) in self.settings.feeds.iter_mut().enumerate() {
                let open = self.rss_feed_open == Some(i);
                let status = self.snap.rss_status.get(&feed.name);
                // One line per feed: click the name to open it; the switch and
                // status stay on the right.
                ui.horizontal(|ui| {
                    let (dot, tip) = match status {
                        Some(s) => match &s.result {
                            Ok(n) => (GOOD(), format!("OK · {n} items · checked {}", s.checked)),
                            Err(e) => (BAD(), format!("Failed at {}: {e}", s.checked)),
                        },
                        None => (TEXT_DIM(), "Not checked yet".to_string()),
                    };
                    let head = ui
                        .horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                            let c = rect.center();
                            let pts = if open {
                                vec![c + egui::vec2(-5.0, -3.0), c + egui::vec2(5.0, -3.0), c + egui::vec2(0.0, 4.0)]
                            } else {
                                vec![c + egui::vec2(-3.0, -5.0), c + egui::vec2(4.0, 0.0), c + egui::vec2(-3.0, 5.0)]
                            };
                            ui.painter().add(egui::Shape::convex_polygon(pts, LABEL(), egui::Stroke::NONE));
                            let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                            ui.painter().circle_filled(r.center(), 4.5, dot);
                            ui.add(egui::Label::new(RichText::new(&feed.name).color(TEXT()).strong().size(15.0)).selectable(false));
                        })
                        .response
                        .interact(egui::Sense::click());
                    if head.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if head.on_hover_text(&tip).clicked() {
                        toggle_open = Some(i);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        changed |= toggle(ui, &mut feed.enabled);
                        if let Some(Ok(n)) = status.map(|s| &s.result) {
                            ui.label(dim(&format!("{n} items")));
                        } else if let Some(Err(_)) = status.map(|s| &s.result) {
                            ui.colored_label(BAD(), "FAILED");
                        }
                    });
                });
                if open {
                    ui.indent(("feed", i), |ui| {
                        let old = feed.name.clone();
                        ui.horizontal(|ui| {
                            ff::stat_label(ui, "NAME");
                            if ui.add(egui::TextEdit::singleline(&mut feed.name).margin(crate::ui::theme::input_margin()).desired_width(200.0)).changed() {
                                changed = true;
                                renamed = Some((old.clone(), feed.name.clone()));
                            }
                        });
                        ui.horizontal(|ui| {
                            ff::stat_label(ui, "ADDRESS");
                            changed |= ui.add(egui::TextEdit::singleline(&mut feed.url).margin(crate::ui::theme::input_margin()).desired_width((ui.available_width() - 10.0).max(200.0))).changed();
                        });
                        if let Some(s) = status {
                            match &s.result {
                                Ok(n) => ui.label(dim(&format!("Last checked {} · {n} items", s.checked))),
                                Err(e) => ui.colored_label(BAD(), format!("Last check failed ({}): {e}", s.checked)),
                            };
                        }
                        let users: Vec<&str> = rules_snapshot
                            .iter()
                            .filter(|(_, feeds)| feeds.is_empty() || feeds.contains(&old))
                            .map(|(n, _)| n.as_str())
                            .collect();
                        ui.label(dim(&if users.is_empty() { "No rules use this feed yet.".to_string() } else { format!("Rules using it: {}", users.join(", ")) }));
                        if ui.button(RichText::new("Remove feed").color(BAD())).clicked() {
                            remove = Some(i);
                        }
                    });
                }
                ff::divider(ui);
            }
            if let Some(i) = toggle_open {
                self.rss_feed_open = if self.rss_feed_open == Some(i) { None } else { Some(i) };
            }
            // Keep rules pointing at a feed that was renamed.
            if let Some((old, new)) = renamed {
                for r in self.settings.rules.iter_mut() {
                    for f in r.feeds.iter_mut() {
                        if *f == old {
                            *f = new.clone();
                        }
                    }
                }
            }
            if let Some(i) = remove {
                let name = self.settings.feeds.remove(i).name;
                for r in self.settings.rules.iter_mut() {
                    r.feeds.retain(|f| *f != name);
                }
                self.rss_feed_open = None;
                changed = true;
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.new_feed.0).margin(crate::ui::theme::input_margin()).hint_text("Name").desired_width(140.0));
                ui.add(egui::TextEdit::singleline(&mut self.new_feed.1).margin(crate::ui::theme::input_margin()).hint_text("https://…/rss").desired_width((ui.available_width() - 100.0).max(160.0)));
                let ok = !self.new_feed.1.trim().is_empty();
                if ui.add_enabled(ok, egui::Button::new("Add feed")).clicked() {
                    let name = if self.new_feed.0.trim().is_empty() { format!("Feed {}", self.settings.feeds.len() + 1) } else { self.new_feed.0.trim().to_string() };
                    self.settings.feeds.push(Feed { name, url: self.new_feed.1.trim().to_string(), enabled: true });
                    self.new_feed = (String::new(), String::new());
                    changed = true;
                    self.core.send(Cmd::RssCheckNow);
                }
            });
            ui.add_space(4.0);
            row(ui, "Check every", "How often feeds are read, in minutes.", |ui| {
                changed |= ui.add(egui::DragValue::new(&mut self.settings.rss_interval_min).range(5..=1440).suffix(" min")).changed();
            });

            w::section_help(ui, "Rules", "A rule says which feed items to download, like \"Show Name 1080p\" from season 2 on. Anything it matches is added automatically and saved to your default download folder.");
            ui.horizontal_wrapped(|ui| {
                if self.settings.rules.len() <= 6 {
                    for (i, r) in self.settings.rules.iter().enumerate() {
                        if w::pill(ui, &r.name, self.rss_rule == i).clicked() {
                            self.rss_rule = i;
                        }
                    }
                } else {
                    // Lots of rules: a drop-down instead of a row of buttons.
                    let current = self.settings.rules.get(self.rss_rule).map(|r| r.name.clone()).unwrap_or_default();
                    ff::stat_label(ui, "RULE");
                    let button = egui::Button::new(format!("{current}      ")).min_size(egui::vec2(220.0, 24.0));
                    let (resp, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
                        ui.set_width(260.0);
                        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                            for (i, r) in self.settings.rules.iter().enumerate() {
                                let label = if r.enabled { r.name.clone() } else { format!("{} (off)", r.name) };
                                if ui.add(egui::Button::selectable(self.rss_rule == i, label)).clicked() {
                                    self.rss_rule = i;
                                    ui.close();
                                }
                            }
                        });
                    });
                    let c = egui::pos2(resp.rect.right() - 14.0, resp.rect.center().y);
                    ui.painter().add(egui::Shape::convex_polygon(
                        vec![c + egui::vec2(-5.0, -3.0), c + egui::vec2(5.0, -3.0), c + egui::vec2(0.0, 3.5)],
                        TEXT(),
                        egui::Stroke::NONE,
                    ));
                }
                if ui.button("New rule").clicked() {
                    self.settings.rules.push(RssRule::default());
                    self.rss_rule = self.settings.rules.len() - 1;
                    changed = true;
                }
            });
            let feed_names: Vec<String> = self.settings.feeds.iter().map(|f| f.name.clone()).collect();
            let mut delete_rule = false;
            if let Some(rule) = self.settings.rules.get_mut(self.rss_rule) {
                ui.add_space(6.0);
                ui.columns(2, |cols| {
                    changed |= field(&mut cols[0], "NAME", "", |ui| ui.add(egui::TextEdit::singleline(&mut rule.name).margin(crate::ui::theme::input_margin()).margin(crate::ui::theme::input_margin()))).changed();
                    changed |= field(
                        &mut cols[0],
                        "MUST CONTAIN",
                        if rule.use_regex { "A regular expression the title must match." } else { "Every word must appear in the title (any order)." },
                        |ui| ui.add(egui::TextEdit::singleline(&mut rule.must_contain).margin(crate::ui::theme::input_margin()).margin(crate::ui::theme::input_margin())),
                    )
                    .changed();
                    changed |= field(
                        &mut cols[1],
                        "MUST NOT CONTAIN",
                        if rule.use_regex { "A regular expression the title must not match." } else { "Comma-separated. Any of these in the title skips it." },
                        |ui| ui.add(egui::TextEdit::singleline(&mut rule.must_not_contain).margin(crate::ui::theme::input_margin()).margin(crate::ui::theme::input_margin())),
                    )
                    .changed();
                    changed |= field(
                        &mut cols[0],
                        "EPISODES",
                        "Leave empty for everything. Examples: S02 · S02E05- (from E05 on) · S01E01-S01E10 · S03E02, S03E07",
                        |ui| ui.add(egui::TextEdit::singleline(&mut rule.episodes).margin(crate::ui::theme::input_margin()).margin(crate::ui::theme::input_margin())),
                    )
                    .changed();
                });
                row(ui, "Feed", "", |ui| {
                    let label = match rule.feeds.len() {
                        0 => "All feeds".to_string(),
                        1 => rule.feeds[0].clone(),
                        n => format!("{n} feeds"),
                    };
                    let button = egui::Button::new(format!("{label}      ")).min_size(egui::vec2(180.0, 24.0));
                    let (resp, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
                        ui.set_width(220.0);
                        if ui.add(egui::Button::selectable(rule.feeds.is_empty(), "All feeds")).clicked() {
                            rule.feeds.clear();
                            changed = true;
                            ui.close();
                        }
                        for f in &feed_names {
                            let only = rule.feeds.len() == 1 && rule.feeds[0] == *f;
                            if ui.add(egui::Button::selectable(only, f)).clicked() {
                                rule.feeds = vec![f.clone()];
                                changed = true;
                                ui.close();
                            }
                        }
                    });
                    let c = egui::pos2(resp.rect.right() - 14.0, resp.rect.center().y);
                    ui.painter().add(egui::Shape::convex_polygon(
                        vec![c + egui::vec2(-5.0, -3.0), c + egui::vec2(5.0, -3.0), c + egui::vec2(0.0, 3.5)],
                        TEXT(),
                        egui::Stroke::NONE,
                    ));
                });
                row(ui, "Rule on", "", |ui| changed |= toggle(ui, &mut rule.enabled));
                row(ui, "Skip duplicates", "Only grab each episode once, even if a second release shows up.", |ui| {
                    changed |= toggle(ui, &mut rule.skip_duplicates)
                });
                if adv {
                    row(ui, "Use regular expressions", "For precise matching. Case doesn't matter.", |ui| changed |= toggle(ui, &mut rule.use_regex));
                }
                let matches: Vec<&crate::rss::FeedItem> = self
                    .snap
                    .rss_items
                    .iter()
                    .filter(|i| crate::rss::rule_matches(rule, i).unwrap_or(false))
                    .collect();
                let err = self.snap.rss_items.first().and_then(|i| crate::rss::rule_matches(rule, i).err());
                ui.horizontal(|ui| {
                    if let Some(e) = &err {
                        ui.colored_label(BAD(), e);
                    } else {
                        ff::title(ui, &format!("Matches right now: {}", matches.len()), 14.0, LABEL());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(RichText::new("Delete rule").color(BAD())).clicked() {
                            delete_rule = true;
                        }
                    });
                });
                for m in matches.iter().take(12) {
                    ui.label(RichText::new(format!("• {}", m.title)).color(TEXT_DIM()).size(12.5));
                }
            }
            if delete_rule {
                self.settings.rules.remove(self.rss_rule);
                self.rss_rule = self.rss_rule.saturating_sub(1);
                changed = true;
            }

            if adv && !self.snap.rss_items.is_empty() {
                section(ui, "Latest feed items");
                let items: Vec<_> = self.snap.rss_items.iter().take(40).cloned().collect();
                for it in items {
                    ui.horizontal(|ui| {
                        if ui.small_button("Get").on_hover_text("Download this item now").clicked() {
                            self.core.send(Cmd::AddFromUrl { url: it.link.clone(), category: String::new() });
                        }
                        ui.label(RichText::new(&it.title).color(TEXT()).size(13.0));
                        ui.label(dim(&it.feed));
                    });
                }
            }
            if changed {
                self.changed();
            }
        });
    }

    // ===================================================================== Connection

    pub(super) fn page_connection(&mut self, ui: &mut egui::Ui) {
        page_title(ui, "Connection", "Which network torrents use, and what happens if your VPN drops.");
        let (prot, title, detail) = self.protection();
        ui.horizontal(|ui| {
            ff::badge(ui, prot, 30.0);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                let color = match prot {
                    ff::Badge::Good => GOOD(),
                    ff::Badge::Warn => WARN(),
                    ff::Badge::Bad => BAD(),
                };
                ff::title(ui, &title, 18.0, color);
                ui.add(egui::Label::new(dim(&detail)).wrap());
            });
        });
        ff::divider(ui);
        self.refresh_adapters(false);
        let adv = self.settings.advanced_mode;
        let adapters = self.adapters.clone();
        let restart = self.snap.restart_needed;
        let anon_eff = self.snap.anonymous_effective;
        let bl_status = self.snap.blocklist_status.clone();
        let mut changed = false;
        let mut refresh = false;
        let mut update_bl = false;
        egui::ScrollArea::vertical().id_salt("conn").auto_shrink([false, false]).show(ui, |ui| {
            let s = &mut self.settings;
            row(ui, "Network adapter", "Pick your VPN. Torrents only use this adapter, so they can't fall back to your normal connection.", |ui| {
                if ui.small_button("Refresh").clicked() {
                    refresh = true;
                }
                let current = if s.adapter.is_empty() {
                    "Any adapter".to_string()
                } else {
                    adapters.iter().find(|a| a.name == s.adapter).map(|a| a.label()).unwrap_or_else(|| format!("{} (not connected)", s.adapter))
                };
                egui::ComboBox::from_id_salt("adapter").width(240.0).selected_text(current).show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut s.adapter, String::new(), "Any adapter (not recommended)").changed();
                    for a in &adapters {
                        changed |= ui.selectable_value(&mut s.adapter, a.name.clone(), a.label()).changed();
                    }
                });
            });
            if s.adapter.is_empty() && s.kill_switch {
                ui.colored_label(WARN(), "The kill switch needs an adapter to watch. Until you pick one, downloads stay paused.");
            }
            // One switch: only use the adapter, and pause everything if it drops.
            w::row_tagged(
                ui,
                "Kill switch",
                Some(("ON BY DEFAULT", GOOD())),
                "Torrents only use the adapter above. If it drops, everything pauses until it's back, including while your VPN is still connecting at startup.",
                |ui| {
                    let c = w::toggle_labeled(ui, &mut s.kill_switch, "ARMED", "OFF");
                    if c {
                        s.bind_only = s.kill_switch;
                    }
                    changed |= c;
                },
            );

            w::section_help(ui, "Leak check", "Asks a lookup site where torrent traffic comes out, the same way the torrent engine connects. Runs when Lifestream opens, when the VPN reconnects, and every 30 minutes.");
            let sn = &self.snap;
            let adapter_name = s.adapter.clone();
            let summary = match sn.leak.as_ref().and_then(|l| l.torrent.as_ref()) {
                Some(Ok(t)) if !t.org.is_empty() => format!("Torrents exit at {} ({})", t.ip, t.org),
                Some(Ok(t)) => format!("Torrents exit at {}", t.ip),
                Some(Err(_)) => "No internet through this adapter".to_string(),
                None if sn.leak_checking => "Checking…".to_string(),
                None => "Not checked yet".to_string(),
            };
            if w::disclosure(ui, self.leak_open, |ui| {
                ff::badge(ui, prot, 18.0);
                let color = match prot {
                    ff::Badge::Good => GOOD(),
                    ff::Badge::Warn => WARN(),
                    ff::Badge::Bad => BAD(),
                };
                ff::title(ui, &title, 15.0, color);
                ui.label(dim(&summary));
            }) {
                self.leak_open = !self.leak_open;
            }
            if self.leak_open {
                ui.add_space(4.0);
                if ui.add_enabled(!sn.leak_checking, egui::Button::new(if sn.leak_checking { "Checking…" } else { "Run leak check" })).clicked() {
                    self.core.send(Cmd::LeakCheck);
                }
                ui.add_space(4.0);
                if let Some(r) = &sn.leak {
                    leak_report(ui, r, &adapter_name);
                }
            }
            let lower = adapter_name.to_lowercase();
            if ["tailscale", "zerotier", "hamachi", "radmin"].iter().any(|n| lower.contains(n)) {
                ui.add_space(4.0);
                ui.colored_label(
                    WARN(),
                    "This adapter is a private-network tool, not an internet VPN. Unless it's set to use an exit node, torrents bound to it can't reach peers at all.",
                );
            }

            if !adv {
                ui.add_space(10.0);
                ui.label(dim("Port, encryption, proxy and other options are in Advanced mode (Settings › Mode)."));
                return;
            }
            let s = &mut self.settings;

            section(ui, "Port");
            row(ui, "Listening port", "Peers connect to you on this port. An open, forwarded port means faster downloads.", |ui| {
                if ui.button("Random").clicked() {
                    s.listen_port = rand::random_range(49160..65000);
                    changed = true;
                }
                changed |= ui.add(egui::DragValue::new(&mut s.listen_port).range(1024..=65535)).changed();
            });
            row(ui, "Get port from VPN (NAT-PMP)", "For VPNs with port forwarding, like ProtonVPN.", |ui| {
                let c = toggle(ui, &mut s.natpmp);
                if c {
                    s.follow_vpn_port = s.natpmp;
                }
                changed |= c;
            });
            row(ui, "UPnP on home router", "Leave off while on a VPN: it opens a port on your real connection.", |ui| changed |= toggle(ui, &mut s.upnp));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ff::stat_label(ui, "LISTENING");
                if sn.listen_port > 0 {
                    ff::title(ui, &sn.listen_port.to_string(), 15.0, GOOD());
                } else {
                    ff::title(ui, "—", 15.0, TEXT_DIM());
                }
                if sn.external_port > 0 {
                    ff::stat_label(ui, "VPN PORT");
                    ff::title(ui, &sn.external_port.to_string(), 15.0, GOOD());
                }
                ff::stat_label(ui, "INCOMING PEERS");
                let (t, c) = if sn.incoming_seen { ("SEEN · PORT IS OPEN", GOOD()) } else { ("NONE YET", WARN()) };
                ff::title(ui, t, 15.0, c).on_hover_text("Once a peer connects to you, your port is reachable. It can take a few minutes.");
            });
            if !sn.listen_error.is_empty() {
                ui.colored_label(BAD(), &sn.listen_error);
            }

            section(ui, "Privacy");
            row(ui, "Encryption", "Hides torrent traffic from ISP throttling. It doesn't hide your IP; that's the VPN's job. Require can mean fewer peers.", |ui| {
                let names = ["Allow (plain only)", "Prefer", "Require"];
                egui::ComboBox::from_id_salt("enc").selected_text(names[s.encryption.clamp(0, 2) as usize]).show_ui(ui, |ui| {
                    for (i, n) in names.iter().enumerate() {
                        changed |= ui.selectable_value(&mut s.encryption, i as i32, *n).changed();
                    }
                });
            });
            row(ui, "Anonymous mode", "Hides the app's name and version from peers and trackers.", |ui| changed |= toggle(ui, &mut s.anonymous_mode));
            if s.anonymous_mode && !anon_eff {
                ui.label(dim("Paused right now because a private torrent is active."));
            }
            row(ui, "Disable IPv6", "Many VPNs only tunnel IPv4, so IPv6 can leak your real address.", |ui| changed |= toggle(ui, &mut s.disable_ipv6));

            w::section_help(ui, "Private trackers", "Private torrents automatically skip DHT, peer exchange and local discovery, and only talk to their own tracker.");
            row(ui, "Honor tracker seeding rules", "Private torrents keep seeding until the minimum time below, whatever your stop-seeding goal.", |ui| {
                changed |= toggle(ui, &mut s.private_honor_seed)
            });
            if s.private_honor_seed {
                row(ui, "Minimum seed time", "Most private trackers ask for 72 hours or more.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.private_min_seed_hours).range(0.0..=2000.0).suffix(" h")).changed()
                });
            }
            row(ui, "Report real client name on private trackers", "Many private trackers ban apps they don't recognize.", |ui| {
                changed |= toggle(ui, &mut s.private_real_name)
            });

            section(ui, "Peer discovery");
            row(ui, "DHT", "Finds peers without a tracker. Needed for most magnet links.", |ui| changed |= toggle(ui, &mut s.dht));
            row(ui, "Peer exchange (PEX)", "Peers share other peers with you. Takes effect after a restart.", |ui| changed |= toggle(ui, &mut s.pex));
            if restart {
                ui.colored_label(WARN(), "Restart Lifestream for the peer exchange change to apply.");
            }
            row(ui, "Local peer discovery", "Looks for peers on your home network. Keep off on a VPN.", |ui| changed |= toggle(ui, &mut s.lsd));

            section(ui, "Proxy");
            row(ui, "Type", "Route connections through a proxy, like a SOCKS5 proxy from your VPN provider.", |ui| {
                let names = ["None", "SOCKS5", "HTTP"];
                egui::ComboBox::from_id_salt("ptype").selected_text(names[s.proxy_type.clamp(0, 2) as usize]).show_ui(ui, |ui| {
                    for (i, n) in names.iter().enumerate() {
                        changed |= ui.selectable_value(&mut s.proxy_type, i as i32, *n).changed();
                    }
                });
            });
            if s.proxy_type > 0 {
                row(ui, "Host and port", "", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.proxy_port).range(1..=65535)).changed();
                    changed |= ui.add(egui::TextEdit::singleline(&mut s.proxy_host).margin(crate::ui::theme::input_margin()).hint_text("proxy.example.net").desired_width(170.0)).changed();
                });
                row(ui, "Username and password", "Leave empty if the proxy doesn't need them.", |ui| {
                    changed |= ui.add(egui::TextEdit::singleline(&mut s.proxy_pass).margin(crate::ui::theme::input_margin()).password(true).hint_text("password").desired_width(110.0)).changed();
                    changed |= ui.add(egui::TextEdit::singleline(&mut s.proxy_user).margin(crate::ui::theme::input_margin()).hint_text("username").desired_width(110.0)).changed();
                });
                row(ui, "Send peer connections through proxy", "Without this, only tracker traffic uses the proxy.", |ui| changed |= toggle(ui, &mut s.proxy_peers));
                row(ui, "Send tracker traffic through proxy", "", |ui| changed |= toggle(ui, &mut s.proxy_trackers));
            }

            section(ui, "Blocklist");
            row(ui, "Blocklist URL", "IP ranges to refuse (P2P or DAT format, gzip is fine).", |ui| {
                if ui.button("Update").clicked() {
                    update_bl = true;
                }
                changed |= ui.add(egui::TextEdit::singleline(&mut s.blocklist_url).margin(crate::ui::theme::input_margin()).hint_text("https://… (.p2p, .dat or .gz)").desired_width(230.0)).changed();
            });
            row(ui, "Update weekly", "", |ui| changed |= toggle(ui, &mut s.blocklist_auto));
            ui.label(dim(if bl_status.is_empty() { "No blocklist loaded." } else { &bl_status }));
        });
        if refresh {
            self.refresh_adapters(true);
        }
        if changed {
            self.changed();
        }
        if update_bl {
            self.flush_settings_now();
            self.core.send(Cmd::UpdateBlocklist);
        }
    }

    fn flush_settings_now(&mut self) {
        self.dirty_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(5));
        self.flush_settings(true);
    }

    // ===================================================================== Settings

    pub(super) fn page_settings(&mut self, ui: &mut egui::Ui) {
        page_title(ui, "Settings", "How Lifestream looks, where files go, and how fast it runs.");
        let adv = self.settings.advanced_mode;
        let ctx = ui.ctx().clone();
        let mut changed = false;
        let mut theme_switched = false;
        let mut make_default = false;
        let mut browse: Option<super::FolderSetting> = None;
        let mut export = false;
        let mut restore = false;
        egui::ScrollArea::vertical().id_salt("settings").auto_shrink([false, false]).show(ui, |ui| {
            let s = &mut self.settings;
            row(ui, "Mode", "Simple shows what most people need. Advanced shows every option, plus the Log.", |ui| {
                changed |= w::toggle_labeled(ui, &mut s.advanced_mode, "ADVANCED", "SIMPLE");
            });
            row(ui, "Theme", "", |ui| {
                // Right-to-left row: list in reverse so they read FFVII, Xbox, Blades, Dark Glass, MC360.
                for theme in [ff::Theme::Mc360, ff::Theme::Glass, ff::Theme::Blades, ff::Theme::GreenDash, ff::Theme::FfMenu] {
                    let selected = ff::theme() == theme;
                    let mut text = RichText::new(theme.label()).strong();
                    if selected {
                        text = text.color(ff::pal().on_accent);
                    }
                    let mut button = egui::Button::new(text);
                    if selected {
                        button = button.fill(ff::pal().accent);
                    }
                    if ui.add(button).clicked() && !selected {
                        ff::set_theme(theme);
                        ff::apply_style(ui.ctx());
                        s.theme = theme.key().to_string();
                        changed = true;
                        theme_switched = true;
                    }
                }
            });
            row(ui, "Reduce motion", "No page transitions, click glows or sliding rows.", |ui| changed |= toggle(ui, &mut s.reduce_motion));

            section(ui, "Downloads");
            w::label_help(ui, "Default download folder", "The first folder offered when you add a torrent (after that, the last one you picked), and where RSS downloads go.");
            ui.horizontal(|ui| {
                if ui.button("Browse").clicked() {
                    browse = Some(super::FolderSetting::Downloads);
                }
                changed |= ui.add(egui::TextEdit::singleline(&mut s.download_dir).margin(crate::ui::theme::input_margin()).desired_width((ui.available_width() - 10.0).max(200.0))).changed();
            });
            ui.add_space(4.0);
            row(ui, "Download limit", "", |ui| changed |= rate(ui, &mut s.dl_limit_kb).changed());
            row(ui, "Upload limit", "", |ui| changed |= rate(ui, &mut s.ul_limit_kb).changed());
            row(ui, "Stop seeding at ratio", "Ratio = uploaded ÷ downloaded. 2.0 means you've shared twice what you took. 0 = never stop.", |ui| {
                changed |= ui.add(egui::DragValue::new(&mut s.ratio_limit).range(0.0..=100.0).speed(0.05).max_decimals(2)).changed()
            });
            if adv {
                row(ui, "Or after seeding for", "Whichever comes first. 0 = no time limit.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.seed_hours).range(0.0..=10000.0).suffix(" h")).changed()
                });
                row(ui, "Delete unclaimed after", "Finished downloads in the main download folder that Midgar and Turks never took are deleted with their files after this long. 0 = never.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.unclaimed_hours).range(0.0..=10000.0).suffix(" h")).changed()
                });
                row(ui, "Then", "What happens when a torrent reaches its goal.", |ui| {
                    let label = |a: SeedAction| match a {
                        SeedAction::Pause => "Pause the torrent",
                        SeedAction::Remove => "Remove it (keep files)",
                        SeedAction::RemoveAndDelete => "Remove it and delete files",
                    };
                    egui::ComboBox::from_id_salt("then").selected_text(label(s.seed_action)).show_ui(ui, |ui| {
                        for a in [SeedAction::Pause, SeedAction::Remove, SeedAction::RemoveAndDelete] {
                            changed |= ui.selectable_value(&mut s.seed_action, a, label(a)).changed();
                        }
                    });
                });
                row(ui, "Downloads at once", "Others wait their turn.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.active_downloads).range(1..=50)).changed()
                });
                row(ui, "Seeds at once", "Finished torrents sharing at the same time.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.active_seeds).range(0..=100)).changed()
                });
                row(ui, "Keep unfinished files in a separate folder", "Finished downloads move to their real folder, so apps watching it (like Jenova) only see complete files.", |ui| {
                    changed |= toggle(ui, &mut s.incomplete_enabled)
                });
                if s.incomplete_enabled {
                    ui.horizontal(|ui| {
                        if ui.button("Browse").clicked() {
                            browse = Some(super::FolderSetting::Incomplete);
                        }
                        changed |= ui.add(egui::TextEdit::singleline(&mut s.incomplete_dir).margin(crate::ui::theme::input_margin()).desired_width((ui.available_width() - 10.0).max(200.0))).changed();
                    });
                }

                section(ui, "New torrents");
                row(ui, "Add paused", "", |ui| changed |= toggle(ui, &mut s.start_paused));
                row(ui, "Download in order", "Lets you watch a video before it's done. A bit worse for the swarm.", |ui| changed |= toggle(ui, &mut s.default_sequential));
                row(ui, "First and last pieces first", "Helps video players start sooner.", |ui| changed |= toggle(ui, &mut s.default_first_last));

                section(ui, "Turtle mode");
                row(ui, "Turtle download", "Slower limits for when you're gaming or streaming. Switch on from the Torrents page or the tray.", |ui| {
                    changed |= rate(ui, &mut s.turtle_dl_kb).changed()
                });
                row(ui, "Turtle upload", "", |ui| changed |= rate(ui, &mut s.turtle_ul_kb).changed());
                row(ui, "On a schedule", "", |ui| changed |= toggle(ui, &mut s.turtle_schedule));
                if s.turtle_schedule {
                    row(ui, "From / to", "24-hour time, like 18:00. Overnight works too (22:00 to 06:00).", |ui| {
                        changed |= ui.add(egui::TextEdit::singleline(&mut s.turtle_to).margin(crate::ui::theme::input_margin()).desired_width(60.0)).changed();
                        ui.label("to");
                        changed |= ui.add(egui::TextEdit::singleline(&mut s.turtle_from).margin(crate::ui::theme::input_margin()).desired_width(60.0)).changed();
                    });
                    row(ui, "Days", "", |ui| {
                        for (i, d) in ["Sun", "Sat", "Fri", "Thu", "Wed", "Tue", "Mon"].iter().enumerate() {
                            let idx = 6 - i;
                            changed |= ui.checkbox(&mut s.turtle_days[idx], *d).changed();
                        }
                    });
                }

                section(ui, "Peers");
                row(ui, "Show seeders and leechers as", "S 42 (180): connected to 42 of the 180 seeders in the swarm.", |ui| {
                    let label = |d: SeederDisplay| match d {
                        SeederDisplay::Both => "Connected (swarm)",
                        SeederDisplay::Connected => "Connected only",
                        SeederDisplay::Swarm => "Swarm only",
                    };
                    egui::ComboBox::from_id_salt("sdisp").selected_text(label(s.seeder_display)).show_ui(ui, |ui| {
                        for d in [SeederDisplay::Both, SeederDisplay::Connected, SeederDisplay::Swarm] {
                            changed |= ui.selectable_value(&mut s.seeder_display, d, label(d)).changed();
                        }
                    });
                });
                row(ui, "Max peers (all torrents)", "More isn't always faster; home routers can choke on too many.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.max_peers_global).range(20..=5000)).changed()
                });
                row(ui, "Max peers per torrent", "", |ui| changed |= ui.add(egui::DragValue::new(&mut s.max_peers_torrent).range(5..=1000)).changed());
                row(ui, "Upload slots per torrent", "", |ui| changed |= ui.add(egui::DragValue::new(&mut s.upload_slots_torrent).range(1..=200)).changed());
                row(ui, "Upload slots (all torrents)", "", |ui| changed |= ui.add(egui::DragValue::new(&mut s.upload_slots_global).range(1..=500)).changed());
            }

            if cfg!(windows) {
                section(ui, "App");
                // Re-check every few seconds while this page is open.
                let stale = self.handler_check.as_ref().map(|c| c.1.elapsed() > std::time::Duration::from_secs(3)).unwrap_or(true);
                if stale {
                    #[cfg(windows)]
                    {
                        self.handler_check = Some((crate::winint::handler_status(), std::time::Instant::now()));
                    }
                }
                let status = self.handler_check.as_ref().map(|c| c.0.clone());
                let is_default = matches!(status, Some(Ok(())));
                row(ui, "Open magnet links and .torrent files with Lifestream", "", |ui| {
                    if is_default {
                        ui.label(RichText::new("DEFAULT").color(GOOD()).strong());
                        ff::badge(ui, ff::Badge::Good, 20.0).on_hover_text("Lifestream opens magnet links and .torrent files.");
                    } else if ui.button("Make default").clicked() {
                        make_default = true;
                    }
                });
                if let Some(Err(other)) = &status {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(WARN(), format!("Right now Windows opens them with {other}. If Make default doesn't change that, pick Lifestream for MAGNET and .torrent in Default apps."));
                        if ui.small_button("Open Default apps").clicked() {
                            #[cfg(windows)]
                            let _ = std::process::Command::new("explorer").arg("ms-settings:defaultapps").spawn();
                        }
                    });
                }
                row(ui, "Start with Windows", "", |ui| changed |= toggle(ui, &mut s.start_with_windows));
                row(ui, "Windows notifications", "When a download finishes, the kill switch trips, or the VPN comes back, while Lifestream is in the background.", |ui| {
                    changed |= toggle(ui, &mut s.system_notifications);
                    if ui.button("Test").on_hover_text("If nothing appears, check Windows Settings › System › Notifications.").clicked() {
                        #[cfg(windows)]
                        crate::winint::notify("Lifestream", "Notifications are working.");
                    }
                });
                row(ui, "When I close the window", "Keep running: downloads continue from the tray (quit from its menu).", |ui| {
                    // Right-to-left row, so list the options in reverse.
                    for (tray, label) in [(false, "Quit"), (true, "Keep running in tray")] {
                        let selected = s.close_to_tray == tray;
                        let mut text = RichText::new(label);
                        if selected {
                            text = text.color(ff::pal().on_accent);
                        }
                        let mut button = egui::Button::new(text);
                        if selected {
                            button = button.fill(ff::pal().accent);
                        }
                        if ui.add(button).clicked() && !selected {
                            s.close_to_tray = tray;
                            changed = true;
                        }
                    }
                });
                if adv {
                    row(ui, "Prevent sleep while downloading", "", |ui| changed |= toggle(ui, &mut s.prevent_sleep));
                }
            }

            section(ui, "Remote control");
            row(ui, "Let Midgar, Turks and Materia send downloads here", "A Transmission-compatible remote control, so Midgar, Turks, Materia, Sonarr or Radarr can add torrents and watch progress. In those apps add a Transmission / Lifestream download client. Applies after a restart.", |ui| {
                changed |= toggle(ui, &mut s.rpc_enabled)
            });
            if s.rpc_enabled {
                row(ui, "Port", "9091 is Transmission's usual port.", |ui| {
                    changed |= ui.add(egui::DragValue::new(&mut s.rpc_port).range(1024..=65535)).changed()
                });
                if adv {
                    row(ui, "Allow other computers", "Turn on if Midgar, Turks or Materia runs on another machine (like the NAS), and set a username and password.", |ui| {
                        changed |= toggle(ui, &mut s.rpc_allow_lan)
                    });
                    row(ui, "Username", "", |ui| changed |= ui.add(egui::TextEdit::singleline(&mut s.rpc_username).margin(crate::ui::theme::input_margin()).desired_width(180.0)).changed());
                    row(ui, "Password", "", |ui| {
                        changed |= ui.add(egui::TextEdit::singleline(&mut s.rpc_password).margin(crate::ui::theme::input_margin()).password(true).desired_width(180.0)).changed()
                    });
                }
            }

            section(ui, "Backup");
            row(ui, "Settings, RSS rules and torrent list", "One file, including download progress, so nothing starts over after a restore.", |ui| {
                if ui.button("Restore").clicked() {
                    restore = true;
                }
                if ui.button("Export").clicked() {
                    export = true;
                }
            });
            if adv {
                row(ui, "Automatic weekly backup", "", |ui| changed |= toggle(ui, &mut s.auto_backup));
                if s.auto_backup {
                    ui.horizontal(|ui| {
                        if ui.button("Browse").clicked() {
                            browse = Some(super::FolderSetting::Backups);
                        }
                        changed |= ui.add(egui::TextEdit::singleline(&mut s.backup_dir).margin(crate::ui::theme::input_margin()).desired_width((ui.available_width() - 10.0).max(200.0))).changed();
                    });
                    row(ui, "Keep the last", "", |ui| changed |= ui.add(egui::DragValue::new(&mut s.backup_keep).range(1..=52).suffix(" backups")).changed());
                }
                row(ui, "Data and logs", "", |ui| {
                    if ui.button("Open folder").clicked() {
                        open_path(&crate::settings::data_dir().display().to_string());
                    }
                });
            }
            row(ui, &format!("Lifestream v{}", crate::updater::APP_VERSION), "", |ui| {
                if ui.button("Check for updates").clicked() {
                    self.manual_update_check = true;
                    self.updater.dismissed.store(false, std::sync::atomic::Ordering::SeqCst);
                    crate::updater::check_in_background(std::sync::Arc::clone(&self.updater), ui.ctx().clone());
                }
            });
        });
        if theme_switched && ff::is_green() {
            self.green_in_page = true;
        }
        if changed {
            self.changed();
        }
        if let Some(which) = browse {
            self.ask_folder_setting(&ctx, which);
        }
        if make_default {
            #[cfg(windows)]
            match crate::winint::register_handlers() {
                Ok(()) => {
                    self.handler_check = None; // re-check right away
                    self.notify("Magnet links and .torrent files now open in Lifestream.");
                }
                Err(e) => self.notify(format!("Couldn't set that up: {e}")),
            }
        }
        if export {
            let name = format!("Lifestream-{}.{}", chrono::Local::now().format("%Y-%m-%d"), crate::backup::EXT);
            self.start_pick(&ctx, super::Pick::ExportBackup, move || {
                rfd::FileDialog::new().set_file_name(&name).add_filter("Lifestream backup", &[crate::backup::EXT]).save_file()
            });
        }
        if restore {
            self.start_pick(&ctx, super::Pick::RestoreBackup, || {
                rfd::FileDialog::new().add_filter("Lifestream backup", &[crate::backup::EXT, "zip"]).pick_file()
            });
        }
    }

    // ===================================================================== Log

    pub(super) fn page_log(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ff::title(ui, "Log", 26.0, TEXT());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Clear").clicked() {
                    crate::applog::clear();
                }
                if ui.button("Open log file").clicked() {
                    open_path(&crate::settings::data_dir().display().to_string());
                }
            });
        });
        ui.label(dim("What Lifestream has been up to."));
        ff::divider(ui);
        egui::ScrollArea::vertical().id_salt("log").auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            crate::applog::with_lines(|lines| {
                for l in lines {
                    let color = match l.level {
                        crate::applog::Level::Info => TEXT(),
                        crate::applog::Level::Warn => WARN(),
                        crate::applog::Level::Error => BAD(),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&l.time).color(TEXT_DIM()).monospace());
                        ui.label(RichText::new(&l.text).color(color));
                    });
                }
            });
        });
    }
}

fn popup_info(ui: &mut egui::Ui, t: &TorrentView) {
    let i = &t.info;
    let added = chrono::DateTime::from_timestamp(i.added_time, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    let rows = [
        ("Saved in", i.save_path.clone()),
        ("Info hash", i.hash.clone()),
        ("Added", added),
        ("Downloaded (all time)", human_bytes(i.all_time_download)),
        ("Uploaded (all time)", human_bytes(i.all_time_upload)),
        ("Seeding time", human_eta(i.seeding_secs)),
        ("Full copies in swarm", format!("{:.2}", i.distributed_copies.max(0.0))),
        ("Queue position", if i.queue_position >= 0 { (i.queue_position + 1).to_string() } else { "—".into() }),
    ];
    egui::Grid::new("info_grid").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
        for (k, v) in rows {
            ff::stat_label(ui, k);
            ui.label(RichText::new(v).color(TEXT()));
            ui.end_row();
        }
    });
}

fn sort_name(s: Sort) -> &'static str {
    match s {
        Sort::Queue => "Queue order",
        Sort::Name => "Name",
        Sort::Health => "Seeders vs. leechers",
        Sort::DownSpeed => "Download speed",
        Sort::Ratio => "Ratio",
        Sort::Added => "Newest first",
    }
}

fn ip_line(ui: &mut egui::Ui, label: &str, r: &Result<crate::core::IpInfo, String>) {
    ui.horizontal_wrapped(|ui| {
        ff::stat_label(ui, label);
        match r {
            Ok(i) => {
                ff::title(ui, &i.ip, 15.0, TEXT());
                let mut bits = Vec::new();
                if !i.org.is_empty() {
                    bits.push(i.org.clone());
                }
                if !i.place.is_empty() {
                    bits.push(i.place.clone());
                }
                if !bits.is_empty() {
                    ui.label(RichText::new(bits.join(" · ")).color(TEXT_DIM()));
                }
            }
            Err(e) => {
                ff::title(ui, "NO CONNECTION", 15.0, BAD()).on_hover_text(e);
            }
        }
    });
}

/// Plain-language verdict for the two lookups.
fn leak_report(ui: &mut egui::Ui, r: &crate::core::LeakResult, adapter: &str) {
    ff::window(ui, |ui| {
        ui.set_width(ui.available_width());
        ip_line(ui, "EVERYTHING ELSE", &r.normal);
        match &r.torrent {
            None => {
                ui.add_space(4.0);
                ff::title(ui, "Torrents aren't bound to an adapter", 15.0, WARN());
                ui.add(egui::Label::new(dim(
                    "They use whatever route Windows picks, which is the address above. Pick your VPN adapter and turn on \"Only use this adapter\" so torrents can only go through it.",
                )).wrap());
            }
            Some(t) => {
                let via = r.bound_ip.clone().unwrap_or_default();
                ip_line(ui, &format!("TORRENTS (via {via})"), t);
                ui.add_space(6.0);
                match (t, &r.normal) {
                    (Err(_), _) => {
                        ff::title(ui, "Nothing gets out through this adapter", 15.0, BAD());
                        ui.add(egui::Label::new(dim(&format!(
                            "{adapter} can't reach the internet, so torrents can't connect either. That usually means it isn't a VPN tunnel (or the VPN is disconnected). Your real address is not being used for torrents."
                        ))).wrap());
                    }
                    (Ok(t), Ok(n)) if t.ip != n.ip => {
                        ff::title(ui, "Torrents go through your VPN", 15.0, GOOD());
                        ui.add(egui::Label::new(dim(&format!(
                            "Peers see {}{}. Your other apps use {} because your VPN only covers some traffic (split tunneling). That's fine: Lifestream is locked to the VPN.",
                            t.ip,
                            if t.org.is_empty() { String::new() } else { format!(" ({})", t.org) },
                            n.ip
                        ))).wrap());
                    }
                    (Ok(t), _) if crate::core::org_kind(&t.org) == crate::core::OrgKind::Vpn => {
                        ff::title(ui, "Everything goes through your VPN", 15.0, GOOD());
                        ui.add(egui::Label::new(dim(&format!(
                            "Peers see {} ({}), a VPN or datacenter address. Your whole PC is on the VPN, torrents included.",
                            t.ip, t.org
                        ))).wrap());
                    }
                    (Ok(t), _) if crate::core::org_kind(&t.org) == crate::core::OrgKind::HomeIsp => {
                        ff::title(ui, "Torrents are NOT going through a VPN", 15.0, BAD());
                        ui.add(egui::Label::new(dim(&format!(
                            "Peers see {} ({}), which looks like a home internet provider. {adapter} isn't tunnelling to the internet: pick your VPN's adapter, and make sure the VPN is connected.",
                            t.ip, t.org
                        ))).wrap());
                    }
                    (Ok(t), _) => {
                        ff::title(ui, "Same address on both routes", 15.0, WARN());
                        ui.add(egui::Label::new(dim(&format!(
                            "Peers see {}{}. If that's your VPN provider, everything on this PC goes through the VPN and you're covered. If it's your home internet provider, {adapter} isn't tunnelling to the internet: pick the right adapter.",
                            t.ip,
                            if t.org.is_empty() { String::new() } else { format!(" ({})", t.org) }
                        ))).wrap());
                    }
                }
            }
        }
    });
}

/// The SORT label and its drop-down menu (laid out right to left).
fn sort_box(ui: &mut egui::Ui, sort: &mut Sort) {
    // A plain menu rather than egui's ComboBox: the ComboBox wraps its
    // list in a scroll area that grew on every repaint (mouse move)
    // with this app's non-floating scroll bars.
    let button = egui::Button::new(format!("{}      ", sort_name(*sort))).min_size(egui::vec2(124.0, 24.0));
    let (resp, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
        ui.set_width(190.0);
        for s in [Sort::Queue, Sort::Name, Sort::Health, Sort::DownSpeed, Sort::Ratio, Sort::Added] {
            if ui.add(egui::Button::selectable(*sort == s, sort_name(s))).clicked() {
                *sort = s;
                ui.close();
            }
        }
    });
    // Drop-down arrow on the button's right edge.
    let c = egui::pos2(resp.rect.right() - 14.0, resp.rect.center().y);
    ui.painter().add(egui::Shape::convex_polygon(
        vec![c + egui::vec2(-5.0, -3.0), c + egui::vec2(5.0, -3.0), c + egui::vec2(0.0, 3.5)],
        TEXT(),
        egui::Stroke::NONE,
    ));
    ff::stat_label(ui, "SORT");
    let used = ui.min_rect().width();
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("sort-box-width"), used));
}
