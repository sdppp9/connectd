#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(non_snake_case)] // the program is called ConnectD.exe

//! The desktop shell: one window showing the UI, native file dialogs, and a bridge that passes the
//! UI's calls to `connectd_core`.

use connectd_core::app::{App, FileDialog, Host};
use connectd_core::error::{err, Result};
use connectd_core::types::JobProgress;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::ipc::Response;
use tauri::webview::{Color, PageLoadEvent};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

struct Desktop(AppHandle);

impl Desktop {
    fn dialog(&self, d: FileDialog) -> rfd::AsyncFileDialog {
        let mut dialog = rfd::AsyncFileDialog::new().set_title(d.title);
        if let Some(window) = self.0.get_webview_window("main") {
            dialog = dialog.set_parent(&window);
        }
        if let Some(folder) = d.folder {
            dialog = dialog.set_directory(folder);
        }
        if let Some(name) = d.file_name {
            dialog = dialog.set_file_name(name);
        }
        for (name, extensions) in &d.filters {
            dialog = dialog.add_filter(name, extensions);
        }
        dialog
    }
}

impl Host for Desktop {
    fn save_file(&self, d: FileDialog) -> BoxFuture<'_, Option<PathBuf>> {
        let picked = self.dialog(d).save_file();
        Box::pin(async { picked.await.map(|f| f.path().to_path_buf()) })
    }

    fn open_file(&self, d: FileDialog) -> BoxFuture<'_, Option<PathBuf>> {
        let picked = self.dialog(d).pick_file();
        Box::pin(async { picked.await.map(|f| f.path().to_path_buf()) })
    }

    #[cfg(windows)]
    fn show_in_folder(&self, path: &Path) -> Result<()> {
        use std::os::windows::process::CommandExt;
        if !path.exists() {
            return err("The file is no longer there");
        }
        // Explorer has its own quoting rules; a Windows path can't contain a quote.
        std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn()?;
        Ok(())
    }

    #[cfg(not(windows))]
    fn show_in_folder(&self, _path: &Path) -> Result<()> {
        err("Not supported on this system")
    }

    fn job_progress(&self, p: JobProgress) {
        let _ = self.0.emit("job:progress", p);
    }
}

type Backend = Arc<App>;

/// Every call of the UI: a channel name and its arguments, answered with ready-made JSON.
#[tauri::command]
async fn api(backend: State<'_, Backend>, channel: String, args: Vec<Value>) -> std::result::Result<Response, ()> {
    Ok(Response::new(backend.call(&channel, args).await))
}

#[tauri::command]
fn legacy_preferences(backend: State<'_, Backend>) -> Value {
    backend.legacy_preferences()
}

/// Where data is kept: saved connections and history, the browser engine's files, backups.
struct Folders {
    app_data: PathBuf,
    web_view: PathBuf,
    documents: PathBuf,
}

/// Normally the user's profile. `CONNECTD_HOME` puts everything below one folder instead
/// (portable use, and tests that must not touch real data).
fn folders(app: &AppHandle) -> tauri::Result<Folders> {
    if let Some(home) = std::env::var_os("CONNECTD_HOME").filter(|h| !h.is_empty()) {
        let home = PathBuf::from(home);
        return Ok(Folders { web_view: home.join("WebView"), documents: home.join("Documents"), app_data: home });
    }
    let paths = app.path();
    Ok(Folders {
        app_data: paths.data_dir()?,
        web_view: paths.local_data_dir()?.join("ConnectD"),
        documents: paths.document_dir()?,
    })
}

fn main() {
    if tauri::webview_version().is_err() {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("ConnectD")
            .set_description(
                "ConnectD needs the Microsoft Edge WebView2 Runtime, which is not installed.\n\n\
                 Get it from https://developer.microsoft.com/microsoft-edge/webview2/ (Evergreen Bootstrapper), \
                 then start ConnectD again.",
            )
            .show();
        return;
    }

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![api, legacy_preferences])
        .setup(|app| {
            let handle = app.handle().clone();
            let dirs = folders(&handle)?;
            app.manage::<Backend>(Arc::new(App::new(&dirs.app_data, &dirs.documents, Arc::new(Desktop(handle)))));

            // Hidden until the page is there, so no blank window flashes up.
            WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title("ConnectD")
                .inner_size(1280.0, 820.0)
                .min_inner_size(940.0, 600.0)
                .center()
                .visible(false)
                .background_color(Color(11, 15, 26, 255))
                .data_directory(dirs.web_view)
                // Browser habits that don't belong in the app: reload (would drop unsaved edits),
                // print, find bar, form autofill, opening a file dropped on the window.
                .browser_accelerator_keys(cfg!(debug_assertions))
                .general_autofill_enabled(false)
                .disable_drag_drop_handler()
                .on_navigation(|url| {
                    let local = matches!(url.host_str(), Some("tauri.localhost" | "localhost"));
                    local && matches!(url.scheme(), "http" | "https" | "tauri")
                })
                .on_page_load(|window, load| {
                    if load.event() == PageLoadEvent::Finished {
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                })
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("ConnectD could not start");

    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            handle.state::<Backend>().close();
        }
    });
}
