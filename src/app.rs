//! The window. Everything is drawn with egui (immediate mode), so the whole
//! app is one small .exe with no web engine inside.

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Layout, Margin, Mesh, RichText,
    Rounding, Sense, Shape, Stroke, TextStyle, TextureHandle, Vec2, ViewportCommand,
};
use graball::engine::{category_for, Engine, FolderPreview, Job, Notice, Settings, Status};
use graball::hosts;
use graball::icon::icon_rgba;
use graball::util::*;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// Catppuccin Mocha
const BASE: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x2e);
const MANTLE: Color32 = Color32::from_rgb(0x18, 0x18, 0x25);
const CRUST: Color32 = Color32::from_rgb(0x11, 0x11, 0x1b);
const SURFACE0: Color32 = Color32::from_rgb(0x31, 0x32, 0x44);
const SURFACE1: Color32 = Color32::from_rgb(0x45, 0x47, 0x5a);
const SURFACE2: Color32 = Color32::from_rgb(0x58, 0x5b, 0x70);
const TEXT: Color32 = Color32::from_rgb(0xcd, 0xd6, 0xf4);
const SUBTEXT: Color32 = Color32::from_rgb(0xa6, 0xad, 0xc8);
const OVERLAY: Color32 = Color32::from_rgb(0x7f, 0x84, 0x9c);
/// Brand accent: the rust orange of the icon.
const ACCENT: Color32 = Color32::from_rgb(0xf5, 0x8a, 0x4b);
const BLUE: Color32 = Color32::from_rgb(0x89, 0xb4, 0xfa);
const GREEN: Color32 = Color32::from_rgb(0xa6, 0xe3, 0xa1);
const PEACH: Color32 = Color32::from_rgb(0xfa, 0xb3, 0x87);
const RED: Color32 = Color32::from_rgb(0xf3, 0x8b, 0xa8);
const YELLOW: Color32 = Color32::from_rgb(0xf9, 0xe2, 0xaf);
const TEAL: Color32 = Color32::from_rgb(0x94, 0xe2, 0xd5);

const BTC: &str = "bc1qm69nlrn9fn53s2hn89jfp9f3jvcuhyfl5976ck";
const REPO: &str = "https://github.com/ArthurM577/graball-rs";

pub fn run() -> eframe::Result<()> {
    let rgba = icon_rgba(256);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("GrabAll")
            .with_inner_size([980.0, 700.0])
            .with_min_inner_size([700.0, 480.0])
            .with_icon(Arc::new(egui::IconData { rgba, width: 256, height: 256 }))
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native("GrabAll", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Active,
    Done,
    Failed,
}

struct Toast {
    color: Color32,
    text: String,
    at: Instant,
}

struct Track {
    bytes: u64,
    at: Instant,
    speed: f64,
}

struct App {
    eng: Arc<Engine>,
    input: String,
    focus_input: bool,
    logo: TextureHandle,
    toasts: Vec<Toast>,
    tracks: HashMap<u64, Track>,
    history: VecDeque<f32>,
    last_sample: Instant,
    total_speed: f64,
    filter: Filter,
    preview: Option<FolderPreview>,
    show_settings: bool,
    show_about: bool,
    confirm_remove: Option<u64>,
    clipboard: Option<arboard::Clipboard>,
    clip_seen: String,
    clip_offer: Option<String>,
    clip_checked: Instant,
    exe_size: u64,
    mem: u64,
    mem_checked: Instant,
    awake: bool,
    was_busy: bool,
    finished_since_busy: bool,
    countdown: Option<(WhenDone, Instant)>,
    hashes: Arc<Mutex<Vec<(String, Result<String, String>)>>>,
}

impl App {
    fn new(cc: &eframe::CreationContext) -> Self {
        setup_style(&cc.egui_ctx);
        let logo = cc.egui_ctx.load_texture(
            "logo",
            egui::ColorImage::from_rgba_unmultiplied([128, 128], &icon_rgba(128)),
            egui::TextureOptions::LINEAR,
        );
        let mut clipboard = arboard::Clipboard::new().ok();
        // don't offer whatever was already copied before the app opened
        let clip_seen = clipboard.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default();
        let eng = Engine::start();
        // links (or .txt files full of links) given when opening the program,
        // e.g. a file dropped on the icon
        for a in std::env::args().skip(1) {
            let p = std::path::Path::new(&a);
            if p.is_file() {
                if let Ok(t) = std::fs::read_to_string(p) {
                    eng.add_link(&t.replace("URL=", " "));
                }
            } else if hosts::looks_like_link(&a) {
                eng.add_link(&a);
            }
        }
        Self {
            eng,
            input: String::new(),
            focus_input: true,
            logo,
            toasts: Vec::new(),
            tracks: HashMap::new(),
            history: VecDeque::from(vec![0.0; 120]),
            last_sample: Instant::now(),
            total_speed: 0.0,
            filter: Filter::All,
            preview: None,
            show_settings: false,
            show_about: false,
            confirm_remove: None,
            clipboard,
            clip_seen,
            clip_offer: None,
            clip_checked: Instant::now(),
            exe_size: exe_size(),
            mem: memory_usage(),
            mem_checked: Instant::now(),
            awake: false,
            was_busy: false,
            finished_since_busy: false,
            countdown: None,
            hashes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn settings(&self) -> Settings {
        self.eng.settings.lock().unwrap().clone()
    }

    fn toast(&mut self, color: Color32, text: impl Into<String>) {
        self.toasts.push(Toast { color, text: text.into(), at: Instant::now() });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    fn submit(&mut self, text: String) {
        let t = text.trim().to_string();
        if t.is_empty() {
            return;
        }
        self.eng.add_link(&t);
        self.toast(BLUE, "Reading the link…");
    }

    // ------------------------------------------------------------ bookkeeping

    fn tick(&mut self, ctx: &egui::Context) {
        // notices from the engine
        let notices: Vec<Notice> = self.eng.notices.lock().unwrap().drain(..).collect();
        for n in notices {
            match n {
                Notice::Info(m) => self.toast(BLUE, m),
                Notice::Error(m) => self.toast(RED, m),
                Notice::Done(m) => {
                    self.finished_since_busy = true;
                    self.toast(GREEN, format!("Done: {m}"));
                    ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
                }
            }
        }
        if self.preview.is_none() {
            let mut p = self.eng.previews.lock().unwrap();
            if !p.is_empty() {
                self.preview = Some(p.remove(0));
            }
        }
        let hashes: Vec<_> = self.hashes.lock().unwrap().drain(..).collect();
        for (name, r) in hashes {
            match r {
                Ok(h) => {
                    if let Some(c) = self.clipboard.as_mut() {
                        let _ = c.set_text(h.clone());
                        self.clip_seen = h;
                    }
                    self.toast(GREEN, format!("SHA-256 of {name} copied"));
                }
                Err(e) => self.toast(RED, format!("Couldn't compute the SHA-256: {e}")),
            }
        }

        // speeds, twice a second
        let now = Instant::now();
        if now.duration_since(self.last_sample) >= Duration::from_millis(500) {
            let jobs = self.eng.jobs.lock().unwrap().clone();
            let mut total = 0.0;
            for j in &jobs {
                let id = j.id();
                let b = j.done_bytes.load(Relaxed);
                let tr = self.tracks.entry(id).or_insert(Track { bytes: b, at: now, speed: 0.0 });
                let dt = now.duration_since(tr.at).as_secs_f64().max(0.001);
                let inst = b.saturating_sub(tr.bytes) as f64 / dt;
                tr.speed = if j.active.load(Relaxed) { tr.speed * 0.6 + inst * 0.4 } else { 0.0 };
                tr.bytes = b;
                tr.at = now;
                total += tr.speed;
            }
            self.tracks.retain(|id, _| jobs.iter().any(|j| j.id() == *id));
            self.total_speed = total;
            self.history.pop_front();
            self.history.push_back(total as f32);
            self.last_sample = now;
        }
        if now.duration_since(self.mem_checked) >= Duration::from_secs(2) {
            self.mem = memory_usage();
            self.mem_checked = now;
        }

        // clipboard watch
        let s = self.settings();
        if s.watch_clipboard && now.duration_since(self.clip_checked) >= Duration::from_millis(900) {
            self.clip_checked = now;
            if let Some(text) = self.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
                if text != self.clip_seen {
                    self.clip_seen = text.clone();
                    let t = text.trim();
                    let supported = t.split_whitespace().any(|w| {
                        hosts::looks_like_link(w) && (graball::mega::is_mega(w) || hosts::is_video_site(w) || hosts::service_name(w) != "Direct link")
                    });
                    if supported && t.len() < 20_000 {
                        self.clip_offer = Some(t.to_string());
                    }
                }
            }
        }

        // stay awake / when everything is done
        let busy = self.eng.busy();
        let want_awake = busy && s.keep_awake;
        if want_awake != self.awake {
            keep_awake(want_awake);
            self.awake = want_awake;
        }
        if self.was_busy && !busy && self.finished_since_busy && s.when_done != WhenDone::Nothing && self.countdown.is_none() {
            self.countdown = Some((s.when_done, Instant::now()));
        }
        if busy && !self.was_busy {
            self.finished_since_busy = false;
        }
        self.was_busy = busy;

        if ctx.input(|i| i.viewport().close_requested()) {
            keep_awake(false);
            self.eng.save();
        }
    }

    // -------------------------------------------------------------------- UI

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(egui::Image::new((self.logo.id(), vec2(44.0, 44.0))));
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.add_space(2.0);
                ui.label(RichText::new("GrabAll").font(FontId::new(28.0, bold())).color(TEXT));
                ui.label(RichText::new("download anything, fast").size(14.0).color(SUBTEXT));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                chip(ui, &format!("{} RAM", fmt_bytes(self.mem)), TEAL);
                chip(ui, &format!("{} on disk", fmt_bytes(self.exe_size)), BLUE);
                chip(ui, "🦀 Built with Rust", PEACH);
            });
        });
    }

    fn input_row(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                let btn_w = 150.0;
                let edit = egui::TextEdit::singleline(&mut self.input)
                    .hint_text("Paste a link: MEGA, Gofile, Pixeldrain, MediaFire, Drive, YouTube, Kick…")
                    // desired_width is the text area; the 12 px margins on both sides come on top
                    .desired_width(ui.available_width() - btn_w - ui.spacing().item_spacing.x - 24.0)
                    .margin(vec2(12.0, 11.0))
                    .font(TextStyle::Body);
                let r = ui.add(edit);
                if self.focus_input {
                    r.request_focus();
                    self.focus_input = false;
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let go = ui.add(
                    egui::Button::new(RichText::new("⬇  Download").size(18.0).color(CRUST).strong())
                        .fill(ACCENT)
                        .rounding(Rounding::same(10.0))
                        .min_size(vec2(btn_w, 44.0)),
                );
                if go.clicked() || enter {
                    let t = std::mem::take(&mut self.input);
                    self.submit(t);
                    r.request_focus();
                }
            });
        });

        if let Some(link) = self.clip_offer.clone() {
            ui.add_space(6.0);
            egui::Frame::none()
                .fill(SURFACE0)
                .rounding(Rounding::same(10.0))
                .inner_margin(Margin::symmetric(14.0, 10.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("📋").size(18.0));
                        let short: String = link.chars().take(70).collect();
                        let more = if link.chars().count() > 70 { "…" } else { "" };
                        ui.label(RichText::new(format!("You copied a link: {short}{more}")).color(TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Not now").clicked() {
                                self.clip_offer = None;
                            }
                            if ui
                                .add(egui::Button::new(RichText::new("Download").color(CRUST).strong()).fill(GREEN).rounding(Rounding::same(8.0)))
                                .clicked()
                            {
                                self.clip_offer = None;
                                self.submit(link.clone());
                            }
                        });
                    });
                });
        }
    }

    fn stats_row(&mut self, ui: &mut egui::Ui, jobs: &[Arc<Job>]) {
        let s = self.settings();
        // honest speed-up: speed now vs. one lone connection, for running jobs that measured it
        let (mut sp, mut base) = (0.0, 0.0);
        for j in jobs {
            let b = j.baseline.load(Relaxed) as f64;
            if b > 0.0 && j.active.load(Relaxed) && j.snapshot().status == Status::Running {
                sp += self.tracks.get(&j.id()).map(|t| t.speed).unwrap_or(0.0);
                base += b;
            }
        }
        // more than 40× is never real (32 connections at most): hide it rather than show nonsense
        let boost = (base > 0.0).then(|| sp / base).filter(|b| *b <= 40.0);
        let done_boosts: Vec<f32> = jobs.iter().filter_map(|j| j.snapshot().boost).filter(|b| *b <= 40.0).collect();
        let avg_done = (!done_boosts.is_empty()).then(|| done_boosts.iter().sum::<f32>() / done_boosts.len() as f32);

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("speed now").size(13.0).color(OVERLAY));
                    ui.label(RichText::new(fmt_speed(self.total_speed)).font(FontId::new(30.0, bold())).color(TEXT));
                });
                ui.add_space(12.0);
                sparkline(ui, &self.history, vec2(ui.available_width().min(260.0).max(120.0), 52.0));
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    let (txt, col) = match (boost, avg_done) {
                        (Some(b), _) if b >= 1.15 => (format!("⚡ {:.1}× faster than your browser", b), YELLOW),
                        (_, Some(b)) if b >= 1.15 => (format!("⚡ on average {:.1}× faster than your browser", b), YELLOW),
                        _ => ("⚡ many connections at once".to_string(), OVERLAY),
                    };
                    ui.label(RichText::new(txt).size(17.0).color(col));
                    let total = if s.total_files == 0 {
                        "Finished downloads add up here".to_string()
                    } else {
                        format!(
                            "{} downloaded so far in {} file{}",
                            fmt_bytes(s.total_bytes),
                            s.total_files,
                            if s.total_files == 1 { "" } else { "s" }
                        )
                    };
                    ui.label(RichText::new(total).size(14.0).color(SUBTEXT));
                });
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, jobs: &[Arc<Job>]) {
        let count = |f: Filter| jobs.iter().filter(|j| matches_filter(j.snapshot().status, f)).count();
        ui.horizontal(|ui| {
            for (f, name) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Done, "Finished"), (Filter::Failed, "Failed")] {
                let n = count(f);
                let sel = self.filter == f;
                let b = egui::Button::new(RichText::new(format!("{name}  {n}")).color(if sel { CRUST } else { SUBTEXT }))
                    .fill(if sel { ACCENT } else { SURFACE0 })
                    .rounding(Rounding::same(18.0));
                if ui.add(b).clicked() {
                    self.filter = f;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("🧹 Clear finished").on_hover_text("Removes finished items from the list (the files stay)").clicked() {
                    self.eng.clear_finished();
                }
                if ui.button("⏵ Resume all").clicked() {
                    self.eng.resume_all();
                }
                if ui.button("⏸ Pause all").clicked() {
                    self.eng.pause_all();
                }
            });
        });
    }

    fn job_list(&mut self, ui: &mut egui::Ui, jobs: &[Arc<Job>]) {
        let shown: Vec<&Arc<Job>> = jobs.iter().rev().filter(|j| matches_filter(j.snapshot().status, self.filter)).collect();
        if jobs.is_empty() {
            self.empty_state(ui);
            return;
        }
        if shown.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| ui.label(RichText::new("Nothing here yet").size(18.0).color(OVERLAY)));
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for j in shown {
                self.job_card(ui, j);
                ui.add_space(8.0);
            }
        });
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(ui.available_height() * 0.12);
        ui.vertical_centered(|ui| {
            ui.add(egui::Image::new((self.logo.id(), vec2(96.0, 96.0))));
            ui.add_space(10.0);
            ui.label(RichText::new("Paste a link to start").font(FontId::new(24.0, bold())).color(TEXT));
            ui.add_space(4.0);
            ui.label(RichText::new("or just copy a link anywhere: GrabAll notices it").color(SUBTEXT));
            ui.add_space(14.0);
            let names = ["MEGA", "Gofile", "Pixeldrain", "MediaFire", "Google Drive", "Dropbox", "YouTube", "Kick", "Twitch", "X", "TikTok", "Direct links"];
            chip_rows(ui, &names, SUBTEXT);
        });
    }

    fn job_card(&mut self, ui: &mut egui::Ui, job: &Arc<Job>) {
        let r = job.snapshot();
        let done = job.done_bytes.load(Relaxed);
        let speed = self.tracks.get(&r.id).map(|t| t.speed).unwrap_or(0.0);
        let frac = if r.size > 0 { (done as f64 / r.size as f64).clamp(0.0, 1.0) } else { 0.0 };
        let conns = job.conns.load(Relaxed);
        let (bar, _) = status_color(r.status);

        let mut name_menu: Option<egui::Response> = None;
        egui::Frame::none()
            .fill(MANTLE)
            .rounding(Rounding::same(12.0))
            .stroke(Stroke::new(1.0_f32, SURFACE0))
            .inner_margin(Margin::symmetric(16.0, 12.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    badge(ui, &r.service);
                    ui.add_space(4.0);
                    let name_w = ui.available_width() - 190.0;
                    // right-click on the name opens the menu (a menu on the whole card
                    // would sit on top of the buttons and swallow their clicks)
                    let name_resp = ui
                        .allocate_ui(vec2(name_w.max(80.0), 24.0), |ui| {
                            ui.add(egui::Label::new(RichText::new(&r.name).size(17.0).color(TEXT)).truncate().sense(Sense::click()))
                        })
                        .inner;
                    name_menu = Some(name_resp);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.job_buttons(ui, job, &r));
                });
                ui.add_space(6.0);
                progress(ui, frac as f32, bar, r.status == Status::Running);
                ui.add_space(6.0);
                let line = self.status_line(job, &r, done, speed, frac, conns);
                ui.label(RichText::new(line.0).size(14.5).color(line.1));
            });

        let Some(resp) = name_menu else { return };
        resp.context_menu(|ui| {
            if ui.button("📋 Copy link").clicked() {
                if let Some(c) = self.clipboard.as_mut() {
                    let _ = c.set_text(r.link.split("::").next().unwrap_or(&r.link).to_string());
                    self.clip_seen = r.link.clone();
                }
                ui.close_menu();
            }
            if ui.button("📂 Show in folder").clicked() {
                reveal(&r.path);
                ui.close_menu();
            }
            if ui.button("✖ Remove from list").clicked() {
                self.eng.remove(r.id, false);
                ui.close_menu();
            }
        });
    }

    fn job_buttons(&mut self, ui: &mut egui::Ui, job: &Arc<Job>, r: &graball::engine::Record) {
        let id = r.id;
        if self.confirm_remove == Some(id) {
            if small_btn(ui, "No", SURFACE1).clicked() {
                self.confirm_remove = None;
            }
            if small_btn(ui, "Delete", RED).clicked() {
                self.eng.remove(id, true);
                self.confirm_remove = None;
            }
            ui.label(RichText::new("Delete the partial file?").color(RED));
            return;
        }
        if icon_btn(ui, "✖", "Remove").clicked() {
            if r.status == Status::Done {
                self.eng.remove(id, false);
            } else {
                self.confirm_remove = Some(id);
            }
        }
        match r.status {
            Status::Done => {
                if icon_btn(ui, "#", "Copy SHA-256 (to verify the file)").clicked() {
                    let path = r.path.clone();
                    let name = r.name.clone();
                    let out = self.hashes.clone();
                    self.toast(BLUE, format!("Computing the SHA-256 of {name}…"));
                    std::thread::spawn(move || {
                        let res = sha256_file(&path).map_err(|e| e.to_string());
                        out.lock().unwrap().push((name, res));
                    });
                }
                if icon_btn(ui, "📂", "Show in folder").clicked() {
                    reveal(&r.path);
                }
                if small_btn(ui, "Open", GREEN).clicked() {
                    open_file(&r.path);
                }
            }
            Status::Failed => {
                if small_btn(ui, "⟳ Retry", PEACH).clicked() {
                    self.eng.resume(id);
                }
            }
            Status::Paused => {
                if small_btn(ui, "⏵ Resume", BLUE).clicked() {
                    self.eng.resume(id);
                }
            }
            _ => {
                let pausing = job.ctrl.load(Relaxed) != graball::engine::RUN;
                if !pausing && icon_btn(ui, "⏸", "Pause").clicked() {
                    self.eng.pause(id);
                }
            }
        }
    }

    fn status_line(&self, job: &Job, r: &graball::engine::Record, done: u64, speed: f64, frac: f64, conns: usize) -> (String, Color32) {
        let pct = (frac * 100.0).floor() as u32;
        let note = job.note.lock().unwrap().clone();
        match r.status {
            Status::Queued => (format!("Queued · {}", if r.size > 0 { fmt_bytes(r.size) } else { "unknown size".into() }), SUBTEXT),
            Status::Starting => (note.unwrap_or_else(|| "Preparing…".into()), SUBTEXT),
            Status::Running => {
                if job.ctrl.load(Relaxed) != graball::engine::RUN {
                    return ("Pausing…".into(), YELLOW);
                }
                if let Some(n) = note {
                    return (n, SUBTEXT);
                }
                let mut s = if r.size > 0 {
                    format!("{pct}%  ·  {} of {}", fmt_bytes(done), fmt_bytes(r.size))
                } else {
                    fmt_bytes(done)
                };
                s += &format!("  ·  {}", fmt_speed(speed));
                if r.size > 0 && speed > 1.0 {
                    let left = (r.size.saturating_sub(done)) as f64 / speed;
                    s += &format!("  ·  {} left", fmt_duration(left as u64));
                }
                if conns > 1 {
                    s += &format!("  ·  {conns} connections");
                }
                let base = job.baseline.load(Relaxed) as f64;
                if base > 0.0 && speed / base >= 1.15 && speed / base <= 40.0 {
                    s += &format!("  ·  ⚡ {:.1}×", speed / base);
                }
                (s, TEXT)
            }
            Status::Paused => (format!("Paused at {pct}% · {} of {}", fmt_bytes(done), fmt_bytes(r.size)), YELLOW),
            Status::QuotaWait => {
                let left = job.quota_until.load(Relaxed).saturating_sub(now_secs());
                (format!("MEGA free quota reached · resumes by itself in {}", fmt_duration(left)), PEACH)
            }
            Status::Verifying => ("Verifying the file integrity…".into(), TEAL),
            Status::Done => {
                let mut s = format!("✔ Done · {}", fmt_bytes(r.size));
                if r.verified == Some(true) {
                    s += " · verified";
                }
                if let Some(b) = r.boost.filter(|b| (1.15..=40.0).contains(b)) {
                    s += &format!(" · ⚡ {:.1}× faster than your browser", b);
                }
                if let Some(dir) = r.path.parent().and_then(|p| p.file_name()) {
                    s += &format!(" · in {}", dir.to_string_lossy());
                }
                (s, GREEN)
            }
            Status::Failed => (format!("✖ {}", r.error.clone().unwrap_or_else(|| "failed".into())), RED),
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        let mut s = self.settings();
        let before = s.clone();
        ui.horizontal(|ui| {
            let folder = s.dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| s.dest.to_string_lossy().into_owned());
            if ui
                .button(format!("📁 Save to: {folder}"))
                .on_hover_text(format!("{}\nClick to change", s.dest.display()))
                .clicked()
            {
                if let Some(p) = rfd::FileDialog::new().set_directory(&s.dest).pick_folder() {
                    s.dest = p;
                }
            }
            ui.add_space(8.0);
            ui.label(RichText::new("When done:").color(SUBTEXT));
            egui::ComboBox::from_id_salt("when_done")
                .selected_text(when_done_text(s.when_done))
                .width(170.0)
                .show_ui(ui, |ui| {
                    for w in [WhenDone::Nothing, WhenDone::Shutdown, WhenDone::Sleep, WhenDone::CloseApp] {
                        ui.selectable_value(&mut s.when_done, w, when_done_text(w));
                    }
                });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("ℹ About").clicked() {
                    self.show_about = !self.show_about;
                }
                if ui.button("⚙ Settings").clicked() {
                    self.show_settings = !self.show_settings;
                }
            });
        });
        if !same_settings(&s, &before) {
            self.eng.update_settings(s);
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let mut s = self.settings();
        let before = s.clone();
        egui::Window::new(RichText::new("Settings").font(FontId::new(20.0, bold())))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.spacing_mut().slider_width = 220.0;
                egui::Grid::new("settings").num_columns(2).spacing(vec2(18.0, 14.0)).show(ui, |ui| {
                    ui.label("Connections per file");
                    ui.add(egui::Slider::new(&mut s.conns, 1..=16));
                    ui.end_row();
                    ui.label("Downloads at the same time");
                    ui.add(egui::Slider::new(&mut s.parallel, 1..=6));
                    ui.end_row();
                    ui.label("Speed limit");
                    ui.horizontal(|ui| {
                        let mut on = s.speed_limit_kb > 0;
                        if ui.checkbox(&mut on, "").changed() {
                            s.speed_limit_kb = if on { 5 * 1024 } else { 0 };
                        }
                        if on {
                            let mut mb = s.speed_limit_kb as f64 / 1024.0;
                            if ui.add(egui::DragValue::new(&mut mb).range(0.1..=1000.0).speed(0.1).suffix(" MB/s")).changed() {
                                s.speed_limit_kb = ((mb * 1024.0) as u64).max(100);
                            }
                        } else {
                            ui.label(RichText::new("unlimited").color(SUBTEXT));
                        }
                    });
                    ui.end_row();
                });
                ui.add_space(10.0);
                ui.checkbox(&mut s.organize, "Sort into folders by type (Videos, Music, Programs…)");
                ui.checkbox(&mut s.watch_clipboard, "Notice when I copy a link");
                ui.checkbox(&mut s.keep_awake, "Keep the PC awake while downloading");
                ui.checkbox(&mut s.sound, "Play a sound when a download finishes");
                ui.add_space(10.0);
                ui.label(
                    RichText::new("Tip: 8 connections is the sweet spot for most servers. Videos use the official yt-dlp, installed automatically the first time.")
                        .size(13.5)
                        .color(OVERLAY),
                );
            });
        self.show_settings = open;
        if !same_settings(&s, &before) {
            self.eng.update_settings(s);
        }
    }

    fn about_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_about;
        egui::Window::new(RichText::new("About GrabAll").font(FontId::new(20.0, bold())))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(480.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new((self.logo.id(), vec2(64.0, 64.0))));
                    ui.vertical(|ui| {
                        ui.label(RichText::new(format!("GrabAll {}", env!("CARGO_PKG_VERSION"))).font(FontId::new(22.0, bold())));
                        ui.label(RichText::new("A lightweight download manager written in Rust").color(SUBTEXT));
                        ui.label(
                            RichText::new(format!("A single {} program · using {} of RAM right now", fmt_bytes(self.exe_size), fmt_bytes(self.mem)))
                                .color(TEAL),
                        );
                    });
                });
                ui.add_space(10.0);
                ui.label("Open source, MIT license. No ads, no tracking, no Java, no embedded browser.");
                if !REPO.is_empty() {
                    ui.hyperlink_to(RichText::new("Source code on GitHub").color(BLUE), REPO);
                }
                ui.add_space(6.0);
                ui.label(RichText::new("Videos: yt-dlp and ffmpeg, fetched from their official releases the first time.").size(13.5).color(OVERLAY));
                ui.add_space(12.0);
                egui::Frame::none().fill(SURFACE0).rounding(Rounding::same(10.0)).inner_margin(Margin::same(12.0)).show(ui, |ui| {
                    ui.label(RichText::new("☕ Like it? Buy me a coffee in Bitcoin").color(YELLOW).strong());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(BTC).monospace().size(13.5).color(TEXT));
                        if ui.button("Copy").clicked() {
                            if let Some(c) = self.clipboard.as_mut() {
                                let _ = c.set_text(BTC.to_string());
                                self.clip_seen = BTC.to_string();
                            }
                            self.toast(GREEN, "Address copied. Thank you!");
                        }
                    });
                });
            });
        self.show_about = open;
    }

    fn preview_window(&mut self, ctx: &egui::Context) {
        let Some(mut p) = self.preview.take() else { return };
        let mut keep = true;
        let mut accept = false;
        egui::Window::new(RichText::new(format!("Folder: {}", p.title)).font(FontId::new(20.0, bold())))
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(620.0, 440.0))
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let total: u64 = p.files.iter().zip(&p.selected).filter(|(_, s)| **s).map(|(f, _)| f.size).sum();
                let n = p.selected.iter().filter(|s| **s).count();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{n} of {} files · {}", p.files.len(), fmt_bytes(total))).color(SUBTEXT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("None").clicked() {
                            p.selected.iter_mut().for_each(|s| *s = false);
                        }
                        if ui.button("All").clicked() {
                            p.selected.iter_mut().for_each(|s| *s = true);
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical().max_height(ui.available_height() - 56.0).auto_shrink([false, false]).show(ui, |ui| {
                    for (f, sel) in p.files.iter().zip(p.selected.iter_mut()) {
                        ui.horizontal(|ui| {
                            let name = if f.rel_dir.is_empty() { f.name.clone() } else { format!("{}/{}", f.rel_dir, f.name) };
                            ui.checkbox(sel, "");
                            ui.label(RichText::new(category_icon(&f.name)).size(16.0));
                            ui.add(egui::Label::new(RichText::new(name).color(TEXT)).truncate());
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new(fmt_bytes(f.size)).color(SUBTEXT));
                            });
                        });
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let b = egui::Button::new(RichText::new(format!("⬇  Download {n} files")).color(CRUST).strong())
                            .fill(ACCENT)
                            .rounding(Rounding::same(10.0))
                            .min_size(vec2(180.0, 38.0));
                        if ui.add_enabled(n > 0, b).clicked() {
                            accept = true;
                        }
                    });
                });
            });
        if accept {
            self.eng.accept_preview(p);
        } else if keep {
            self.preview = Some(p);
        }
    }

    fn countdown_window(&mut self, ctx: &egui::Context) {
        let Some((what, at)) = self.countdown else { return };
        let total = if what == WhenDone::CloseApp { 5 } else { 60 };
        let left = total - at.elapsed().as_secs().min(total);
        if left == 0 {
            self.countdown = None;
            let mut s = self.settings();
            s.when_done = WhenDone::Nothing; // one time only
            self.eng.update_settings(s);
            self.eng.save();
            keep_awake(false);
            match what {
                WhenDone::CloseApp => ctx.send_viewport_cmd(ViewportCommand::Close),
                other => power_action(other),
            }
            return;
        }
        egui::Window::new(RichText::new("All done!").font(FontId::new(22.0, bold())))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let verb = match what {
                    WhenDone::Shutdown => "The PC will shut down",
                    WhenDone::Sleep => "The PC will go to sleep",
                    _ => "GrabAll will close",
                };
                ui.label(RichText::new(format!("{verb} in {left} seconds.")).size(18.0));
                ui.add_space(10.0);
                if ui
                    .add(egui::Button::new(RichText::new("Cancel").size(18.0).color(CRUST).strong()).fill(YELLOW).min_size(vec2(200.0, 42.0)))
                    .clicked()
                {
                    self.countdown = None;
                    let mut s = self.settings();
                    s.when_done = WhenDone::Nothing;
                    self.eng.update_settings(s);
                }
            });
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(6));
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -64.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(420.0);
                for t in &self.toasts {
                    let age = t.at.elapsed().as_secs_f32();
                    let alpha = if age > 5.0 { 1.0 - (age - 5.0) } else { 1.0 };
                    egui::Frame::none()
                        .fill(SURFACE0.gamma_multiply(alpha.max(0.0)))
                        .rounding(Rounding::same(10.0))
                        .stroke(Stroke::new(1.5_f32, t.color.gamma_multiply(alpha.max(0.0))))
                        .inner_margin(Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&t.text).color(TEXT.gamma_multiply(alpha.max(0.0))));
                        });
                    ui.add_space(6.0);
                }
            });
    }

    fn drops(&mut self, ctx: &egui::Context) {
        // .txt / .url files dropped on the window: download every link inside
        let dropped: Vec<egui::DroppedFile> = ctx.input(|i| i.raw.dropped_files.clone());
        for f in dropped {
            let text = if let Some(b) = f.bytes.as_ref() {
                String::from_utf8_lossy(b).into_owned()
            } else if let Some(p) = f.path.as_ref() {
                std::fs::read_to_string(p).unwrap_or_default()
            } else {
                String::new()
            };
            let text = text.replace("URL=", " ");
            if text.split_whitespace().any(hosts::looks_like_link) {
                self.submit(text);
            } else {
                self.toast(RED, "That file has no links in it");
            }
        }
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop")));
            painter.rect_filled(screen, Rounding::ZERO, CRUST.gamma_multiply(0.85));
            painter.rect_stroke(screen.shrink(18.0), Rounding::same(16.0), Stroke::new(3.0_f32, ACCENT));
            painter.text(screen.center(), Align2::CENTER_CENTER, "Drop to download the links in this file", FontId::new(26.0, bold()), TEXT);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
        let jobs = self.eng.jobs.lock().unwrap().clone();

        egui::TopBottomPanel::bottom("footer")
            .frame(egui::Frame::none().fill(MANTLE).inner_margin(Margin::symmetric(18.0, 10.0)))
            .show(ctx, |ui| self.footer(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BASE).inner_margin(Margin { left: 22.0, right: 22.0, top: 16.0, bottom: 10.0 }))
            .show(ctx, |ui| {
                self.header(ui);
                ui.add_space(12.0);
                self.input_row(ui);
                ui.add_space(10.0);
                if !jobs.is_empty() {
                    self.stats_row(ui, &jobs);
                    ui.add_space(10.0);
                    self.toolbar(ui, &jobs);
                    ui.add_space(8.0);
                }
                self.job_list(ui, &jobs);
            });

        self.settings_window(ctx);
        self.about_window(ctx);
        self.preview_window(ctx);
        self.countdown_window(ctx);
        self.drops(ctx);
        self.toasts(ctx);

        let busy = self.was_busy || self.countdown.is_some() || !self.toasts.is_empty();
        ctx.request_repaint_after(Duration::from_millis(if busy { 250 } else { 1000 }));
    }
}

// ----------------------------------------------------------------- helpers

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

fn setup_style(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let defaults = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut bold_list = defaults.clone();
    // Windows' own UI font looks native and covers every Latin accent
    let dir = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_default();
    let load = |f: &str| std::fs::read(format!("{dir}\\{f}")).ok();
    if let Some(b) = load("segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), FontData::from_owned(b));
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "segoe".into());
        bold_list.insert(0, "segoe".into());
    }
    if let Some(b) = load("seguisb.ttf").or_else(|| load("segoeuib.ttf")) {
        fonts.font_data.insert("segoe_bold".into(), FontData::from_owned(b));
        bold_list.insert(0, "segoe_bold".into());
    }
    if let Some(b) = load("seguisym.ttf") {
        // symbols like ⏵ ⏸ ⟳ when Segoe is used
        fonts.font_data.insert("segoe_sym".into(), FontData::from_owned(b));
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().push("segoe_sym".into());
        bold_list.push("segoe_sym".into());
    }
    fonts.families.insert(bold(), bold_list);
    ctx.set_fonts(fonts);

    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (TextStyle::Heading, FontId::new(26.0, bold())),
        (TextStyle::Body, FontId::proportional(16.0)),
        (TextStyle::Button, FontId::proportional(16.0)),
        (TextStyle::Small, FontId::proportional(13.0)),
        (TextStyle::Monospace, FontId::monospace(14.0)),
    ]
    .into();
    style.spacing.button_padding = vec2(14.0, 7.0);
    style.spacing.item_spacing = vec2(10.0, 8.0);
    style.spacing.interact_size.y = 32.0;

    let mut v = egui::Visuals::dark();
    v.panel_fill = BASE;
    v.window_fill = MANTLE;
    v.window_stroke = Stroke::new(1.0_f32, SURFACE1);
    v.window_rounding = Rounding::same(14.0);
    v.menu_rounding = Rounding::same(10.0);
    v.extreme_bg_color = CRUST;
    v.faint_bg_color = SURFACE0;
    v.override_text_color = None;
    v.hyperlink_color = BLUE;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    let r = Rounding::same(9.0);
    let w = &mut v.widgets;
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    w.noninteractive.bg_fill = MANTLE;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, SURFACE0);
    w.inactive.weak_bg_fill = SURFACE0;
    w.inactive.bg_fill = SURFACE0;
    w.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    w.inactive.bg_stroke = Stroke::NONE;
    w.inactive.rounding = r;
    w.hovered.weak_bg_fill = SURFACE1;
    w.hovered.bg_fill = SURFACE1;
    w.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
    w.hovered.bg_stroke = Stroke::new(1.0_f32, SURFACE2);
    w.hovered.rounding = r;
    w.active.weak_bg_fill = SURFACE2;
    w.active.bg_fill = SURFACE2;
    w.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
    w.active.rounding = r;
    w.open.weak_bg_fill = SURFACE1;
    w.open.rounding = r;
    style.visuals = v;
    ctx.set_style(style);
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::none()
        .fill(MANTLE)
        .rounding(Rounding::same(14.0))
        .stroke(Stroke::new(1.0_f32, SURFACE0))
        .inner_margin(Margin::symmetric(14.0, 12.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A small pill-shaped label (a non-clickable button keeps its natural size).
fn chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.add(
        egui::Button::new(RichText::new(text).size(13.5).color(color))
            .fill(color.gamma_multiply(0.14))
            .stroke(Stroke::NONE)
            .rounding(Rounding::same(14.0))
            .min_size(vec2(0.0, 28.0))
            .sense(Sense::hover()),
    );
}

fn chip_width(ui: &egui::Ui, text: &str) -> f32 {
    let w = ui.fonts(|f| f.layout_no_wrap(text.to_string(), FontId::proportional(13.5), TEXT).size().x);
    w + ui.spacing().button_padding.x * 2.0
}

/// A centred row of chips, broken into lines that fit.
fn chip_rows(ui: &mut egui::Ui, names: &[&str], color: Color32) {
    let gap = 8.0;
    let max = ui.available_width().min(680.0);
    let mut rows: Vec<Vec<&str>> = vec![vec![]];
    let mut used = 0.0;
    for n in names {
        let w = chip_width(ui, n) + gap;
        if used + w > max && !rows.last().unwrap().is_empty() {
            rows.push(vec![]);
            used = 0.0;
        }
        rows.last_mut().unwrap().push(n);
        used += w;
    }
    for row in rows {
        let total: f32 = row.iter().map(|n| chip_width(ui, n) + gap).sum::<f32>() - gap;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
            for n in row {
                chip(ui, n, color);
            }
        });
    }
}

fn badge(ui: &mut egui::Ui, service: &str) {
    let c = match service {
        "MEGA" => RED,
        "Video" => PEACH,
        "Direct link" => OVERLAY,
        _ => BLUE,
    };
    egui::Frame::none()
        .fill(c.gamma_multiply(0.18))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(8.0, 2.0))
        .show(ui, |ui| {
            ui.label(RichText::new(service).size(12.5).color(c).strong());
        });
}

fn icon_btn(ui: &mut egui::Ui, icon: &str, tip: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(icon).size(16.0)).min_size(vec2(34.0, 32.0))).on_hover_text(tip)
}

fn small_btn(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(CRUST).strong())
            .fill(color)
            .rounding(Rounding::same(8.0))
            .min_size(vec2(0.0, 32.0)),
    )
}

fn progress(ui: &mut egui::Ui, frac: f32, color: Color32, running: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, Rounding::same(5.0), CRUST);
    if frac > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * frac).max(10.0));
        if running {
            // orange-to-gold gradient while downloading
            let mut mesh = Mesh::default();
            let i = mesh.vertices.len() as u32;
            mesh.colored_vertex(fill.left_top(), ACCENT);
            mesh.colored_vertex(fill.right_top(), YELLOW);
            mesh.colored_vertex(fill.right_bottom(), YELLOW);
            mesh.colored_vertex(fill.left_bottom(), ACCENT);
            mesh.add_triangle(i, i + 1, i + 2);
            mesh.add_triangle(i, i + 2, i + 3);
            p.add(Shape::mesh(mesh));
            // round the ends by painting the background corners back
            p.rect_stroke(rect, Rounding::same(5.0), Stroke::new(2.0_f32, MANTLE));
        } else {
            p.rect_filled(fill, Rounding::same(5.0), color);
        }
    }
}

fn sparkline(ui: &mut egui::Ui, data: &VecDeque<f32>, size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, Rounding::same(8.0), CRUST);
    let max = data.iter().cloned().fold(1.0f32, f32::max);
    let n = data.len().max(2);
    let pts: Vec<egui::Pos2> = data
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.left() + 4.0 + (rect.width() - 8.0) * i as f32 / (n - 1) as f32;
            let y = rect.bottom() - 4.0 - (rect.height() - 8.0) * (v / max);
            pos2(x, y)
        })
        .collect();
    let mut mesh = Mesh::default();
    for w in pts.windows(2) {
        let i = mesh.vertices.len() as u32;
        let base = rect.bottom() - 4.0;
        mesh.colored_vertex(w[0], ACCENT.gamma_multiply(0.35));
        mesh.colored_vertex(w[1], ACCENT.gamma_multiply(0.35));
        mesh.colored_vertex(pos2(w[1].x, base), ACCENT.gamma_multiply(0.02));
        mesh.colored_vertex(pos2(w[0].x, base), ACCENT.gamma_multiply(0.02));
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i, i + 2, i + 3);
    }
    p.add(Shape::mesh(mesh));
    p.add(Shape::line(pts, Stroke::new(2.0_f32, ACCENT)));
}

fn status_color(s: Status) -> (Color32, &'static str) {
    match s {
        Status::Queued => (SURFACE2, "queued"),
        Status::Starting => (BLUE, "starting"),
        Status::Running => (BLUE, "downloading"),
        Status::Paused => (YELLOW, "paused"),
        Status::QuotaWait => (PEACH, "waiting"),
        Status::Verifying => (TEAL, "verifying"),
        Status::Done => (GREEN, "done"),
        Status::Failed => (RED, "error"),
    }
}

fn matches_filter(s: Status, f: Filter) -> bool {
    match f {
        Filter::All => true,
        Filter::Active => !matches!(s, Status::Done | Status::Failed),
        Filter::Done => s == Status::Done,
        Filter::Failed => s == Status::Failed,
    }
}

fn when_done_text(w: WhenDone) -> &'static str {
    match w {
        WhenDone::Nothing => "Do nothing",
        WhenDone::Shutdown => "Shut down the PC",
        WhenDone::Sleep => "Put the PC to sleep",
        WhenDone::CloseApp => "Close GrabAll",
    }
}

fn category_icon(name: &str) -> &'static str {
    match category_for(name) {
        "Videos" => "🎬",
        "Music" => "🎵",
        "Pictures" => "🖼",
        "Archives" => "📦",
        "Programs" => "💿",
        "Documents" => "📄",
        _ => "📁",
    }
}

fn same_settings(a: &Settings, b: &Settings) -> bool {
    serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
}
