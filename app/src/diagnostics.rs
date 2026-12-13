//! Desktop file handoff. The caller can refer only to the ZIP shown in the main window.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;
use zutalk_core::app::diagnostics::Diagnostics;
use zutalk_core::app::proto::State;
use zutalk_core::rt::signal::Reading;
use zutalk_core::rt::supervise::Tree;

const MISSING: &str = "diagnose.missing";
const SAVE: &str = "diagnose.save";
const COPY: &str = "diagnose.copy";
const DRAG: &str = "diagnose.drag";

/// Write beside the selected destination, publishing only a complete copy.
pub fn save_as(source: &Path, destination: &Path) -> io::Result<()> {
    let dir = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut input = File::open(source)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    let bytes = io::copy(&mut input, &mut temp)?;
    if bytes != input.metadata()?.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if destination.extension().is_none() {
        temp.persist_noclobber(destination.with_extension("zip"))?;
    } else if destination.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("zip")) {
        temp.persist(destination)?;
    } else {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

async fn destination(window: &WebviewWindow, name: &str) -> Result<Option<PathBuf>, &'static str> {
    let (tx, rx) = oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(window)
        .set_file_name(name)
        .add_filter("ZIP", &["zip"])
        .save_file(move |selection| {
            let _ = tx.send(selection); // dropped: the requesting window closed
        });
    rx.await.map_err(|_| SAVE)?.map(|file| file.into_path().map_err(|_| SAVE)).transpose()
}

async fn drag_zip(window: WebviewWindow, path: PathBuf) -> Result<(), &'static str> {
    let (tx, rx) = oneshot::channel();
    let handle = window.clone();
    window
        .run_on_main_thread(move || {
            let start = || {
                #[cfg(target_os = "linux")]
                let handle = handle.gtk_window().map_err(|_| DRAG)?;
                drag::start_drag(
                    &handle,
                    drag::DragItem::Files(vec![path]),
                    drag::Image::Raw(include_bytes!("../icons/32x32.png").to_vec()),
                    |_, _| {},
                    drag::Options::default(),
                )
                .map_err(|_| DRAG)
            };
            let _ = tx.send(start()); // dropped: the requesting window closed
        })
        .map_err(|_| DRAG)?;
    rx.await.map_err(|_| DRAG)?
}

/// No source paths, clipboard text or save destinations are accepted from JavaScript.
#[tauri::command]
pub async fn diagnostic_file(
    window: WebviewWindow,
    state: tauri::State<'_, Reading<State>>,
    shell: tauri::State<'_, Tree>,
    stamp: u64,
    action: String,
) -> Result<bool, &'static str> {
    if window.label() != "main" {
        return Err(MISSING);
    }
    let snapshot = state.now().1;
    let Diagnostics::Ready { file } = &snapshot.diagnostics else { return Err(MISSING) };
    if file.report.created_ms != stamp {
        return Err(MISSING);
    }
    let dest = match action.as_str() {
        "save" => {
            let Some(path) = destination(&window, &file.name).await? else { return Ok(false) };
            Some(path)
        }
        "drag" | "copy" => None,
        _ => return Err(MISSING),
    };
    let data = window.app_handle().path().app_data_dir().map_err(|_| MISSING)?;
    let file = file.clone();
    let drag = shell
        .blocking("diagnose.file", move || {
            let source = file.resolve(&data, stamp).map_err(|_| MISSING)?;
            if let Some(target) = dest {
                save_as(&source, &target).map_err(|_| SAVE)?;
            } else if action == "copy" {
                arboard::Clipboard::new()
                    .and_then(|mut clipboard| clipboard.set().file_list(&[source]))
                    .map_err(|_| COPY)?;
            } else {
                return Ok::<_, &'static str>(Some(source));
            }
            Ok(None)
        })
        .await
        .map_err(|_| "busy")??;
    if let Some(source) = drag {
        drag_zip(window, source).await?;
    }
    Ok(true)
}
