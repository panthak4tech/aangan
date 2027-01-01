use aangan_net::{DlState, NetGate, NetRecord, NetState, Progress};
use aangan_types::HardwareProfile;
use fitcalc::{
    CtxPoint, Fit, ModelSelection, Recommendation, SelectOptions, Tunables, recommend,
    select_models,
};
use hwprobe::{ProbeOptions, probe};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager, State, path::BaseDirectory};
use tauri_plugin_opener::OpenerExt;

mod catalog;
mod chat;
mod downloads;
mod runtime;
mod storage;

const MAX_TEXT_FILE_BYTES: usize = 5 * 1024 * 1024;
const BUNDLED_CATALOG: &str = include_str!("../../../../catalog/models.v1.json");
const BUNDLED_RUNTIME_MANIFEST: &str = include_str!("../../../../catalog/runtimes.v1.json");

#[derive(Serialize)]
struct SavedFile {
    path: String,
    bytes: usize,
}

#[derive(Serialize)]
struct AppPaths {
    data_dir: String,
    data_dir_exists: bool,
}

#[derive(Serialize)]
struct ModelsView {
    selection: ModelSelection,
    downloads: Vec<ModelDownloadView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelDownloadView {
    model_id: String,
    file: String,
    size_bytes: u64,
    sha256: String,
    source_host: String,
    size_on_disk_bytes: Option<u64>,
    path: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeleteStorageResult {
    download_record_retired: bool,
    warning: Option<String>,
}

fn downloaded_model_sizes(
    catalog_data: &catalog::Catalog,
    model_files: Vec<storage::StorageFile>,
) -> HashMap<String, (u64, String)> {
    let expected_sizes = catalog::model_download_infos(catalog_data)
        .into_iter()
        .map(|model| (model.id, model.size_bytes))
        .collect::<HashMap<_, _>>();
    let mut downloaded_sizes = HashMap::new();
    for file in model_files {
        let Some(model_id) = file.model_id else {
            continue;
        };
        if expected_sizes.get(&model_id) != Some(&file.size_bytes) {
            continue;
        }
        let current = downloaded_sizes
            .entry(model_id)
            .or_insert((0_u64, String::new()));
        if file.size_bytes >= current.0 {
            *current = (file.size_bytes, file.path);
        }
    }
    downloaded_sizes
}

fn models_view_from_data(
    catalog_data: &catalog::Catalog,
    model_files: Vec<storage::StorageFile>,
    profile: &HardwareProfile,
    show_all: bool,
) -> Result<ModelsView, String> {
    let downloaded_sizes = downloaded_model_sizes(catalog_data, model_files);
    let downloaded = downloaded_sizes.keys().cloned().collect::<HashSet<_>>();
    let selection = select_models(
        &catalog::model_specs(catalog_data),
        profile,
        &downloaded,
        &SelectOptions {
            show_all,
            ..SelectOptions::default()
        },
    );
    let downloads = selection
        .rows
        .iter()
        .map(|pick| {
            let info = catalog::model_download_info(catalog_data, &pick.model_id)
                .ok_or_else(|| format!("download metadata is missing for {}", pick.model_id))?;
            let source_host = url::Url::parse(&info.url)
                .map_err(|error| format!("catalog model URL is invalid: {error}"))?
                .host_str()
                .ok_or_else(|| "catalog model URL has no host".to_string())?
                .to_string();
            let (size_on_disk_bytes, path) = downloaded_sizes
                .get(&pick.model_id)
                .map(|(size, path)| (Some(*size), Some(path.clone())))
                .unwrap_or((None, None));
            Ok(ModelDownloadView {
                model_id: pick.model_id.clone(),
                file: info.file,
                size_bytes: info.size_bytes,
                sha256: info.sha256,
                source_host,
                size_on_disk_bytes,
                path,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(ModelsView {
        selection,
        downloads,
    })
}

fn app_paths_for_existing_dir(data_dir: &Path) -> Result<AppPaths, String> {
    if !data_dir.is_absolute() {
        return Err("the data directory must be absolute".to_string());
    }
    Ok(AppPaths {
        data_dir: data_dir.to_string_lossy().into_owned(),
        data_dir_exists: true,
    })
}

#[tauri::command]
fn get_app_paths(app: tauri::AppHandle) -> Result<AppPaths, String> {
    let data_dir = app_data_dir(&app)?;
    app_paths_for_existing_dir(&data_dir)
}

fn validate_notices_file(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err("The third-party notices file was not found in this installation.".into());
    }
    Ok(())
}

#[tauri::command]
fn open_aangan_repository(app: tauri::AppHandle) -> Result<(), String> {
    app.opener()
        .open_url("https://github.com/panthak4tech/aangan", None::<&str>)
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn open_network_docs(app: tauri::AppHandle) -> Result<(), String> {
    app.opener()
        .open_url(
            "https://github.com/panthak4tech/aangan/blob/main/docs/NETWORK.md",
            None::<&str>,
        )
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn open_third_party_notices(app: tauri::AppHandle) -> Result<(), String> {
    let path = app
        .path()
        .resolve("legal/THIRD-PARTY-NOTICES.txt", BaseDirectory::Resource)
        .map_err(|error| error.to_string())?;
    validate_notices_file(&path)?;
    app.opener()
        .open_path(path.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|error| error.to_string())
}

fn app_data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let local_data_dir = app
        .path()
        .local_data_dir()
        .map_err(|error| error.to_string())?;
    let legacy_data_dir = app
        .path()
        .app_local_data_dir()
        .map_err(|error| error.to_string())?;
    app_data_dir_at(&local_data_dir, &legacy_data_dir)
}

fn app_data_dir_at(local_data_dir: &Path, legacy_data_dir: &Path) -> Result<PathBuf, String> {
    let data_dir = local_data_dir.join("Aangan");
    std::fs::create_dir_all(&data_dir)
        .map_err(|error| format!("could not create the application data directory: {error}"))?;
    catalog::migrate_legacy_data(legacy_data_dir, &data_dir)?;
    Ok(data_dir)
}

#[tauri::command]
async fn scan_hardware(measure_bandwidth: bool) -> Result<HardwareProfile, String> {
    tauri::async_runtime::spawn_blocking(move || {
        probe(&ProbeOptions { measure_bandwidth }).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn context_table(app: tauri::AppHandle, model_id: String) -> Result<Vec<CtxPoint>, String> {
    let data_dir = app_data_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let loaded = catalog::load_catalog(&data_dir, BUNDLED_CATALOG)?;
        let model = catalog::model_specs(&loaded.catalog)
            .into_iter()
            .find(|model| model.id == model_id)
            .ok_or_else(|| "That model is not available in the catalog.".to_string())?;
        let profile = probe(&ProbeOptions {
            measure_bandwidth: false,
        })
        .map_err(|error| error.to_string())?;
        Ok(fitcalc::context_table(&model, &profile))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn get_model_context(app: tauri::AppHandle, model_id: String) -> Result<Option<u32>, String> {
    catalog::model_context(&app_data_dir(&app)?, &model_id)
}

#[tauri::command]
fn set_model_context(app: tauri::AppHandle, model_id: String, ctx: u32) -> Result<(), String> {
    catalog::set_model_context(&app_data_dir(&app)?, &model_id, ctx)
}

#[tauri::command]
fn recommend_models(
    app: tauri::AppHandle,
    profile: HardwareProfile,
    context: u32,
) -> Result<Vec<Recommendation>, String> {
    let loaded = catalog::load_catalog(&app_data_dir(&app)?, BUNDLED_CATALOG)?;
    Ok(recommend(
        &profile,
        &catalog::model_specs(&loaded.catalog),
        context,
        &Tunables::default(),
    ))
}

#[tauri::command]
async fn list_models_view(
    app: tauri::AppHandle,
    profile: HardwareProfile,
    show_all: bool,
) -> Result<ModelsView, String> {
    let data_dir = app_data_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let loaded = catalog::load_catalog(&data_dir, BUNDLED_CATALOG)?;
        let model_files = storage::model_files(&data_dir, &loaded.catalog)?.model_files;
        models_view_from_data(&loaded.catalog, model_files, &profile, show_all)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn get_catalog_info(app: tauri::AppHandle) -> Result<catalog::CatalogInfo, String> {
    catalog::catalog_info(&app_data_dir(&app)?, BUNDLED_CATALOG)
}

#[tauri::command]
fn set_subscribed_families(
    app: tauri::AppHandle,
    families: Vec<String>,
) -> Result<catalog::CatalogInfo, String> {
    catalog::set_subscribed_families(&app_data_dir(&app)?, BUNDLED_CATALOG, families)
}

#[tauri::command]
fn set_catalog_refresh_consent(app: tauri::AppHandle, always_allowed: bool) -> Result<(), String> {
    catalog::set_refresh_consent(&app_data_dir(&app)?, always_allowed)
}

#[tauri::command]
fn reset_catalog(app: tauri::AppHandle) -> Result<catalog::CatalogInfo, String> {
    catalog::reset_catalog(&app_data_dir(&app)?, BUNDLED_CATALOG)
}

#[tauri::command]
async fn refresh_catalog(
    app: tauri::AppHandle,
    gate: State<'_, Arc<NetGate>>,
    consent_once: bool,
) -> Result<catalog::RefreshResult, String> {
    catalog::refresh_catalog(&gate, &app_data_dir(&app)?, BUNDLED_CATALOG, consent_once).await
}

#[tauri::command]
async fn runtimes_list(app: tauri::AppHandle) -> Result<runtime::RuntimeCatalog, String> {
    let data_dir = app_data_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || runtime::list(&data_dir, BUNDLED_RUNTIME_MANIFEST))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn runtime_check_updates(
    app: tauri::AppHandle,
    gate: State<'_, Arc<NetGate>>,
) -> Result<runtime::RuntimeCatalog, String> {
    runtime::check_updates(&gate, &app_data_dir(&app)?, BUNDLED_RUNTIME_MANIFEST).await
}

#[tauri::command]
async fn runtime_install(
    app: tauri::AppHandle,
    gate: State<'_, Arc<NetGate>>,
    runtime_id: String,
    version: String,
    variant: String,
) -> Result<runtime::RuntimeInstallResult, String> {
    runtime::install(
        &app,
        &gate,
        &app_data_dir(&app)?,
        BUNDLED_RUNTIME_MANIFEST,
        &runtime_id,
        &version,
        &variant,
    )
    .await
}

#[tauri::command]
async fn runtime_remove(
    app: tauri::AppHandle,
    runtime_id: String,
    version: String,
    variant: String,
) -> Result<(), String> {
    let data_dir = app_data_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        runtime::remove(&data_dir, &runtime_id, &version, &variant)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn runtime_set_default(
    app: tauri::AppHandle,
    runtime_id: String,
    version: String,
    variant: String,
) -> Result<(), String> {
    let data_dir = app_data_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        runtime::set_default(&data_dir, &runtime_id, &version, &variant)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn runtime_promote_updated_default(
    app: tauri::AppHandle,
    expected_default: runtime::InstalledRuntimeKey,
    updated_runtime: runtime::InstalledRuntimeKey,
) -> Result<bool, String> {
    let data_dir = app_data_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        runtime::promote_updated_default(&data_dir, &expected_default, &updated_runtime)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn runtime_start(
    supervisor: State<'_, Arc<runtime::supervisor::RuntimeSupervisor>>,
    model_id: String,
    ctx: Option<u32>,
) -> Result<runtime::supervisor::RuntimeStatus, String> {
    let supervisor = supervisor.inner().clone();
    run_runtime_blocking(move || supervisor.start(&model_id, ctx.unwrap_or(4096))).await?
}

#[tauri::command]
async fn runtime_stop(
    supervisor: State<'_, Arc<runtime::supervisor::RuntimeSupervisor>>,
    expected_session_id: Option<u64>,
) -> Result<runtime::supervisor::RuntimeStatus, String> {
    let supervisor = supervisor.inner().clone();
    run_runtime_blocking(move || supervisor.stop(expected_session_id)).await?
}

#[tauri::command]
fn runtime_status(
    supervisor: State<'_, Arc<runtime::supervisor::RuntimeSupervisor>>,
) -> Result<runtime::supervisor::RuntimeStatus, String> {
    Ok(supervisor.state())
}

#[tauri::command]
fn runtime_logs(
    supervisor: State<'_, Arc<runtime::supervisor::RuntimeSupervisor>>,
) -> Result<Vec<runtime::supervisor::RuntimeLogEntry>, String> {
    Ok(supervisor.logs())
}

#[tauri::command]
async fn runtime_copy_diagnostics(
    supervisor: State<'_, Arc<runtime::supervisor::RuntimeSupervisor>>,
) -> Result<String, String> {
    let supervisor = supervisor.inner().clone();
    run_runtime_blocking(move || supervisor.copy_diagnostics()).await
}

#[tauri::command]
fn runtime_endpoint(
    supervisor: State<'_, Arc<runtime::supervisor::RuntimeSupervisor>>,
) -> Result<Option<runtime::supervisor::RuntimeEndpoint>, String> {
    Ok(supervisor.endpoint())
}

#[tauri::command]
fn runtime_clear_logs(
    supervisor: State<'_, Arc<runtime::supervisor::RuntimeSupervisor>>,
) -> Result<(), String> {
    supervisor.clear_logs();
    Ok(())
}

async fn run_runtime_blocking<T: Send + 'static>(
    operation: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(operation)
        .await
        .map_err(|error| error.to_string())
}

async fn restore_downloads(
    manager: &downloads::DownloadManager,
    data_dir: &Path,
    catalog_data: &catalog::Catalog,
) -> Result<(), String> {
    let data_dir = data_dir.to_path_buf();
    let catalog_data = catalog_data.clone();
    let specs = tauri::async_runtime::spawn_blocking(move || {
        let default_folder = storage::default_model_folder(&data_dir);
        let folders = catalog::managed_model_folders(&data_dir, &default_folder)?;
        storage::download_specs_for_roots(&catalog_data, &folders)
    })
    .await
    .map_err(|error| error.to_string())??;
    manager.restore(specs).await
}

#[tauri::command]
async fn download_model(
    app: tauri::AppHandle,
    manager: State<'_, downloads::DownloadManager>,
    model_id: String,
    profile: HardwareProfile,
    context: u32,
) -> Result<Progress, String> {
    let data_dir = app_data_dir(&app)?;
    let loaded = catalog::load_catalog(&data_dir, BUNDLED_CATALOG)?;
    let specs = catalog::model_specs(&loaded.catalog);
    let recommendation = recommend(&profile, &specs, context, &Tunables::default())
        .into_iter()
        .find(|recommendation| recommendation.model.id == model_id)
        .ok_or_else(|| "That model is not available in the catalog.".to_string())?;
    if recommendation.estimate.fit == Fit::WontFit {
        return Err("This model is marked Won't fit for the current hardware profile.".into());
    }
    let info = catalog::model_download_info(&loaded.catalog, &model_id).ok_or_else(|| {
        "The catalog does not contain download metadata for this model.".to_string()
    })?;
    restore_downloads(&manager, &data_dir, &loaded.catalog).await?;
    let folder = storage::current_model_folder(&data_dir)?;
    let mut spec = storage::download_spec(&folder, &info)?;
    spec.dest = storage::model_destination(&folder, &info).await?;
    manager.start(spec).await
}

#[tauri::command]
async fn download_pause(
    manager: State<'_, downloads::DownloadManager>,
    id: String,
) -> Result<Progress, String> {
    manager.pause(&id).await
}

#[tauri::command]
async fn download_resume(
    app: tauri::AppHandle,
    manager: State<'_, downloads::DownloadManager>,
    id: String,
) -> Result<Progress, String> {
    let data_dir = app_data_dir(&app)?;
    let loaded = catalog::load_catalog(&data_dir, BUNDLED_CATALOG)?;
    restore_downloads(&manager, &data_dir, &loaded.catalog).await?;
    manager.resume(&id).await
}

#[tauri::command]
async fn download_cancel(
    manager: State<'_, downloads::DownloadManager>,
    id: String,
    delete_partial: bool,
) -> Result<Progress, String> {
    let progress = manager.cancel(&id, delete_partial).await?;
    if delete_partial && progress.state == DlState::Cancelled {
        manager.forget(&id)?;
    }
    Ok(progress)
}

#[tauri::command]
async fn downloads_list(
    app: tauri::AppHandle,
    manager: State<'_, downloads::DownloadManager>,
) -> Result<Vec<Progress>, String> {
    let manager = manager.inner().clone();
    let specs = tauri::async_runtime::spawn_blocking(move || {
        let data_dir = app_data_dir(&app)?;
        let loaded = catalog::load_catalog(&data_dir, BUNDLED_CATALOG)?;
        let default_folder = storage::default_model_folder(&data_dir);
        let folders = catalog::managed_model_folders(&data_dir, &default_folder)?;
        storage::download_specs_for_roots(&loaded.catalog, &folders)
    })
    .await
    .map_err(|error| error.to_string())??;
    manager.restore(specs).await?;
    manager.list()
}

#[tauri::command]
fn get_model_folder(app: tauri::AppHandle) -> Result<String, String> {
    let data_dir = app_data_dir(&app)?;
    let folder = storage::current_model_folder(&data_dir)?;
    Ok(folder.to_string_lossy().into_owned())
}

#[tauri::command]
fn set_model_folder(app: tauri::AppHandle, folder: String) -> Result<String, String> {
    let data_dir = app_data_dir(&app)?;
    let default_folder = storage::default_model_folder(&data_dir);
    let validated = storage::validate_model_folder(Path::new(&folder))?;
    catalog::set_model_folder(&data_dir, &default_folder, &validated)?;
    Ok(validated.to_string_lossy().into_owned())
}

#[tauri::command]
async fn get_storage_info(
    app: tauri::AppHandle,
    chat_store: State<'_, Arc<chat::ChatStorage>>,
) -> Result<storage::StorageInfo, String> {
    let chat_store = Arc::clone(chat_store.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let data_dir = app_data_dir(&app)?;
        let loaded = catalog::load_catalog(&data_dir, BUNDLED_CATALOG)?;
        let mut info = storage::storage_info(&data_dir, &loaded.catalog)?;
        match chat_store.store() {
            Ok(chat_store) => match chat_store.stats() {
                Ok(chat_stats) => {
                    info.chat_conversation_count = chat_stats.conversation_count;
                    info.chat_file_size_bytes = chat_stats.file_size_bytes;
                }
                Err(error) => info.chat_storage_error = Some(error),
            },
            Err(error) => info.chat_storage_error = Some(error),
        }
        Ok(info)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn delete_storage_file(
    app: tauri::AppHandle,
    manager: State<'_, downloads::DownloadManager>,
    path: String,
    model_id: Option<String>,
) -> Result<DeleteStorageResult, String> {
    let requested = PathBuf::from(path);
    let (data_dir, safe) = tauri::async_runtime::spawn_blocking(move || {
        let data_dir = app_data_dir(&app)?;
        let safe = storage::safe_managed_file(&data_dir, &requested)?;
        Ok::<_, String>((data_dir, safe))
    })
    .await
    .map_err(|error| error.to_string())??;
    let reservation = manager.reserve_storage_delete(&safe)?;
    match (model_id.as_deref(), reservation.as_deref()) {
        (Some(expected), Some(actual)) if expected != actual => {
            manager.finish_storage_delete(&safe, reservation.as_deref(), false)?;
            return Err("The selected model does not match the Storage file.".into());
        }
        _ => {}
    }
    let delete_path = safe.clone();
    let delete_result = tauri::async_runtime::spawn_blocking(move || {
        storage::delete_managed_file(&data_dir, &delete_path)
    })
    .await
    .map_err(|error| error.to_string());
    let (download_record_retired, warning) = match delete_result {
        Ok(Ok(warning)) => {
            let retired = manager.finish_storage_delete(&safe, reservation.as_deref(), true)?;
            (retired, warning)
        }
        Ok(Err(error)) => {
            manager.finish_storage_delete(&safe, reservation.as_deref(), false)?;
            return Err(error);
        }
        Err(error) => {
            manager.finish_storage_delete(&safe, reservation.as_deref(), false)?;
            return Err(error);
        }
    };
    Ok(DeleteStorageResult {
        download_record_retired,
        warning,
    })
}

#[tauri::command]
fn open_model_folder(app: tauri::AppHandle) -> Result<(), String> {
    let data_dir = app_data_dir(&app)?;
    let folder = storage::current_model_folder(&data_dir)?;
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("could not create the model folder: {error}"))?;
    open_folder(&folder)
}

#[tauri::command]
fn open_model_file_folder(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let data_dir = app_data_dir(&app)?;
    let folder = storage::managed_file_parent(&data_dir, Path::new(&path))?;
    open_folder(&folder)
}

#[cfg(windows)]
fn open_folder(path: &Path) -> Result<(), String> {
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("could not open folder {}: {error}", path.display()))
}

#[cfg(not(windows))]
fn open_folder(_path: &Path) -> Result<(), String> {
    Err("Opening model folders is only supported on Windows.".into())
}

#[tauri::command]
fn get_network_state(gate: State<'_, Arc<NetGate>>) -> Result<NetState, String> {
    gate.state().map_err(|error| error.to_string())
}

#[tauri::command]
fn get_network_activity(gate: State<'_, Arc<NetGate>>) -> Result<Vec<NetRecord>, String> {
    gate.log().map_err(|error| error.to_string())
}

#[tauri::command]
fn clear_network_activity(gate: State<'_, Arc<NetGate>>) -> Result<(), String> {
    gate.clear_log().map_err(|error| error.to_string())
}

#[tauri::command]
async fn set_offline_mode(
    app: tauri::AppHandle,
    gate: State<'_, Arc<NetGate>>,
    manager: State<'_, downloads::DownloadManager>,
    offline_mode: bool,
) -> Result<NetState, String> {
    let data_dir = app_data_dir(&app)?;
    let previous = gate.is_offline();
    if offline_mode {
        manager.set_offline(true).await?;
    }
    if let Err(error) = gate.set_offline(offline_mode) {
        if offline_mode {
            manager
                .set_offline(previous)
                .await
                .map_err(|rollback_error| {
                    format!(
                        "{error}; additionally could not restore download state: {rollback_error}"
                    )
                })?;
        }
        return Err(error.to_string());
    }
    if let Err(error) = catalog::set_offline_mode(&data_dir, offline_mode) {
        gate.set_offline(previous).map_err(|rollback_error| {
            format!("{error}; additionally could not restore network state: {rollback_error}")
        })?;
        manager
            .set_offline(previous)
            .await
            .map_err(|rollback_error| {
                format!("{error}; additionally could not restore download state: {rollback_error}")
            })?;
        return Err(error);
    }
    if !offline_mode {
        manager.set_offline(false).await?;
    }
    gate.state().map_err(|error| error.to_string())
}

fn validate_save_request(
    path: &Path,
    contents: &str,
    parent_is_directory: bool,
) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("the path must be absolute".to_string());
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or_else(|| "the file extension must be .json, .md, or .txt".to_string())?;
    if !extension.eq_ignore_ascii_case("json")
        && !extension.eq_ignore_ascii_case("md")
        && !extension.eq_ignore_ascii_case("txt")
    {
        return Err("the file extension must be .json, .md, or .txt".to_string());
    }
    if !parent_is_directory {
        return Err("the parent directory does not exist".to_string());
    }
    if contents.len() > MAX_TEXT_FILE_BYTES {
        return Err("the report must be no larger than 5 MiB".to_string());
    }
    Ok(())
}

#[tauri::command]
async fn save_text_file(path: String, contents: String) -> Result<SavedFile, String> {
    tauri::async_runtime::spawn_blocking(move || save_text_file_blocking(&path, &contents))
        .await
        .map_err(|error| error.to_string())?
}

fn save_text_file_blocking(path: &str, contents: &str) -> Result<SavedFile, String> {
    let path = Path::new(path);
    let parent = path
        .parent()
        .ok_or_else(|| "the parent directory does not exist".to_string())?;
    validate_save_request(path, contents, parent.is_dir())?;

    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("could not create a temporary file: {error}"))?;
    temporary
        .write_all(contents.as_bytes())
        .map_err(|error| format!("could not write the report: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("could not flush the report: {error}"))?;
    temporary
        .persist(path)
        .map_err(|error| format!("could not save the report: {}", error.error))?;

    Ok(SavedFile {
        path: path.to_string_lossy().into_owned(),
        bytes: contents.len(),
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() -> Result<(), tauri::Error> {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            scan_hardware,
            context_table,
            get_model_context,
            set_model_context,
            recommend_models,
            list_models_view,
            get_catalog_info,
            set_subscribed_families,
            set_catalog_refresh_consent,
            reset_catalog,
            refresh_catalog,
            runtimes_list,
            runtime_check_updates,
            runtime_install,
            runtime_remove,
            runtime_set_default,
            runtime_promote_updated_default,
            runtime_start,
            runtime_stop,
            runtime_status,
            runtime_logs,
            runtime_clear_logs,
            runtime_copy_diagnostics,
            runtime_endpoint,
            chat::chat_tokenize,
            chat::chat_send,
            chat::chat_stop,
            chat::chat_list_conversations,
            chat::chat_get_conversation,
            chat::chat_create_conversation,
            chat::chat_rename,
            chat::chat_set_system_prompt,
            chat::chat_set_params,
            chat::chat_delete_conversation,
            chat::chat_delete_all,
            chat::chat_storage_retry,
            chat::chat_storage_reset,
            chat::chat_export,
            download_model,
            download_pause,
            download_resume,
            download_cancel,
            downloads_list,
            get_model_folder,
            set_model_folder,
            get_storage_info,
            delete_storage_file,
            open_model_folder,
            open_model_file_folder,
            get_network_state,
            get_network_activity,
            clear_network_activity,
            set_offline_mode,
            open_aangan_repository,
            open_network_docs,
            open_third_party_notices,
            save_text_file,
            get_app_paths
        ])
        .setup(|app| {
            let data_dir = app_data_dir(app.handle()).map_err(std::io::Error::other)?;
            runtime::cleanup_stale_tmp_best_effort(&data_dir);
            let chat_store = Arc::new(chat::ChatStorage::open(
                data_dir.join("chats").join("chats.db"),
            ));
            let gate = NetGate::new().map_err(std::io::Error::other)?;
            gate.set_offline(catalog::offline_mode(&data_dir).map_err(std::io::Error::other)?)
                .map_err(std::io::Error::other)?;
            let mut network_events = gate.subscribe();
            let event_app = app.handle().clone();
            let event_gate = Arc::clone(&gate);
            tauri::async_runtime::spawn(async move {
                loop {
                    let state = match network_events.recv().await {
                        Ok(state) => state,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            match event_gate.state() {
                                Ok(state) => state,
                                Err(error) => {
                                    eprintln!(
                                        "could not read network state after event lag: {error}"
                                    );
                                    continue;
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    if let Err(error) = event_app.emit("network://state", state) {
                        eprintln!("could not emit network state event: {error}");
                    }
                }
            });
            let download_app = app.handle().clone();
            let downloads = downloads::DownloadManager::new(Arc::clone(&gate), move |progress| {
                if let Err(error) = download_app.emit("downloads://progress", progress) {
                    eprintln!("could not emit download progress: {error}");
                }
            });
            let loaded =
                catalog::load_catalog(&data_dir, BUNDLED_CATALOG).map_err(std::io::Error::other)?;
            runtime::load_settings(&data_dir).map_err(std::io::Error::other)?;
            let restore_manager = downloads.clone();
            let restore_data_dir = data_dir.clone();
            let restore_catalog = loaded.catalog.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) =
                    restore_downloads(&restore_manager, &restore_data_dir, &restore_catalog).await
                {
                    eprintln!("could not restore model download state: {error}");
                }
            });
            let supervisor = Arc::new(runtime::supervisor::RuntimeSupervisor::new(
                app.handle().clone(),
                data_dir,
            ));
            app.manage(supervisor);
            app.manage(Arc::new(chat::ChatManager::new()));
            app.manage(chat_store);
            app.manage(gate);
            app.manage(downloads);
            #[cfg(windows)]
            {
                let icon = tauri::image::Image::from_app_icon_resource(128)?;
                let window = app.get_webview_window("main").ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "main window was not created")
                })?;
                window.set_icon(icon)?;
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                if let Some(supervisor) =
                    window.try_state::<Arc<runtime::supervisor::RuntimeSupervisor>>()
                {
                    let _ = supervisor.stop(None);
                }
                window.app_handle().exit(0);
            }
        })
        .run(tauri::generate_context!())
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_TEXT_FILE_BYTES, app_data_dir_at, app_paths_for_existing_dir, downloaded_model_sizes,
        run_runtime_blocking, save_text_file_blocking, validate_notices_file,
        validate_save_request,
    };
    use crate::{catalog, storage};
    use std::{path::Path, thread};

    #[test]
    fn only_complete_catalog_sized_files_are_listed_as_downloaded() {
        let catalog = catalog::validate_catalog_json(
            include_str!("../../../../catalog/models.v1.json").as_bytes(),
        )
        .expect("bundled catalog");
        let model = catalog::model_download_infos(&catalog)
            .into_iter()
            .next()
            .expect("catalog model");
        let truncated = storage::StorageFile {
            path: "truncated.gguf".into(),
            name: model.file.clone(),
            size_bytes: model.size_bytes.saturating_sub(1),
            model_id: Some(model.id.clone()),
        };
        assert!(downloaded_model_sizes(&catalog, vec![truncated]).is_empty());

        let complete = storage::StorageFile {
            path: "complete.gguf".into(),
            name: model.file,
            size_bytes: model.size_bytes,
            model_id: Some(model.id.clone()),
        };
        assert_eq!(
            downloaded_model_sizes(&catalog, vec![complete]).get(&model.id),
            Some(&(model.size_bytes, "complete.gguf".into()))
        );
    }

    #[test]
    fn runtime_operations_run_on_a_blocking_thread() {
        let caller = thread::current().id();
        let worker =
            tauri::async_runtime::block_on(run_runtime_blocking(|| thread::current().id()))
                .expect("blocking runtime task");

        assert_ne!(caller, worker);
    }

    #[test]
    fn notices_file_validation_reports_missing_resource() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("THIRD-PARTY-NOTICES.txt");

        assert_eq!(
            validate_notices_file(&path),
            Err("The third-party notices file was not found in this installation.".into())
        );
    }

    #[test]
    fn opener_scope_allows_the_aangan_data_directory() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json"))
                .expect("valid capability config");
        let open_path = capability["permissions"]
            .as_array()
            .and_then(|permissions| {
                permissions
                    .iter()
                    .find(|permission| permission["identifier"] == "opener:allow-open-path")
            })
            .expect("open-path permission");
        let allowed_paths: Vec<_> = open_path["allow"]
            .as_array()
            .expect("open-path allow-list")
            .iter()
            .filter_map(|entry| entry["path"].as_str())
            .collect();

        assert!(allowed_paths.contains(&"$LOCALDATA/Aangan"));
        assert!(allowed_paths.contains(&"$LOCALDATA/Aangan/**"));
    }

    #[test]
    fn desktop_and_cli_binary_names_do_not_collide_on_windows() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("valid Tauri config");
        let desktop_name = config["mainBinaryName"]
            .as_str()
            .expect("configured desktop binary name");
        let external_binaries = config["bundle"]["externalBin"]
            .as_array()
            .expect("configured external binaries");
        assert!(
            config["bundle"]["icon"]
                .as_array()
                .is_some_and(|icons| icons.iter().any(|icon| icon == "icons/icon.ico")),
            "the desktop executable must include the application icon resource"
        );

        assert!(!external_binaries.is_empty());
        for external_binary in external_binaries {
            let cli_name = external_binary
                .as_str()
                .and_then(|path| Path::new(path).file_name())
                .and_then(|name| name.to_str())
                .expect("external binary path");
            assert!(
                !desktop_name.eq_ignore_ascii_case(cli_name),
                "desktop binary {desktop_name:?} conflicts with bundled binary {cli_name:?}"
            );
        }
    }

    #[test]
    fn installer_removes_legacy_desktop_name_before_copying_cli() {
        let installer = include_str!("../installer.nsi");
        let legacy_removal = installer
            .find(r#"Delete /REBOOTOK "$INSTDIR\$OldMainBinaryName""#)
            .expect("legacy desktop binary is removed");
        let cli_copy = installer
            .find("; The CLI sidecar is installed as aangan.exe by Tauri.")
            .expect("CLI sidecar copy section exists");
        assert!(
            legacy_removal < cli_copy,
            "legacy desktop binary cleanup must happen before the CLI sidecar is installed"
        );
    }

    #[test]
    fn installer_bundles_cli_and_removes_only_managed_path_entry() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("valid Tauri config");
        let external_binaries = config["bundle"]["externalBin"]
            .as_array()
            .expect("configured external binaries");
        assert!(
            external_binaries
                .iter()
                .any(|binary| binary.as_str() == Some("binaries/aangan")),
            "Tauri must bundle the CLI sidecar"
        );

        let installer = include_str!("../installer.nsi");
        assert!(
            installer.contains(r#"File /a "/oname={{this}}" "{{no-escape @key}}""#),
            "NSIS must copy Tauri's external binaries"
        );
        assert!(installer.contains("aangan.exe"));
        assert!(
            installer.contains(r#"-Action Add -InstallDir "$INSTDIR" -MarkerKey "${UNINSTKEY}""#),
            "the optional PATH action must add the install directory"
        );
        assert!(
            installer
                .contains(r#"-Action Remove -InstallDir "$INSTDIR" -MarkerKey "${UNINSTKEY}""#),
            "uninstall must remove the optional PATH entry"
        );

        let path_script = include_str!("../cli-path.ps1");
        assert!(
            path_script.contains(
                r#"if ($null -eq $marker -or $marker.GetValue("CliPathAdded", 0) -ne 1)"#
            ),
            "PATH cleanup must require Aangan's ownership marker"
        );
        assert!(path_script.contains("Remove-AanganPathEntry"));
    }

    #[test]
    fn installer_removes_aangan_local_data_when_requested() {
        let installer = include_str!("../installer.nsi");
        let checked_data_deletion = installer
            .find("${If} $DeleteAppDataCheckboxState = 1")
            .expect("checked data-deletion guard");
        let update_guard = installer
            .find("${AndIf} $UpdateMode <> 1")
            .expect("update-mode guard");
        let cleanup_call = installer
            .find(r#"-File "$INSTDIR\safe-delete-appdata.ps1""#)
            .expect("reparse-safe cleanup helper call");
        let path_cleanup_call = installer
            .find(r#"-Action Remove -InstallDir "$INSTDIR" -MarkerKey "${UNINSTKEY}""#)
            .expect("CLI PATH cleanup call");
        let install_directory_deletion = installer
            .find("; Delete the app directory and its content from disk")
            .expect("app-directory cleanup section");

        assert!(checked_data_deletion < update_guard);
        assert!(update_guard < cleanup_call);
        assert!(path_cleanup_call < cleanup_call);
        assert!(cleanup_call < install_directory_deletion);
        assert!(!installer.contains(r#"RmDir /r "$LOCALAPPDATA\${PRODUCTNAME}""#));
        let cleanup_script = include_str!("../safe-delete-appdata.ps1");
        assert!(cleanup_script.contains("[System.IO.FileAttributes]::ReparsePoint"));
        assert!(cleanup_script.contains("[System.IO.Directory]::EnumerateFileSystemEntries"));
        assert!(cleanup_script.contains("$ExcludedPath"));
    }

    #[cfg(windows)]
    #[test]
    fn app_data_cleanup_does_not_follow_junctions() {
        use std::process::Command;

        let directory = tempfile::tempdir().expect("temporary test directory");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("safe-delete-appdata.ps1");
        let absent_roaming = directory.path().join("absent-roaming-data");
        let absent_local = directory.path().join("absent-local-data");
        let quote_path = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "''"));
        let create_junction = |link: &Path, target: &Path| {
            let command = format!(
                "New-Item -ItemType Junction -Path {} -Target {} | Out-Null",
                quote_path(link),
                quote_path(target)
            );
            let output = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(command)
                .output()
                .expect("create junction");
            assert!(
                output.status.success(),
                "junction creation failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let run_cleanup = |data_path: &Path, excluded_path: Option<&Path>| {
            let mut command = Command::new("powershell.exe");
            command
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                ])
                .arg(&script)
                .arg("-RoamingDataPath")
                .arg(&absent_roaming)
                .arg("-LocalDataPath")
                .arg(&absent_local)
                .arg("-AanganDataPath")
                .arg(data_path);
            if let Some(excluded_path) = excluded_path {
                command.arg("-ExcludedPath").arg(excluded_path);
            }
            command.output().expect("run safe app-data cleanup")
        };

        let app_data = directory.path().join("Aangan");
        let external_models = directory.path().join("external-models");
        let model = external_models.join("model.gguf");
        std::fs::create_dir_all(&app_data).expect("Aangan data directory");
        std::fs::create_dir_all(&external_models).expect("external model directory");
        std::fs::write(&model, b"external model").expect("external model file");
        create_junction(&app_data.join("models"), &external_models);

        let output = run_cleanup(&app_data, None);

        assert!(
            output.status.success(),
            "cleanup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!app_data.exists());
        assert!(model.exists());

        let external_app_data = directory.path().join("external-app-data");
        let external_marker = external_app_data.join("marker.txt");
        let app_data_junction = directory.path().join("Aangan-link");
        std::fs::create_dir_all(&external_app_data).expect("external app-data directory");
        std::fs::write(&external_marker, b"external data").expect("external marker file");
        create_junction(&app_data_junction, &external_app_data);

        let output = run_cleanup(&app_data_junction, None);
        assert!(
            output.status.success(),
            "root junction cleanup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!app_data_junction.exists());
        assert!(external_marker.exists());

        let install_data = directory.path().join("Aangan-with-uninstaller");
        let cached_data = install_data.join("models");
        let uninstaller = install_data.join("uninstall.exe");
        std::fs::create_dir_all(&cached_data).expect("install data directory");
        std::fs::write(cached_data.join("model.gguf"), b"managed model")
            .expect("managed model file");
        std::fs::write(&uninstaller, b"running uninstaller").expect("uninstaller placeholder");

        let output = run_cleanup(&install_data, Some(&uninstaller));

        assert!(
            output.status.success(),
            "cleanup with an excluded uninstaller failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(install_data.exists());
        assert!(uninstaller.exists());
        assert!(!cached_data.exists());
    }

    #[test]
    fn installer_shortcuts_use_the_desktop_executable_icon() {
        let installer = include_str!("../installer.nsi");
        assert!(
            installer.contains(r#"${IShellLink::SetIconLocation} $0 '(w "${icon}", i 0)'"#),
            "migrated shortcuts must explicitly set their icon location"
        );
        assert_eq!(
            installer
                .matches(r#"!insertmacro SetShortcutIcon "#)
                .count(),
            6,
            "new and migrated Start Menu and desktop shortcuts must set their icon"
        );
        assert_shortcut_sets_icon_after_create(
            installer,
            r#"CreateShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe""#,
            r#"!insertmacro SetShortcutIcon "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe""#,
        );
        assert_shortcut_sets_icon_after_create(
            installer,
            r#"CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe""#,
            r#"!insertmacro SetShortcutIcon "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe""#,
        );
        assert_shortcut_sets_icon_after_create(
            installer,
            r#"CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe""#,
            r#"!insertmacro SetShortcutIcon "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe""#,
        );
    }

    fn assert_shortcut_sets_icon_after_create(installer: &str, creation: &str, icon: &str) {
        let creation_index = installer.find(creation).expect("new shortcut is created");
        let remaining = &installer[creation_index + creation.len()..];
        let icon_index = remaining.find(icon).expect("shortcut icon is set");
        let app_user_model_id_index = remaining
            .find("!insertmacro SetLnkAppUserModelId")
            .expect("shortcut AppUserModelId is set");
        assert!(
            icon_index < app_user_model_id_index,
            "shortcut icon location must be persisted before its AppUserModelId"
        );
    }

    #[test]
    fn save_validation_rejects_relative_paths() {
        let error = validate_save_request(Path::new("report.json"), "{}", true)
            .expect_err("relative path should be rejected");
        assert!(error.contains("absolute"));
    }

    #[test]
    fn uses_aangan_folder_and_preserves_legacy_catalog_files() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let local_data_dir = directory.path().join("Local");
        let legacy_data_dir = local_data_dir.join("io.github.panthak4tech.aangan");
        std::fs::create_dir_all(&legacy_data_dir).expect("legacy data directory");
        std::fs::write(
            legacy_data_dir.join("catalog-cache.v1.json"),
            "cached catalog",
        )
        .expect("legacy catalog cache");
        std::fs::write(legacy_data_dir.join("settings.json"), "catalog settings")
            .expect("legacy settings");

        let data_dir = app_data_dir_at(&local_data_dir, &legacy_data_dir)
            .expect("new application data directory");

        assert_eq!(data_dir, local_data_dir.join("Aangan"));
        assert_eq!(
            std::fs::read_to_string(data_dir.join("catalog-cache.v1.json"))
                .expect("migrated catalog cache"),
            "cached catalog"
        );
        assert_eq!(
            std::fs::read_to_string(data_dir.join("settings.json")).expect("migrated settings"),
            "catalog settings"
        );
        assert!(legacy_data_dir.join("catalog-cache.v1.json").exists());
    }

    #[test]
    fn save_validation_rejects_unsupported_extensions() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let error = validate_save_request(&directory.path().join("report.csv"), "{}", true)
            .expect_err("unsupported extension should be rejected");
        assert!(error.contains("extension"));
    }

    #[test]
    fn save_validation_accepts_markdown_exports() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("chat.md");
        assert!(validate_save_request(&path, "# Chat\n", true).is_ok());
    }

    #[test]
    fn save_validation_rejects_oversize_contents() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let contents = "x".repeat(MAX_TEXT_FILE_BYTES + 1);
        let error = validate_save_request(&directory.path().join("report.txt"), &contents, true)
            .expect_err("oversize contents should be rejected");
        assert!(error.contains("5 MiB"));
    }

    #[test]
    fn save_writes_exact_bytes_and_overwrites_existing_files() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("report.json");
        let contents = "{\"report\":\"Aangan\"}";

        let saved =
            save_text_file_blocking(path.to_string_lossy().as_ref(), contents).expect("first save");
        assert_eq!(saved.path, path.to_string_lossy());
        assert_eq!(saved.bytes, contents.len());
        assert_eq!(
            std::fs::read(&path).expect("read saved report"),
            contents.as_bytes()
        );

        let replacement = "{\"report\":\"updated\"}";
        save_text_file_blocking(path.to_string_lossy().as_ref(), replacement).expect("overwrite");
        assert_eq!(
            std::fs::read(&path).expect("read overwritten report"),
            replacement.as_bytes()
        );
    }

    #[test]
    fn app_paths_use_the_existing_absolute_data_directory() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let paths = app_paths_for_existing_dir(directory.path()).expect("app paths");
        let data_dir = Path::new(&paths.data_dir);

        assert!(data_dir.is_absolute());
        assert!(data_dir.is_dir());
        assert!(paths.data_dir_exists);
        assert_eq!(data_dir, directory.path());
    }
}
