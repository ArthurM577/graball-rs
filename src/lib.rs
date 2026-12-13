//! GrabAll — a fast, tiny downloader for MEGA, file hosts, video sites and direct links.
//!
//! `mega` speaks the public MEGA API (links, keys, folders, integrity MACs),
//! `hosts` turns share pages (Pixeldrain, Gofile, MediaFire, Drive, Dropbox)
//! into real addresses, `engine` runs the downloads (parallel connections,
//! resume, quota waits, speed limit, yt-dlp for videos) and `util` holds the
//! small helpers shared by the window and the CLI.

pub mod engine;
pub mod hosts;
pub mod icon;
pub mod mega;
pub mod util;
