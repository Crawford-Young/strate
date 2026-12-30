pub mod commands;
pub mod config;
pub mod notices;
pub mod startup;
pub mod trouble;

use std::error::Error;
use std::fs::File;
use std::sync::{Arc, Mutex, PoisonError};

use strate_core::engine::{Engine, Progress};
use tauri::{Emitter, Manager, RunEvent};

use crate::commands::{Reader, STORE_CHANGED};
use crate::config::{DB_PATH, Settings, resolve_db};
use crate::notices::{Database, Notices};

struct Running {
    /// Taken and stopped on exit.
    engine: Mutex<Option<Engine>>,
    /// Held until exit: no other copy may set the database aside.
    _claim: Option<File>,
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            commands::status,
            commands::listing,
            commands::tabs,
            commands::tab_costs,
            commands::needs_you,
            notices::notices,
            commands::live_graph,
            commands::search,
            commands::agent_transcript,
            commands::audit_rollup,
            commands::audit_timeline,
            commands::audit_performance,
            commands::audit_refresh,
            commands::write_export,
        ])
        .setup(|app| {
            let env = |key: &str| std::env::var_os(key);
            let handle = app.handle().clone();
            let on_change = move || {
                let _gone = handle.emit(STORE_CHANGED, ());
            };
            let notices = Notices::new(on_change.clone());
            let configured = || -> Result<_, Box<dyn Error>> {
                let data = app.path().app_data_dir()?;
                std::fs::create_dir_all(&data)
                    .map_err(|e| format!("cannot create {}: {e}", data.display()))?;
                let db = resolve_db(cfg!(debug_assertions), &data, env(DB_PATH))?;
                Ok((db, Settings::from_env(env, app.path().home_dir().ok())?))
            };
            let (started, db) = match configured() {
                Ok((db, settings)) => {
                    let started = startup::start(&db, &settings, &notices, on_change);
                    (started, Some(db))
                }
                Err(error) => {
                    startup::failed(&notices, None, error);
                    (None, None)
                }
            };
            app.manage(notices);
            app.manage(Database(db));
            // The commands need their state either way: without it every read
            // fails, under the notice that says why.
            match started {
                Some(started) => {
                    app.manage(started.engine.progress());
                    app.manage(started.engine.refresher());
                    app.manage(started.reader);
                    app.manage(Running {
                        engine: Mutex::new(Some(started.engine)),
                        _claim: started.claim,
                    });
                }
                None => {
                    app.manage(Arc::new(Progress::default()));
                    app.manage(Reader::closed());
                }
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building strate")
        .run(|app, event| {
            if let RunEvent::Exit = event
                && let Some(running) = app.try_state::<Running>()
                && let Some(engine) = running
                    .engine
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
            {
                engine.stop();
            }
        });
}
