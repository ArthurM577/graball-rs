//! Command-line front end, handy for scripts and for testing the engine.
//!
//!   graball-cli get <link>... [--dest DIR] [--conns N] [--stop-after SECS]
//!   graball-cli info <mega-link>

use graball::engine::{Engine, Notice, Status};
use graball::mega::{self, Api, FileKey, Link};
use graball::util::{fmt_bytes, fmt_speed};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("info") if args.len() > 1 => info(&args[1]),
        Some("get") if args.len() > 1 => get(&args[1..]),
        // writes the app icon as a PNG (used for the README)
        Some("icon") if args.len() > 1 => {
            let size = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(256);
            if let Err(e) = std::fs::write(&args[1], graball::icon::png_bytes(size)) {
                fail(&e.to_string());
            }
        }
        _ => {
            eprintln!("usage: graball-cli get <link>... [--dest DIR] [--conns N] [--stop-after SECS]\n       graball-cli info <mega-link>\n       graball-cli icon <file.png> [size]");
            std::process::exit(2);
        }
    }
}

fn info(link: &str) {
    let api = Api::new();
    match mega::parse_link(link) {
        Ok(Link::File { id, key }) => match FileKey::from_raw(&key).and_then(|k| api.file_info(&id, &k)) {
            Ok(f) => println!("{} — {}", f.name, fmt_bytes(f.size)),
            Err(e) => fail(&e),
        },
        Ok(Link::Folder { id, key, sub }) => match api.folder_files(&id, &key, sub.as_deref()) {
            Ok((title, files)) => {
                println!("folder \"{title}\": {} files", files.len());
                for f in files {
                    println!("  {}/{} — {}", f.rel_dir, f.name, fmt_bytes(f.size));
                }
            }
            Err(e) => fail(&e),
        },
        Err(e) => fail(&e),
    }
}

fn fail(e: &str) -> ! {
    eprintln!("error: {e}");
    std::process::exit(1)
}

fn get(args: &[String]) {
    let mut links = Vec::new();
    let mut dest = None;
    let mut conns = None;
    let mut stop_after = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dest" => dest = it.next().cloned(),
            "--conns" => conns = it.next().and_then(|v| v.parse().ok()),
            "--stop-after" => stop_after = it.next().and_then(|v| v.parse::<u64>().ok()),
            _ => links.push(a.clone()),
        }
    }
    let eng = Engine::start();
    let mut s = eng.settings.lock().unwrap().clone();
    if let Some(d) = dest {
        s.dest = d.into();
    }
    if let Some(c) = conns {
        s.conns = c;
    }
    s.organize = false;
    eng.update_settings(s);
    for l in &links {
        eng.add_link(l);
    }
    let t0 = Instant::now();
    let mut last = (0u64, Instant::now());
    std::thread::sleep(Duration::from_millis(300));
    loop {
        for n in eng.notices.lock().unwrap().drain(..) {
            match n {
                Notice::Info(m) => println!("· {m}"),
                Notice::Error(m) => println!("✖ {m}"),
                Notice::Done(m) => println!("✔ done: {m}"),
            }
        }
        for p in eng.previews.lock().unwrap().drain(..).collect::<Vec<_>>() {
            println!("folder \"{}\": {} files, downloading all", p.title, p.files.len());
            eng.accept_preview(p);
        }
        let jobs = eng.jobs.lock().unwrap().clone();
        let done: u64 = jobs.iter().map(|j| j.done_bytes.load(std::sync::atomic::Ordering::Relaxed)).sum();
        let total: u64 = jobs.iter().map(|j| j.snapshot().size).sum();
        let dt = last.1.elapsed().as_secs_f64();
        if dt >= 1.0 {
            let speed = done.saturating_sub(last.0) as f64 / dt;
            let conns: usize = jobs.iter().map(|j| j.conns.load(std::sync::atomic::Ordering::Relaxed)).sum();
            println!("{} of {} · {} · {} connections", fmt_bytes(done), fmt_bytes(total), fmt_speed(speed), conns);
            last = (done, Instant::now());
        }
        let resolving = eng.resolving.load(std::sync::atomic::Ordering::Relaxed);
        let all_done = !jobs.is_empty()
            && resolving == 0
            && jobs.iter().all(|j| {
                let r = j.snapshot();
                matches!(r.status, Status::Done | Status::Failed | Status::Paused)
                    && !j.active.load(std::sync::atomic::Ordering::Relaxed)
            });
        if all_done || (jobs.is_empty() && resolving == 0 && t0.elapsed() > Duration::from_secs(2)) {
            break;
        }
        if let Some(sa) = stop_after {
            if t0.elapsed() > Duration::from_secs(sa) {
                println!("· pausing (resume test)");
                eng.pause_all();
                stop_after = None;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    eng.save();
    for j in eng.jobs.lock().unwrap().iter() {
        let r = j.snapshot();
        println!(
            "{:?} {} — {} {}{}",
            r.status,
            r.name,
            fmt_bytes(r.size),
            r.verified.map(|v| if v { "(verified)" } else { "(FAILED verification)" }).unwrap_or(""),
            r.error.map(|e| format!(" error: {e}")).unwrap_or_default()
        );
    }
}
