//! ConnectD backend: everything except the window itself.
//!
//! The UI talks to [`app::App::call`] with a channel name and JSON arguments; the desktop shell
//! (`src-tauri/src`) supplies file dialogs and events through [`app::Host`], and the integration
//! tests supply fakes. Nothing in this crate depends on Tauri.

pub mod app;
pub mod backup;
pub mod db;
pub mod error;
pub mod export;
pub mod store;
pub mod types;
