#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "gui")]
mod app;

fn main() {
    #[cfg(feature = "gui")]
    {
        if let Err(e) = app::run() {
            eprintln!("GrabAll could not open its window: {e}");
        }
    }
    #[cfg(not(feature = "gui"))]
    {
        eprintln!("This build has no window. Use graball-cli.");
    }
}
