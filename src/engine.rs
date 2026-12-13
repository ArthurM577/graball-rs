//! The download engine: a queue of jobs, each split into pieces fetched over
//! several connections at once, saved as they arrive so they can resume.

use crate::hosts::{self, Direct};
use crate::mega::{self, Api, ChunkMac, FileKey, Link, RemoteFile, UrlError};
use crate::util::*;
use aes::cipher::{KeyInit, KeyIvInit, StreamCipher};
use aes::Aes128;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

type Ctr = ctr::Ctr128BE<Aes128>;

/// Size of one piece handed to a connection.
const UNIT: u64 = 4 * 1024 * 1024;
const READ_BUF: usize = 256 * 1024;

pub const RUN: u8 = 0;
pub const PAUSE: u8 = 1;
pub const STOP: u8 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Source {
    Mega { handle: String, folder: Option<String>, aes: [u8; 16], nonce: [u8; 8], meta_mac: [u8; 8] },
    Http { url: String, headers: Vec<(String, String)>, ranges: bool, page: Option<String> },
    Video { url: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Queued,
    Starting,
    Running,
    Paused,
    QuotaWait,
    Verifying,
    Done,
    Failed,
}

impl Status {
    pub fn is_finished(self) -> bool {
        matches!(self, Status::Done | Status::Failed)
    }
}

/// Everything about a job that survives a restart (saved in jobs.json).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    pub link: String,
    pub service: String,
    pub source: Source,
    pub name: String,
    pub size: u64,
    pub path: PathBuf,
    pub status: Status,
    pub verified: Option<bool>,
    pub error: Option<String>,
    pub added: u64,
    pub finished: Option<u64>,
    /// How many times faster than a single connection (a browser) it was,
    /// measured on this very download.
    #[serde(default)]
    pub boost: Option<f32>,
}

/// A live job: its record plus counters the window reads every frame.
pub struct Job {
    pub rec: Mutex<Record>,
    pub done_bytes: AtomicU64,
    pub ctrl: AtomicU8,
    pub quota_until: AtomicU64,
    pub conns: AtomicUsize,
    pub active: AtomicBool,
    pub note: Mutex<Option<String>>,
    /// Speed of one lone connection, measured in the first seconds (bytes/s).
    pub baseline: AtomicU64,
}

impl Job {
    fn new(rec: Record) -> Self {
        Self {
            rec: Mutex::new(rec),
            done_bytes: AtomicU64::new(0),
            ctrl: AtomicU8::new(RUN),
            quota_until: AtomicU64::new(0),
            conns: AtomicUsize::new(0),
            active: AtomicBool::new(false),
            note: Mutex::new(None),
            baseline: AtomicU64::new(0),
        }
    }
    pub fn snapshot(&self) -> Record {
        self.rec.lock().unwrap().clone()
    }
    pub fn id(&self) -> u64 {
        self.rec.lock().unwrap().id
    }
    fn set_status(&self, s: Status) {
        self.rec.lock().unwrap().status = s;
    }
    fn status(&self) -> Status {
        self.rec.lock().unwrap().status
    }
    fn stopped(&self) -> bool {
        self.ctrl.load(Relaxed) != RUN
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub dest: PathBuf,
    pub conns: usize,
    pub parallel: usize,
    pub watch_clipboard: bool,
    pub organize: bool,
    /// KB/s, 0 = no limit
    pub speed_limit_kb: u64,
    /// What to do when the whole list is finished.
    pub when_done: WhenDone,
    /// Keep the PC from sleeping while something downloads.
    pub keep_awake: bool,
    /// Play a sound when a download finishes.
    pub sound: bool,
    /// Lifetime counters shown in the window.
    pub total_bytes: u64,
    pub total_files: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dest: default_download_dir(),
            conns: 8,
            parallel: 3,
            watch_clipboard: true,
            organize: true,
            speed_limit_kb: 0,
            when_done: WhenDone::Nothing,
            keep_awake: true,
            sound: true,
            total_bytes: 0,
            total_files: 0,
        }
    }
}

/// Files found in a shared folder, waiting for the user to pick.
pub struct FolderPreview {
    pub link: String,
    pub title: String,
    pub files: Vec<RemoteFile>,
    pub selected: Vec<bool>,
}

pub enum Notice {
    Info(String),
    Error(String),
    Done(String),
}

/// Shared speed limit for every connection (token bucket).
struct Limiter {
    rate: AtomicU64,
    state: Mutex<(f64, Instant)>,
}

impl Limiter {
    fn take(&self, n: usize) {
        let rate = self.rate.load(Relaxed);
        if rate == 0 {
            return;
        }
        let rate = rate as f64;
        let wait = {
            let mut st = self.state.lock().unwrap();
            let now = Instant::now();
            let elapsed = now.duration_since(st.1).as_secs_f64();
            st.1 = now;
            st.0 = (st.0 + elapsed * rate).min(rate);
            st.0 -= n as f64;
            if st.0 < 0.0 {
                -st.0 / rate
            } else {
                0.0
            }
        };
        if wait > 0.0 {
            thread::sleep(Duration::from_secs_f64(wait.min(2.0)));
        }
    }
}

pub struct Engine {
    pub jobs: Mutex<Vec<Arc<Job>>>,
    pub settings: Mutex<Settings>,
    pub previews: Mutex<Vec<FolderPreview>>,
    pub notices: Mutex<Vec<Notice>>,
    pub resolving: AtomicUsize,
    api: Api,
    http: ureq::Agent,
    data_dir: PathBuf,
    next_id: AtomicU64,
    dirty: AtomicBool,
    limiter: Limiter,
}

/// File-type folders used when "organize" is on.
pub fn category_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "flv" | "wmv" | "ts" | "mpg" | "mpeg" => "Videos",
        "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "opus" | "wma" => "Music",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "svg" | "tif" | "tiff" => "Pictures",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" => "Archives",
        "exe" | "msi" | "apk" | "dmg" | "appimage" | "deb" | "rpm" | "iso" | "msix" => "Programs",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "epub" | "csv" | "odt" | "md" => "Documents",
        _ => "Other",
    }
}

#[derive(Clone)]
struct Unit {
    start: u64,
    end: u64,
    c0: usize,
}

#[derive(Serialize, Deserialize)]
struct ResumeState {
    size: u64,
    done: Vec<bool>,
    macs: Vec<String>,
    #[serde(skip)]
    saved_at: Option<Instant>,
}

impl ResumeState {
    fn fresh(size: u64, units: usize, chunks: usize) -> Self {
        Self { size, done: vec![false; units], macs: vec![String::new(); chunks], saved_at: None }
    }
    fn load(p: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(p).ok()?).ok()
    }
    fn save(&mut self, p: &Path, force: bool) {
        let due = self.saved_at.map(|t| t.elapsed() > Duration::from_secs(2)).unwrap_or(true);
        if force || due {
            if let Ok(bytes) = serde_json::to_vec(self) {
                let tmp = p.with_extension("tmp");
                if fs::write(&tmp, bytes).is_ok() {
                    let _ = fs::rename(&tmp, p);
                }
            }
            self.saved_at = Some(Instant::now());
        }
    }
}

enum UnitErr {
    Stopped,
    Quota(u64),
    Expired,
    Net(String),
    Fatal(String),
}

#[cfg(windows)]
fn write_at(f: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

fn plan_units(rec: &Record) -> (Vec<Unit>, Vec<(u64, u64)>) {
    match &rec.source {
        Source::Mega { .. } => {
            let chunks = mega::chunk_bounds(rec.size);
            let mut units = Vec::new();
            let mut i = 0;
            while i < chunks.len() {
                let start = chunks[i].0;
                let c0 = i;
                while i < chunks.len() && chunks[i].1 - start < UNIT {
                    i += 1;
                }
                if i == chunks.len() {
                    i -= 1;
                }
                units.push(Unit { start, end: chunks[i].1, c0 });
                i += 1;
            }
            (units, chunks)
        }
        Source::Http { ranges: true, .. } if rec.size > 0 => {
            let mut units = Vec::new();
            let mut p = 0;
            while p < rec.size {
                let e = (p + UNIT).min(rec.size);
                units.push(Unit { start: p, end: e, c0: 0 });
                p = e;
            }
            (units, vec![])
        }
        _ => (vec![Unit { start: 0, end: if rec.size > 0 { rec.size } else { u64::MAX }, c0: 0 }], vec![]),
    }
}

fn filename_from_headers(r: &ureq::Response) -> Option<String> {
    let cd = r.header("Content-Disposition")?;
    if let Some(i) = cd.find("filename*=") {
        let v = cd[i + 10..].split(';').next()?.trim().trim_matches('"');
        let v = v.split("''").nth(1).unwrap_or(v);
        return Some(percent_decode(v));
    }
    let i = cd.find("filename=")?;
    let v = cd[i + 9..].split(';').next()?.trim().trim_matches('"');
    (!v.is_empty()).then(|| v.to_string())
}

fn filename_from_url(url: &str) -> Option<String> {
    let no_query = url.split(['?', '#']).next()?;
    let after_scheme = no_query.split_once("://").map(|x| x.1).unwrap_or(no_query);
    let path = after_scheme.split_once('/')?.1;
    let seg = path.trim_end_matches('/').rsplit('/').next()?;
    let name = percent_decode(seg);
    (!name.is_empty() && name.contains('.') && !name.contains("://")).then_some(name)
}

impl Engine {
    pub fn start() -> Arc<Self> {
        let data_dir = data_dir();
        let _ = fs::create_dir_all(&data_dir);
        let settings: Settings = fs::read(data_dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let records: Vec<Record> = fs::read(data_dir.join("jobs.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let next = records.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        let jobs: Vec<Arc<Job>> = records
            .into_iter()
            .map(|mut r| {
                if matches!(r.status, Status::Running | Status::Starting | Status::QuotaWait | Status::Verifying) {
                    r.status = Status::Queued;
                }
                let job = Job::new(r);
                // show how far a resumable job already got
                let rec = job.snapshot();
                if !rec.status.is_finished() {
                    if let Some(st) = ResumeState::load(&state_path(&rec.path)) {
                        let (units, _) = plan_units(&rec);
                        let done: u64 = units.iter().zip(&st.done).filter(|(_, d)| **d).map(|(u, _)| u.end - u.start).sum();
                        job.done_bytes.store(done, Relaxed);
                    }
                } else if rec.status == Status::Done {
                    job.done_bytes.store(rec.size, Relaxed);
                }
                Arc::new(job)
            })
            .collect();
        let limit = settings.speed_limit_kb * 1024;
        let eng = Arc::new(Self {
            jobs: Mutex::new(jobs),
            settings: Mutex::new(settings),
            previews: Mutex::new(Vec::new()),
            notices: Mutex::new(Vec::new()),
            resolving: AtomicUsize::new(0),
            api: Api::new(),
            http: ureq::AgentBuilder::new()
                // a stalled connection is dropped and retried quickly,
                // which also keeps "pause" responsive
                .timeout_connect(Duration::from_secs(12))
                .timeout_read(Duration::from_secs(15))
                .user_agent(mega::USER_AGENT)
                .max_idle_connections_per_host(32)
                .build(),
            data_dir,
            next_id: AtomicU64::new(next),
            dirty: AtomicBool::new(false),
            limiter: Limiter { rate: AtomicU64::new(limit), state: Mutex::new((0.0, Instant::now())) },
        });
        let e = eng.clone();
        thread::spawn(move || e.scheduler());
        eng
    }

    fn scheduler(self: Arc<Self>) {
        let mut last_save = Instant::now();
        loop {
            let parallel = self.settings.lock().unwrap().parallel.max(1);
            let jobs = self.jobs.lock().unwrap().clone();
            let mut free = parallel.saturating_sub(jobs.iter().filter(|j| j.active.load(Relaxed)).count());
            for job in jobs {
                if free == 0 {
                    break;
                }
                if !job.active.load(Relaxed) && job.status() == Status::Queued {
                    job.active.store(true, Relaxed);
                    free -= 1;
                    let me = self.clone();
                    thread::spawn(move || me.run(job));
                }
            }
            if self.dirty.swap(false, Relaxed) || last_save.elapsed() > Duration::from_secs(5) {
                self.save();
                last_save = Instant::now();
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn save(&self) {
        let recs: Vec<Record> = self.jobs.lock().unwrap().iter().map(|j| j.snapshot()).collect();
        if let Ok(b) = serde_json::to_vec_pretty(&recs) {
            let p = self.data_dir.join("jobs.json");
            let tmp = p.with_extension("tmp");
            if fs::write(&tmp, b).is_ok() {
                let _ = fs::rename(tmp, p);
            }
        }
        let s = self.settings.lock().unwrap().clone();
        if let Ok(b) = serde_json::to_vec_pretty(&s) {
            let _ = fs::write(self.data_dir.join("settings.json"), b);
        }
    }

    pub fn update_settings(&self, s: Settings) {
        self.limiter.rate.store(s.speed_limit_kb * 1024, Relaxed);
        *self.settings.lock().unwrap() = s;
        self.dirty.store(true, Relaxed);
    }

    fn notice(&self, n: Notice) {
        if let Notice::Done(_) = &n {
            if self.settings.lock().unwrap().sound {
                ding();
            }
        }
        self.notices.lock().unwrap().push(n);
    }

    fn count_finished(&self, bytes: u64) {
        let mut s = self.settings.lock().unwrap();
        s.total_bytes += bytes;
        s.total_files += 1;
        drop(s);
        self.dirty.store(true, Relaxed);
    }

    /// Anything still running or waiting in line?
    pub fn busy(&self) -> bool {
        self.resolving.load(Relaxed) > 0
            || self.jobs.lock().unwrap().iter().any(|j| {
                j.active.load(Relaxed) || matches!(j.status(), Status::Queued | Status::Starting | Status::Running | Status::QuotaWait | Status::Verifying)
            })
    }

    pub fn tools_dir(&self) -> PathBuf {
        self.data_dir.join("tools")
    }

    // ---------------------------------------------------------------- adding

    /// Accepts anything pasted: MEGA, host pages, video sites or direct links.
    pub fn add_link(self: &Arc<Self>, text: &str) {
        let links: Vec<String> = text
            .split_whitespace()
            .filter(|t| hosts::looks_like_link(t))
            .map(str::to_string)
            .collect();
        if links.is_empty() {
            self.notice(Notice::Error("that doesn't look like a link".into()));
            return;
        }
        for link in links {
            self.resolving.fetch_add(1, Relaxed);
            let me = self.clone();
            thread::spawn(move || {
                let r = catch_unwind(AssertUnwindSafe(|| me.resolve(&link)));
                me.resolving.fetch_sub(1, Relaxed);
                match r {
                    Ok(Err(e)) => me.notice(Notice::Error(e)),
                    Err(_) => me.notice(Notice::Error("internal error while reading the link".into())),
                    _ => {}
                }
            });
        }
    }

    /// True when the link is already in the list. A paused or failed copy is
    /// simply started again, so pasting a link twice means "continue".
    fn already_listed(&self, link: &str) -> bool {
        let found = self.jobs.lock().unwrap().iter().find(|j| j.rec.lock().unwrap().link == link).cloned();
        match found {
            None => false,
            Some(j) => {
                let st = j.status();
                if matches!(st, Status::Paused | Status::Failed) {
                    self.resume(j.id());
                    self.notice(Notice::Info(format!("continuing: {}", j.snapshot().name)));
                }
                true
            }
        }
    }

    fn resolve(self: &Arc<Self>, link: &str) -> Result<(), String> {
        if mega::is_mega(link) {
            return match mega::parse_link(link)? {
                Link::File { id, key } => {
                    if self.already_listed(link) {
                        return Ok(());
                    }
                    let fk = FileKey::from_raw(&key)?;
                    let f = self.api.file_info(&id, &fk)?;
                    self.add_mega_file(link.to_string(), &f, None);
                    Ok(())
                }
                Link::Folder { id, key, sub } => {
                    let (title, files) = self.api.folder_files(&id, &key, sub.as_deref())?;
                    if files.is_empty() {
                        return Err("this MEGA folder is empty".into());
                    }
                    if files.len() == 1 {
                        let f = &files[0];
                        self.add_mega_file(format!("{link}::{}", f.handle), f, None);
                        return Ok(());
                    }
                    let n = files.len();
                    self.previews.lock().unwrap().push(FolderPreview {
                        link: link.to_string(),
                        title,
                        selected: vec![true; n],
                        files,
                    });
                    Ok(())
                }
            };
        }
        if hosts::is_video_site(link) {
            if self.already_listed(link) {
                return Ok(());
            }
            let dest = self.dest_for("video.mp4", None);
            self.push(Record {
                id: 0,
                link: link.to_string(),
                service: "Video".into(),
                source: Source::Video { url: link.to_string() },
                name: "Getting the video title…".into(),
                size: 0,
                path: dest,
                status: Status::Queued,
                verified: None,
                error: None,
                added: now_secs(),
                finished: None,
                boost: None,
            });
            return Ok(());
        }
        let service = hosts::service_name(link).to_string();
        let directs = hosts::resolve(link)?;
        let page = (service != "Direct link").then(|| link.to_string());
        let many = directs.len() > 1;
        for d in directs {
            let key = if many { format!("{link}::{}", d.url) } else { link.to_string() };
            if self.already_listed(&key) {
                continue;
            }
            let (name, size, ranges, url) = self.probe(&d)?;
            let path = self.dest_for(&name, None);
            self.push(Record {
                id: 0,
                link: key,
                service: service.clone(),
                source: Source::Http { url, headers: d.headers.clone(), ranges, page: page.clone() },
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name),
                size,
                path,
                status: Status::Queued,
                verified: None,
                error: None,
                added: now_secs(),
                finished: None,
                boost: None,
            });
        }
        Ok(())
    }

    /// Asks the server for name, size and whether it can send pieces.
    fn probe(&self, d: &Direct) -> Result<(String, u64, bool, String), String> {
        let mut req = self.http.get(&d.url).set("Range", "bytes=0-0");
        for (k, v) in &d.headers {
            req = req.set(k, v);
        }
        let r = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(416, _)) => {
                return Ok((d.name.clone().unwrap_or_else(|| "download".into()), 0, false, d.url.clone()))
            }
            Err(ureq::Error::Status(c, _)) => return Err(format!("the server refused the link (error {c})")),
            Err(e) => return Err(format!("couldn't open the link: {e}")),
        };
        let final_url = r.get_url().to_string();
        let ctype = r.header("Content-Type").unwrap_or("").to_ascii_lowercase();
        if ctype.starts_with("text/html") {
            return Err("this link opens a web page, not a file".into());
        }
        let name = filename_from_headers(&r)
            .or_else(|| d.name.clone())
            .or_else(|| filename_from_url(&final_url))
            .or_else(|| filename_from_url(&d.url))
            .unwrap_or_else(|| "download".into());
        let (size, ranges) = if r.status() == 206 {
            let total = r
                .header("Content-Range")
                .and_then(|c| c.rsplit('/').next())
                .and_then(|t| t.trim().parse::<u64>().ok())
                .unwrap_or(0);
            (total, total > 0)
        } else {
            (r.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0), false)
        };
        drop(r);
        Ok((sanitize_name(&name), size, ranges, final_url))
    }

    fn dest_for(&self, name: &str, rel_dir: Option<&str>) -> PathBuf {
        let s = self.settings.lock().unwrap().clone();
        let mut dir = s.dest.clone();
        match rel_dir {
            Some(rel) if !rel.is_empty() => dir.push(sanitize_rel_dir(rel)),
            _ if s.organize => dir.push(category_for(name)),
            _ => {}
        }
        let taken: Vec<PathBuf> = self.jobs.lock().unwrap().iter().map(|j| j.rec.lock().unwrap().path.clone()).collect();
        unique_path(&dir, &sanitize_name(name), &taken)
    }

    fn add_mega_file(&self, link: String, f: &RemoteFile, rel: Option<&str>) {
        let rel = rel.or((!f.rel_dir.is_empty()).then_some(f.rel_dir.as_str()));
        let path = self.dest_for(&f.name, rel);
        self.push(Record {
            id: 0,
            link,
            service: "MEGA".into(),
            source: Source::Mega {
                handle: f.handle.clone(),
                folder: f.folder.clone(),
                aes: f.key.aes,
                nonce: f.key.nonce,
                meta_mac: f.key.meta_mac,
            },
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.name.clone()),
            size: f.size,
            path,
            status: Status::Queued,
            verified: None,
            error: None,
            added: now_secs(),
            finished: None,
                boost: None,
        });
    }

    /// Adds the files the user ticked in a folder preview.
    pub fn accept_preview(&self, p: FolderPreview) {
        let mut n = 0;
        for (f, sel) in p.files.iter().zip(&p.selected) {
            if *sel {
                let key = format!("{}::{}", p.link, f.handle);
                if !self.already_listed(&key) {
                    self.add_mega_file(key, f, None);
                    n += 1;
                }
            }
        }
        self.notice(Notice::Info(format!("{n} files from folder \"{}\" were queued", p.title)));
    }

    fn push(&self, mut rec: Record) {
        rec.id = self.next_id.fetch_add(1, Relaxed);
        self.jobs.lock().unwrap().push(Arc::new(Job::new(rec)));
        self.dirty.store(true, Relaxed);
    }

    // -------------------------------------------------------------- controls

    fn find(&self, id: u64) -> Option<Arc<Job>> {
        self.jobs.lock().unwrap().iter().find(|j| j.id() == id).cloned()
    }

    pub fn pause(&self, id: u64) {
        if let Some(j) = self.find(id) {
            j.ctrl.store(PAUSE, Relaxed);
            if !j.active.load(Relaxed) && !j.status().is_finished() {
                j.set_status(Status::Paused);
            }
            self.dirty.store(true, Relaxed);
        }
    }

    pub fn resume(&self, id: u64) {
        if let Some(j) = self.find(id) {
            let mut r = j.rec.lock().unwrap();
            if matches!(r.status, Status::Paused | Status::Failed) {
                r.status = Status::Queued;
                r.error = None;
                j.ctrl.store(RUN, Relaxed);
            }
            self.dirty.store(true, Relaxed);
        }
    }

    pub fn pause_all(&self) {
        let ids: Vec<u64> = self.jobs.lock().unwrap().iter().map(|j| j.id()).collect();
        for id in ids {
            self.pause(id);
        }
    }

    pub fn resume_all(&self) {
        let ids: Vec<u64> = self.jobs.lock().unwrap().iter().filter(|j| j.status() == Status::Paused).map(|j| j.id()).collect();
        for id in ids {
            self.resume(id);
        }
    }

    /// Removes from the list; `delete_partial` also deletes unfinished pieces.
    pub fn remove(&self, id: u64, delete_partial: bool) {
        let Some(j) = self.find(id) else { return };
        j.ctrl.store(STOP, Relaxed);
        self.jobs.lock().unwrap().retain(|x| x.id() != id);
        self.dirty.store(true, Relaxed);
        if delete_partial {
            thread::spawn(move || {
                for _ in 0..100 {
                    if !j.active.load(Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                let r = j.snapshot();
                if r.status != Status::Done {
                    let _ = fs::remove_file(part_path(&r.path));
                    let _ = fs::remove_file(state_path(&r.path));
                }
            });
        }
    }

    pub fn clear_finished(&self) {
        self.jobs.lock().unwrap().retain(|j| j.status() != Status::Done);
        self.dirty.store(true, Relaxed);
    }

    // --------------------------------------------------------------- running

    fn run(self: Arc<Self>, job: Arc<Job>) {
        job.ctrl.store(RUN, Relaxed);
        let r = catch_unwind(AssertUnwindSafe(|| match job.snapshot().source {
            Source::Video { .. } => self.run_video(&job),
            _ => self.run_file(&job),
        }));
        let err = match r {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(_) => Some("internal error during the download".into()),
        };
        if let Some(e) = err {
            if job.ctrl.load(Relaxed) == RUN {
                let mut rec = job.rec.lock().unwrap();
                rec.status = Status::Failed;
                rec.error = Some(e.clone());
                drop(rec);
                self.notice(Notice::Error(format!("{}: {e}", job.snapshot().name)));
            } else if job.ctrl.load(Relaxed) == PAUSE {
                job.set_status(Status::Paused);
            }
        }
        job.conns.store(0, Relaxed);
        job.active.store(false, Relaxed);
        self.dirty.store(true, Relaxed);
    }

    /// MEGA addresses are temporary, so they are always asked again;
    /// host pages are only resolved again when the old address stops working.
    fn fresh_url(&self, rec: &Record, renew: bool) -> Result<String, UnitErr> {
        match &rec.source {
            Source::Mega { handle, folder, .. } => match self.api.download_url(handle, folder.as_deref()) {
                Ok(u) => Ok(u),
                Err(UrlError::Quota(s)) => Err(UnitErr::Quota(s)),
                Err(UrlError::Other(e)) => Err(UnitErr::Fatal(e)),
            },
            Source::Http { url, page, .. } => {
                if let (true, Some(p)) = (renew, page) {
                    if let Ok(list) = hosts::resolve(p) {
                        if list.len() == 1 {
                            return Ok(list[0].url.clone());
                        }
                    }
                }
                Ok(url.clone())
            }
            Source::Video { url } => Ok(url.clone()),
        }
    }

    fn run_file(&self, job: &Job) -> Result<(), String> {
        job.set_status(Status::Starting);
        let rec = job.snapshot();
        if let Some(parent) = rec.path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("couldn't create the folder: {e}"))?;
        }
        let part = part_path(&rec.path);
        let statep = state_path(&rec.path);
        let (units, chunks) = plan_units(&rec);
        let resumable = units.len() > 1 || matches!(rec.source, Source::Mega { .. });

        let mut st = ResumeState::load(&statep)
            .filter(|s| resumable && s.size == rec.size && s.done.len() == units.len() && s.macs.len() == chunks.len() && part.exists())
            .unwrap_or_else(|| ResumeState::fresh(rec.size, units.len(), chunks.len()));
        let fresh = !st.done.iter().any(|d| *d);
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .truncate(false)
            .open(&part)
            .map_err(|e| format!("couldn't create the file: {e}"))?;
        if fresh {
            let _ = file.set_len(0);
        }
        let done: u64 = units.iter().zip(&st.done).filter(|(_, d)| **d).map(|(u, _)| u.end.min(rec.size.max(u.start)) - u.start).sum();
        job.done_bytes.store(done, Relaxed);

        // quota or url problems before the first byte
        let url = loop {
            match self.fresh_url(&rec, false) {
                Ok(u) => break u,
                Err(UnitErr::Quota(secs)) => {
                    job.quota_until.store(now_secs() + secs, Relaxed);
                    job.set_status(Status::QuotaWait);
                    while now_secs() < job.quota_until.load(Relaxed) {
                        if job.stopped() {
                            if job.ctrl.load(Relaxed) == PAUSE {
                                job.set_status(Status::Paused);
                            }
                            return Ok(());
                        }
                        thread::sleep(Duration::from_millis(500));
                    }
                }
                Err(UnitErr::Fatal(e)) | Err(UnitErr::Net(e)) => return Err(e),
                Err(_) => return Err("couldn't get the file address".into()),
            }
        };
        let url = RwLock::new(url);
        job.set_status(Status::Running);
        if rec.size == 0 && units.first().map(|u| u.end != u64::MAX).unwrap_or(true) {
            st.done.iter_mut().for_each(|d| *d = true);
        }

        let queue: Mutex<VecDeque<usize>> = Mutex::new((0..units.len()).filter(|i| !st.done[*i]).collect());
        let st = Mutex::new(st);
        let fatal: Mutex<Option<String>> = Mutex::new(None);
        let conns = if resumable { self.settings.lock().unwrap().conns.clamp(1, 32) } else { 1 };
        let workers = conns.min(queue.lock().unwrap().len()).max(1);

        // Honest speed-up figure: the first seconds run on ONE connection
        // (what a browser does), then the others join and we compare.
        let measure = workers > 1 && rec.size > 3 * UNIT;
        let ramp = AtomicBool::new(!measure);
        job.baseline.store(0, Relaxed);
        let t_start = Instant::now();
        let b_start = job.done_bytes.load(Relaxed);
        {
            let (rec, units, chunks, queue, st, url, file, fatal, statep, ramp) =
                (&rec, &units, &chunks, &queue, &st, &url, &file, &fatal, &statep, &ramp);
            thread::scope(|s| {
                if measure {
                    s.spawn(move || {
                        let wait = |until: Duration| {
                            while t_start.elapsed() < until {
                                if job.stopped() || queue.lock().unwrap().is_empty() {
                                    return false;
                                }
                                thread::sleep(Duration::from_millis(50));
                            }
                            true
                        };
                        if wait(Duration::from_millis(800)) {
                            let d0 = job.done_bytes.load(Relaxed);
                            let t0 = t_start.elapsed();
                            if wait(Duration::from_millis(2300)) {
                                let dt = (t_start.elapsed() - t0).as_secs_f64();
                                let got = job.done_bytes.load(Relaxed).saturating_sub(d0);
                                let bps = got as f64 / dt;
                                // only a clean measurement counts: enough data and no quota pause in the middle
                                if got >= 256 * 1024 && job.quota_until.load(Relaxed) <= now_secs() {
                                    job.baseline.store(bps as u64, Relaxed);
                                }
                            }
                        }
                        ramp.store(true, Relaxed);
                    });
                }
                for k in 0..workers {
                    s.spawn(move || {
                        if k > 0 {
                            while !ramp.load(Relaxed) && !job.stopped() && t_start.elapsed() < Duration::from_secs(4) {
                                thread::sleep(Duration::from_millis(50));
                            }
                        }
                        self.worker(job, rec, units, chunks, queue, st, url, file, fatal, statep)
                    });
                }
            });
        }
        let elapsed = t_start.elapsed().as_secs_f64();
        let base = job.baseline.load(Relaxed) as f64;
        let boost = (base > 0.0 && elapsed > 0.0)
            .then(|| ((job.done_bytes.load(Relaxed).saturating_sub(b_start)) as f64 / elapsed / base) as f32)
            .filter(|b| *b <= workers as f32 + 1.0);
        job.conns.store(0, Relaxed);
        let mut st = st.into_inner().unwrap();
        st.save(&statep, true);

        if let Some(e) = fatal.into_inner().unwrap() {
            return Err(e);
        }
        match job.ctrl.load(Relaxed) {
            PAUSE => {
                job.set_status(Status::Paused);
                return Ok(());
            }
            STOP => return Ok(()),
            _ => {}
        }
        if !st.done.iter().all(|d| *d) {
            return Err("the download stopped before the end".into());
        }
        drop(file);

        let mut verified = None;
        if let Source::Mega { aes, meta_mac, .. } = &rec.source {
            job.set_status(Status::Verifying);
            let macs: Option<Vec<[u8; 16]>> = st.macs.iter().map(|m| unhex16(m)).collect();
            let ok = macs.map(|m| mega::condensed_mac(aes, &m) == *meta_mac).unwrap_or(false);
            if !ok && rec.size > 0 {
                let _ = fs::remove_file(&statep);
                let _ = fs::remove_file(&part);
                return Err("the file arrived damaged (MEGA's integrity check failed). Click retry".into());
            }
            verified = Some(true);
        }

        let mut final_path = rec.path.clone();
        if final_path.exists() {
            let dir = final_path.parent().map(Path::to_path_buf).unwrap_or_default();
            let name = final_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            final_path = unique_path(&dir, &name, &[]);
        }
        fs::rename(&part, &final_path).map_err(|e| format!("couldn't finish the file: {e}"))?;
        let _ = fs::remove_file(&statep);
        {
            let mut r = job.rec.lock().unwrap();
            r.path = final_path.clone();
            r.name = final_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(r.name.clone());
            r.status = Status::Done;
            r.verified = verified;
            r.boost = boost;
            r.finished = Some(now_secs());
            if r.size == 0 {
                r.size = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
            }
            job.done_bytes.store(r.size, Relaxed);
        }
        self.count_finished(job.snapshot().size);
        self.notice(Notice::Done(job.snapshot().name));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn worker(
        &self,
        job: &Job,
        rec: &Record,
        units: &[Unit],
        chunks: &[(u64, u64)],
        queue: &Mutex<VecDeque<usize>>,
        st: &Mutex<ResumeState>,
        url: &RwLock<String>,
        file: &File,
        fatal: &Mutex<Option<String>>,
        statep: &Path,
    ) {
        job.conns.fetch_add(1, Relaxed);
        'outer: loop {
            if job.stopped() || fatal.lock().unwrap().is_some() {
                break;
            }
            let qu = job.quota_until.load(Relaxed);
            if qu > now_secs() {
                job.set_status(Status::QuotaWait);
                thread::sleep(Duration::from_millis(500));
                continue;
            } else if job.status() == Status::QuotaWait {
                job.set_status(Status::Running);
            }
            let Some(i) = queue.lock().unwrap().pop_front() else { break };
            let u = &units[i];
            let mut attempt = 0u32;
            loop {
                let cur = url.read().unwrap().clone();
                match self.fetch_unit(job, rec, u, chunks, &cur, file) {
                    Ok(macs) => {
                        let mut s = st.lock().unwrap();
                        s.done[i] = true;
                        for (k, m) in macs.iter().enumerate() {
                            s.macs[u.c0 + k] = hex(m);
                        }
                        s.save(statep, false);
                        continue 'outer;
                    }
                    Err(UnitErr::Stopped) => {
                        queue.lock().unwrap().push_front(i);
                        break 'outer;
                    }
                    Err(UnitErr::Quota(secs)) => {
                        job.quota_until.fetch_max(now_secs() + secs, Relaxed);
                        job.baseline.store(0, Relaxed); // a paused download is not a fair comparison
                        queue.lock().unwrap().push_front(i);
                        continue 'outer;
                    }
                    Err(UnitErr::Expired) => {
                        attempt += 1;
                        if attempt > 5 {
                            *fatal.lock().unwrap() = Some("the link expired and couldn't be renewed".into());
                            break 'outer;
                        }
                        match self.fresh_url(rec, true) {
                            Ok(nu) => *url.write().unwrap() = nu,
                            Err(UnitErr::Quota(secs)) => {
                                job.quota_until.fetch_max(now_secs() + secs, Relaxed);
                                job.baseline.store(0, Relaxed);
                                queue.lock().unwrap().push_front(i);
                                continue 'outer;
                            }
                            Err(_) => {}
                        }
                        thread::sleep(Duration::from_secs(1));
                    }
                    Err(UnitErr::Net(e)) => {
                        attempt += 1;
                        if attempt > 10 {
                            *fatal.lock().unwrap() = Some(format!("the connection dropped too many times ({e})"));
                            break 'outer;
                        }
                        let wait = Duration::from_secs((1u64 << attempt.min(5)).min(30));
                        let t0 = Instant::now();
                        while t0.elapsed() < wait {
                            if job.stopped() {
                                queue.lock().unwrap().push_front(i);
                                break 'outer;
                            }
                            thread::sleep(Duration::from_millis(200));
                        }
                    }
                    Err(UnitErr::Fatal(e)) => {
                        *fatal.lock().unwrap() = Some(e);
                        break 'outer;
                    }
                }
            }
        }
        job.conns.fetch_sub(1, Relaxed);
    }

    fn fetch_unit(&self, job: &Job, rec: &Record, u: &Unit, chunks: &[(u64, u64)], url: &str, file: &File) -> Result<Vec<[u8; 16]>, UnitErr> {
        let unknown_end = u.end == u64::MAX;
        let req = match &rec.source {
            Source::Mega { .. } => self.http.get(&format!("{url}/{}-{}", u.start, u.end - 1)),
            Source::Http { headers, ranges, .. } => {
                let mut r = self.http.get(url);
                for (k, v) in headers {
                    r = r.set(k, v);
                }
                if *ranges {
                    r = r.set("Range", &format!("bytes={}-{}", u.start, u.end - 1));
                }
                r
            }
            Source::Video { .. } => return Err(UnitErr::Fatal("wrong kind".into())),
        };
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(509, r)) => {
                let secs = r.header("X-MEGA-Time-Left").and_then(|v| v.trim().parse().ok()).unwrap_or(1800);
                return Err(UnitErr::Quota(secs));
            }
            Err(ureq::Error::Status(c, _)) if matches!(c, 403 | 404 | 410) => return Err(UnitErr::Expired),
            Err(ureq::Error::Status(c, _)) => return Err(UnitErr::Net(format!("server error {c}"))),
            Err(e) => return Err(UnitErr::Net(e.to_string())),
        };
        if let Source::Http { ranges: true, .. } = rec.source {
            if resp.status() != 206 {
                return Err(UnitErr::Fatal("the server stopped accepting downloads in pieces".into()));
            }
        }

        let mega = match &rec.source {
            Source::Mega { aes, nonce, .. } => Some((*aes, *nonce)),
            _ => None,
        };
        let mut ctr = mega.map(|(k, n)| {
            let mut iv = [0u8; 16];
            iv[..8].copy_from_slice(&n);
            iv[8..].copy_from_slice(&(u.start / 16).to_be_bytes());
            Ctr::new((&k).into(), (&iv).into())
        });
        let cipher = mega.map(|(k, _)| Aes128::new((&k).into()));
        let nonce = mega.map(|(_, n)| n).unwrap_or_default();
        let mut mac = ChunkMac::new(&nonce);
        let mut macs = Vec::new();
        let mut ci = u.c0;

        let mut rd = resp.into_reader();
        let mut buf = vec![0u8; READ_BUF];
        let mut pos = u.start;
        let mut got = 0u64;
        let undo = |got: u64| {
            job.done_bytes.fetch_sub(got, Relaxed);
        };
        loop {
            if job.stopped() {
                undo(got);
                return Err(UnitErr::Stopped);
            }
            let want = if unknown_end { buf.len() } else { (u.end - pos).min(buf.len() as u64) as usize };
            if want == 0 {
                break;
            }
            let n = match rd.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    undo(got);
                    return Err(UnitErr::Net(e.to_string()));
                }
            };
            let data = &mut buf[..n];
            if let Some(c) = ctr.as_mut() {
                c.apply_keystream(data);
            }
            if let Err(e) = write_at(file, data, pos) {
                undo(got);
                return Err(UnitErr::Fatal(format!("couldn't write to disk: {e}")));
            }
            if let Some(c) = &cipher {
                let mut off = 0usize;
                while off < n {
                    let chunk_end = chunks[ci].1;
                    let here = pos + off as u64;
                    let take = ((chunk_end - here) as usize).min(n - off);
                    mac.update(c, &data[off..off + take]);
                    off += take;
                    if here + take as u64 == chunk_end {
                        let done = std::mem::replace(&mut mac, ChunkMac::new(&nonce));
                        macs.push(done.finish(c));
                        ci += 1;
                    }
                }
            }
            pos += n as u64;
            got += n as u64;
            job.done_bytes.fetch_add(n as u64, Relaxed);
            self.limiter.take(n);
        }
        if !unknown_end && pos != u.end {
            undo(got);
            return Err(UnitErr::Net("the connection was cut midway".into()));
        }
        if unknown_end {
            job.rec.lock().unwrap().size = pos;
        }
        Ok(macs)
    }

    // ---------------------------------------------------------------- videos

    /// yt-dlp, the open-source video downloader, fetched from its official
    /// GitHub release the first time a video link is added.
    fn ensure_ytdlp(&self, job: &Job) -> Result<PathBuf, String> {
        let dir = self.tools_dir();
        let exe = dir.join(if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" });
        if exe.exists() {
            return Ok(exe);
        }
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        *job.note.lock().unwrap() = Some("Installing the official yt-dlp (first time only)…".into());
        let url = if cfg!(windows) {
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
        } else {
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp"
        };
        let resp = self.http.get(url).call().map_err(|e| format!("couldn't download yt-dlp: {e}"))?;
        let tmp = exe.with_extension("download");
        let mut out = File::create(&tmp).map_err(|e| e.to_string())?;
        std::io::copy(&mut resp.into_reader(), &mut out).map_err(|e| e.to_string())?;
        drop(out);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        }
        fs::rename(&tmp, &exe).map_err(|e| e.to_string())?;
        *job.note.lock().unwrap() = None;
        Ok(exe)
    }

    /// ffmpeg joins the separate video and audio streams sites like YouTube
    /// send. Taken from yt-dlp's own official builds, only once.
    fn ensure_ffmpeg(&self, job: &Job) -> Result<PathBuf, String> {
        let dir = self.tools_dir();
        let exe = dir.join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
        if exe.exists() {
            return Ok(dir);
        }
        *job.note.lock().unwrap() = Some("Installing the official ffmpeg to join video and audio (first time only)…".into());
        let (url, archive) = if cfg!(windows) {
            ("https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip", "ffmpeg.zip")
        } else {
            ("https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz", "ffmpeg.tar.xz")
        };
        let tmp = dir.join("ffmpeg-unpack");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let arc = tmp.join(archive);
        let resp = self.http.get(url).call().map_err(|e| format!("couldn't download ffmpeg: {e}"))?;
        let mut out = File::create(&arc).map_err(|e| e.to_string())?;
        std::io::copy(&mut resp.into_reader(), &mut out).map_err(|e| e.to_string())?;
        drop(out);
        // Windows 10+ ships tar.exe, which also opens .zip files
        let mut tar = std::process::Command::new("tar");
        tar.arg("-xf").arg(&arc).arg("-C").arg(&tmp);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            tar.creation_flags(0x0800_0000);
        }
        let ok = tar.status().map(|s| s.success()).unwrap_or(false);
        if !ok {
            return Err("couldn't open the ffmpeg package".into());
        }
        let mut found = false;
        let mut stack = vec![tmp.clone()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Some(n) = p.file_name().and_then(|n| n.to_str()) {
                    // only ffmpeg is needed to join video and audio; skip the rest (~180 MB each)
                    if matches!(n, "ffmpeg" | "ffmpeg.exe") {
                        let _ = fs::rename(&p, dir.join(n));
                        found = true;
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(&tmp);
        if !found {
            return Err("the ffmpeg package had no program inside".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for n in ["ffmpeg"] {
                let _ = fs::set_permissions(dir.join(n), fs::Permissions::from_mode(0o755));
            }
        }
        *job.note.lock().unwrap() = None;
        Ok(dir)
    }

    fn run_video(&self, job: &Job) -> Result<(), String> {
        job.set_status(Status::Starting);
        let exe = self.ensure_ytdlp(job)?;
        let ffmpeg_dir = self.ensure_ffmpeg(job)?;
        let rec = job.snapshot();
        let Source::Video { url } = &rec.source else { return Err("wrong kind".into()) };
        let dir = rec.path.parent().map(Path::to_path_buf).unwrap_or_else(|| self.settings.lock().unwrap().dest.clone());
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let limit = self.settings.lock().unwrap().speed_limit_kb;

        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--newline")
            .arg("--no-playlist")
            .arg("--no-colors")
            .arg("--no-simulate")
            .args(["-f", "bv*[ext=mp4]+ba[ext=m4a]/bv*+ba/b"])
            .args(["--merge-output-format", "mp4"])
            .arg("--ffmpeg-location")
            .arg(&ffmpeg_dir)
            .args(["-N", "4"])
            .arg("-P")
            .arg(&dir)
            .args(["-o", "%(title).150B [%(id)s].%(ext)s"])
            .args(["--print", "before_dl:GRABALLNAME %(title).150B [%(id)s].%(ext)s|%(filesize,filesize_approx)s"])
            .args(["--print", "after_move:GRABALLFILE %(filepath)s"])
            .args(["--progress-template", "download:GRABALLPROG %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s"]);
        if limit > 0 {
            cmd.arg("-r").arg(format!("{limit}K"));
        }
        cmd.arg(url)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().map_err(|e| format!("couldn't start yt-dlp: {e}"))?;
        job.set_status(Status::Running);
        job.conns.store(1, Relaxed);

        let stderr = child.stderr.take();
        let err_text = Arc::new(Mutex::new(String::new()));
        let et = err_text.clone();
        let err_thread = thread::spawn(move || {
            if let Some(e) = stderr {
                for line in BufReader::new(e).lines().map_while(Result::ok) {
                    if line.contains("ERROR") {
                        *et.lock().unwrap() = line.replace("ERROR: ", "");
                    }
                }
            }
        });

        let stdout = child.stdout.take().ok_or("yt-dlp gave no output")?;
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let mut final_file: Option<PathBuf> = None;
        loop {
            if job.stopped() {
                let _ = child.kill();
                let _ = child.wait();
                if job.ctrl.load(Relaxed) == PAUSE {
                    job.set_status(Status::Paused);
                }
                return Ok(());
            }
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(line) => {
                    if let Some(rest) = line.strip_prefix("GRABALLNAME ") {
                        let (name, size) = rest.rsplit_once('|').unwrap_or((rest, "NA"));
                        let mut r = job.rec.lock().unwrap();
                        r.name = name.to_string();
                        r.path = dir.join(name);
                        if let Ok(s) = size.trim().parse::<f64>() {
                            r.size = s as u64;
                        }
                    } else if let Some(rest) = line.strip_prefix("GRABALLPROG ") {
                        let v: Vec<&str> = rest.split_whitespace().collect();
                        let done = v.first().and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0) as u64;
                        let total = v
                            .get(1)
                            .and_then(|x| x.parse::<f64>().ok())
                            .or_else(|| v.get(2).and_then(|x| x.parse::<f64>().ok()))
                            .unwrap_or(0.0) as u64;
                        job.done_bytes.store(done, Relaxed);
                        if total > 0 {
                            job.rec.lock().unwrap().size = total;
                        }
                    } else if let Some(rest) = line.strip_prefix("GRABALLFILE ") {
                        final_file = Some(PathBuf::from(rest.trim()));
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if let Ok(Some(_)) = child.try_wait() {
                        // drain what is left
                        while let Ok(line) = rx.recv_timeout(Duration::from_millis(100)) {
                            if let Some(rest) = line.strip_prefix("GRABALLFILE ") {
                                final_file = Some(PathBuf::from(rest.trim()));
                            }
                        }
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        let _ = err_thread.join();
        job.conns.store(0, Relaxed);
        if !status.success() {
            let e = err_text.lock().unwrap().clone();
            return Err(if e.is_empty() { "yt-dlp couldn't download this video".into() } else { e });
        }
        let mut r = job.rec.lock().unwrap();
        if let Some(f) = final_file {
            r.name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(r.name.clone());
            r.size = fs::metadata(&f).map(|m| m.len()).unwrap_or(r.size);
            r.path = f;
        }
        r.status = Status::Done;
        r.finished = Some(now_secs());
        job.done_bytes.store(r.size, Relaxed);
        let name = r.name.clone();
        let size = r.size;
        drop(r);
        self.count_finished(size);
        self.notice(Notice::Done(name));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories() {
        assert_eq!(category_for("a.MP4"), "Videos");
        assert_eq!(category_for("setup.exe"), "Programs");
        assert_eq!(category_for("x.tar.gz"), "Archives");
        assert_eq!(category_for("noext"), "Other");
    }

    #[test]
    fn mega_units_cover_file_on_chunk_edges() {
        let rec = Record {
            id: 1,
            link: String::new(),
            service: "MEGA".into(),
            source: Source::Mega { handle: String::new(), folder: None, aes: [0; 16], nonce: [0; 8], meta_mac: [0; 8] },
            name: "x".into(),
            size: 50 * 1024 * 1024 + 123,
            path: PathBuf::from("x"),
            status: Status::Queued,
            verified: None,
            error: None,
            added: 0,
            finished: None,
                boost: None,
        };
        let (units, chunks) = plan_units(&rec);
        assert_eq!(units[0].start, 0);
        assert_eq!(units.last().unwrap().end, rec.size);
        for w in units.windows(2) {
            assert_eq!(w[0].end, w[1].start);
            assert!(chunks.iter().any(|c| c.0 == w[1].start), "unit starts on a chunk edge");
        }
    }

    #[test]
    fn filenames_from_urls() {
        assert_eq!(filename_from_url("https://x.com/a/b/My%20File.zip?x=1").as_deref(), Some("My File.zip"));
        assert_eq!(filename_from_url("https://x.com/"), None);
    }
}
