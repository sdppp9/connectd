//! Runs backend commands from the command line (development and parity testing).
//!
//! Reads one JSON array per line — `["channel", arg, …]` — from standard input and prints one JSON
//! reply per line. File dialogs answer with the path given in a `["@path", "…"]` line.
//!
//!     cargo run -p connectd-core --example call -- <app-data folder> <documents folder>

use connectd_core::app::{App, FileDialog, Host};
use connectd_core::error::Result;
use connectd_core::types::JobProgress;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Console(Mutex<Option<PathBuf>>);

impl Host for Console {
    fn save_file(&self, _: FileDialog) -> BoxFuture<'_, Option<PathBuf>> {
        Box::pin(async { self.0.lock().unwrap().clone() })
    }
    fn open_file(&self, _: FileDialog) -> BoxFuture<'_, Option<PathBuf>> {
        Box::pin(async { self.0.lock().unwrap().clone() })
    }
    fn show_in_folder(&self, _: &Path) -> Result<()> {
        Ok(())
    }
    fn job_progress(&self, _: JobProgress) {}
}

#[tokio::main]
async fn main() {
    let dirs: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let [app_data, documents] = &dirs[..] else {
        eprintln!("usage: call <app-data folder> <documents folder>");
        std::process::exit(2);
    };
    let host = Arc::new(Console::default());
    let app = App::new(app_data, documents, host.clone());
    for line in std::io::stdin().lines().map_while(|l| l.ok()).filter(|l| !l.trim().is_empty()) {
        let mut args: Vec<Value> = serde_json::from_str(&line).expect("one JSON array per line");
        let channel = args.remove(0).as_str().unwrap_or_default().to_string();
        match channel.as_str() {
            "@path" => {
                *host.0.lock().unwrap() = args.first().and_then(Value::as_str).map(PathBuf::from);
                println!("null");
            }
            "@prefs" => println!("{}", app.legacy_preferences()),
            _ => println!("{}", app.call(&channel, args).await),
        }
    }
    app.close();
}
