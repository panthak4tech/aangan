use aangan_net::{DlState, DownloadSpec, NetGate, Progress, Purpose, download::download};
use aangan_runtime::{
    extract::{RUNTIME_LIMITS, extract_zip_safely},
    manifest::{self, RuntimeEntry, RuntimeManifest, RuntimeVariant},
    variant::{HwFacts, Kind, pick_variant},
};
use fs4::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::Emitter;
use tokio_util::sync::CancellationToken;
use url::Url;

pub mod supervisor;

use crate::catalog::signature::{CATALOG_PUBLIC_KEYS, verify_catalog};

const RUNTIME_MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/panthak4tech/aangan/main/catalog/runtimes.v1.json";
const MAX_SIGNATURE_BYTES: usize = 4 * 1024;
const RUNTIME_CACHE_FILE: &str = "runtime-manifest-cache.v1.json";
const RUNTIME_SETTINGS_FILE: &str = "runtime-settings.json";
const INSTALL_RECORD_FILE: &str = "aangan-runtime.json";
const SMOKE_TEST_TIMEOUT: Duration = Duration::from_secs(15);
static RUNTIME_CACHE_COMMIT_LOCK: Mutex<()> = Mutex::new(());
static RUNTIME_SETTINGS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SignedRuntimeCache {
    manifest_json: Vec<u8>,
    signature: String,
}

fn trusted_runtime_root(data_dir: &Path) -> Result<Option<PathBuf>, String> {
    let canonical_data_dir = fs::canonicalize(data_dir)
        .map_err(|error| format!("could not resolve app data folder: {error}"))?;
    let root = canonical_data_dir.join("runtimes");
    match fs::symlink_metadata(&root) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err("runtime folder is not a regular directory".into())
        }
        Ok(_) => {
            let canonical = fs::canonicalize(&root)
                .map_err(|error| format!("could not resolve runtime folder: {error}"))?;
            if canonical != canonical_data_dir.join("runtimes") {
                return Err("runtime folder resolves outside the application data folder".into());
            }
            Ok(Some(canonical))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("could not inspect runtime folder: {error}")),
    }
}

async fn ensure_runtime_folder(data_dir: &Path, components: &[&str]) -> Result<PathBuf, String> {
    let canonical_data_dir = tokio::fs::canonicalize(data_dir)
        .await
        .map_err(|error| format!("could not resolve app data folder: {error}"))?;
    let root = canonical_data_dir.join("runtimes");
    let mut current = root.clone();
    ensure_directory_component(&canonical_data_dir, &mut current).await?;
    for component in components {
        if !is_safe_component(component) {
            return Err("runtime path components are invalid".into());
        }
        current.push(component);
        ensure_directory_component(&canonical_data_dir, &mut current).await?;
    }
    Ok(current)
}

async fn ensure_directory_component(
    canonical_data_dir: &Path,
    path: &mut PathBuf,
) -> Result<(), String> {
    match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err("runtime path is not a regular directory".into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tokio::fs::create_dir(&path)
                .await
                .map_err(|error| format!("could not create runtime folder: {error}"))?;
        }
        Err(error) => return Err(format!("could not inspect runtime folder: {error}")),
    }
    let canonical = tokio::fs::canonicalize(&path)
        .await
        .map_err(|error| format!("could not resolve runtime folder: {error}"))?;
    if !canonical.starts_with(canonical_data_dir) {
        return Err("runtime folder resolves outside the application data folder".into());
    }
    *path = canonical;
    Ok(())
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct RuntimeSettings {
    pub(crate) default_runtime: Option<InstalledRuntimeKey>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstalledRuntimeKey {
    pub(crate) runtime_id: String,
    pub(crate) version: String,
    pub(crate) variant: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeInstallRecord {
    schema: u32,
    runtime_id: String,
    version: String,
    variant: String,
    server_exe: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCatalog {
    pub generated_at: String,
    pub signature_verified: bool,
    pub warning: Option<String>,
    pub update_status: Option<RuntimeUpdateStatus>,
    pub default_runtime: Option<InstalledRuntimeKey>,
    pub runtimes: Vec<RuntimeCard>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeUpdateStatus {
    Updated,
    Unchanged,
}

fn manifest_update_status(
    candidate: &RuntimeManifest,
    current: &RuntimeManifest,
) -> Result<RuntimeUpdateStatus, String> {
    if candidate.generated_at < current.generated_at {
        return Err("The fetched runtime manifest is older than the accepted manifest.".into());
    }
    if candidate.generated_at == current.generated_at {
        Ok(RuntimeUpdateStatus::Unchanged)
    } else {
        Ok(RuntimeUpdateStatus::Updated)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCard {
    pub id: String,
    pub display_name: String,
    pub version: String,
    pub license: String,
    pub homepage: String,
    pub recommended_variant: Option<String>,
    pub recommendation_reason: String,
    pub variants: Vec<RuntimeVariantCard>,
    pub installed: Vec<InstalledRuntime>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeVariantCard {
    pub variant: String,
    pub kind: Kind,
    pub requires_cuda_driver: Option<u32>,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledRuntime {
    pub runtime_id: String,
    pub version: String,
    pub variant: String,
    pub path: String,
    pub size_bytes: u64,
    pub is_default: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStorageEntry {
    pub runtime_id: String,
    pub version: String,
    pub variant: String,
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeInstallResult {
    pub runtime_id: String,
    pub version: String,
    pub variant: String,
    pub path: String,
    pub warning: Option<String>,
}

struct LoadedManifest {
    manifest: RuntimeManifest,
    signature_verified: bool,
    warning: Option<String>,
}

pub fn list(data_dir: &Path, bundled_json: &str) -> Result<RuntimeCatalog, String> {
    let loaded = load_manifest(data_dir, bundled_json)?;
    let settings = load_settings(data_dir)?;
    let hardware = hwprobe::runtime_facts();
    let hw = HwFacts {
        nvidia_cuda_driver: hardware.nvidia_cuda_driver,
        has_discrete_gpu: hardware.has_discrete_gpu,
    };
    let installed = installed_runtimes(data_dir, settings.default_runtime.as_ref())?;
    let runtimes = loaded
        .manifest
        .runtimes
        .iter()
        .map(|runtime| runtime_card(runtime, &hw, &installed))
        .collect();
    Ok(RuntimeCatalog {
        generated_at: loaded.manifest.generated_at,
        signature_verified: loaded.signature_verified,
        warning: loaded.warning,
        update_status: None,
        default_runtime: settings.default_runtime,
        runtimes,
    })
}

pub async fn check_updates(
    gate: &Arc<NetGate>,
    data_dir: &Path,
    bundled_json: &str,
) -> Result<RuntimeCatalog, String> {
    if gate.is_offline() {
        return Err("Offline mode is on. Turn it off to check for runtime updates.".into());
    }
    let url = Url::parse(RUNTIME_MANIFEST_URL)
        .map_err(|error| format!("runtime manifest URL is invalid: {error}"))?;
    if !is_runtime_manifest_url(&url) {
        return Err("runtime manifest URL is not allow-listed".into());
    }
    let mut signature_url = url.clone();
    signature_url.set_path(&format!("{}.minisig", url.path()));
    let bytes = fetch_limited(gate, &url, manifest::MAX_MANIFEST_BYTES, "runtime manifest").await?;
    let signature_bytes = fetch_limited(
        gate,
        &signature_url,
        MAX_SIGNATURE_BYTES,
        "runtime manifest signature",
    )
    .await?;
    let signature = std::str::from_utf8(&signature_bytes)
        .map_err(|_| "runtime manifest signature is malformed".to_string())?;
    verify_catalog(&bytes, signature, CATALOG_PUBLIC_KEYS)
        .map_err(|error| format!("runtime manifest signature is invalid: {error}"))?;
    let updated = parse_manifest(&bytes)?;
    let update_lock = RUNTIME_CACHE_COMMIT_LOCK
        .lock()
        .map_err(|error| format!("runtime manifest cache lock is unavailable: {error}"))?;
    let existing = load_manifest(data_dir, bundled_json)?;
    let update_status = manifest_update_status(&updated, &existing.manifest)?;
    if update_status == RuntimeUpdateStatus::Unchanged {
        drop(update_lock);
        let mut catalog = list(data_dir, bundled_json)?;
        catalog.update_status = Some(RuntimeUpdateStatus::Unchanged);
        return Ok(catalog);
    }
    let cache = SignedRuntimeCache {
        manifest_json: bytes,
        signature: signature.to_string(),
    };
    let encoded = serde_json::to_vec(&cache)
        .map_err(|error| format!("could not encode runtime manifest cache: {error}"))?;
    write_atomic(
        &data_dir.join(RUNTIME_CACHE_FILE),
        &encoded,
        "runtime manifest cache",
    )?;
    drop(update_lock);
    let mut catalog = list(data_dir, bundled_json)?;
    catalog.update_status = Some(RuntimeUpdateStatus::Updated);
    Ok(catalog)
}

pub async fn install(
    app: &tauri::AppHandle,
    gate: &Arc<NetGate>,
    data_dir: &Path,
    bundled_json: &str,
    runtime_id: &str,
    version: &str,
    variant_name: &str,
) -> Result<RuntimeInstallResult, String> {
    if gate.is_offline() {
        return Err("Offline mode is on. Turn it off to install a runtime.".into());
    }
    let loaded = load_manifest(data_dir, bundled_json)?;
    let runtime = loaded
        .manifest
        .runtimes
        .iter()
        .find(|runtime| runtime.id == runtime_id)
        .ok_or_else(|| format!("runtime is not in the signed manifest: {runtime_id}"))?;
    if runtime.version != version {
        return Err("runtime_manifest_changed".into());
    }
    let variant = runtime
        .variants
        .iter()
        .find(|variant| variant.meta.variant == variant_name)
        .ok_or_else(|| format!("variant is not available: {variant_name}"))?;
    install_variant(app, gate, data_dir, runtime, variant).await
}

pub fn remove(
    data_dir: &Path,
    runtime_id: &str,
    version: &str,
    variant: &str,
) -> Result<(), String> {
    if !is_safe_component(runtime_id) || !is_safe_component(version) || !is_safe_component(variant)
    {
        return Err("runtime path components are invalid".into());
    }
    if runtime_id == "_downloads" {
        return Err("runtime path components are invalid".into());
    }
    let _settings_lock = RUNTIME_SETTINGS_LOCK
        .lock()
        .map_err(|error| format!("runtime settings lock is unavailable: {error}"))?;
    let canonical_data_dir = fs::canonicalize(data_dir)
        .map_err(|error| format!("could not resolve app data folder: {error}"))?;
    let runtime_root = canonical_data_dir.join("runtimes");
    let runtime_dir = runtime_root.join(runtime_id);
    let target = runtime_dir.join(format!("{version}-{variant}"));
    for path in [&runtime_root, &runtime_dir] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err("runtime path is not a regular directory".into());
            }
            Ok(_) => {}
            Err(error) => return Err(format!("could not inspect runtime folder: {error}")),
        }
    }
    let metadata = fs::symlink_metadata(&target)
        .map_err(|error| format!("could not inspect installed runtime: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("installed runtime is not a regular directory".into());
    }
    let canonical_root = fs::canonicalize(&runtime_root)
        .map_err(|error| format!("could not resolve runtime folder: {error}"))?;
    let canonical_runtime_dir = fs::canonicalize(&runtime_dir)
        .map_err(|error| format!("could not resolve runtime id folder: {error}"))?;
    let canonical_target = fs::canonicalize(&target)
        .map_err(|error| format!("could not resolve installed runtime: {error}"))?;
    if canonical_root != canonical_data_dir.join("runtimes")
        || !canonical_runtime_dir.starts_with(&canonical_root)
        || canonical_target.parent() != Some(canonical_runtime_dir.as_path())
    {
        return Err("installed runtime resolves outside the runtimes folder".into());
    }
    let key = InstalledRuntimeKey {
        runtime_id: runtime_id.to_string(),
        version: version.to_string(),
        variant: variant.to_string(),
    };
    let mut settings = load_settings_locked(data_dir, None)?;
    let previous_default = settings.default_runtime.clone();
    let removes_default = previous_default.as_ref() == Some(&key);
    let remaining = installed_runtimes(data_dir, None)?
        .into_iter()
        .filter(|runtime| {
            runtime.runtime_id != key.runtime_id
                || runtime.version != key.version
                || runtime.variant != key.variant
        })
        .collect::<Vec<_>>();
    let update_default =
        removes_default || (settings.default_runtime.is_none() && remaining.len() == 1);
    if update_default {
        settings.default_runtime = if removes_default {
            select_default_runtime(&remaining, Some(&key.variant))
        } else {
            select_default_runtime(&remaining, None)
        };
        save_settings(data_dir, &settings)?;
    }
    if let Err(error) = fs::remove_dir_all(&canonical_target) {
        if update_default {
            settings.default_runtime = previous_default;
            if let Err(restore_error) = save_settings(data_dir, &settings) {
                return Err(format!(
                    "could not remove installed runtime: {error}; could not restore its default setting: {restore_error}"
                ));
            }
        }
        return Err(format!("could not remove installed runtime: {error}"));
    }
    Ok(())
}

pub fn set_default(
    data_dir: &Path,
    runtime_id: &str,
    version: &str,
    variant: &str,
) -> Result<(), String> {
    let _settings_lock = RUNTIME_SETTINGS_LOCK
        .lock()
        .map_err(|error| format!("runtime settings lock is unavailable: {error}"))?;
    let key = InstalledRuntimeKey {
        runtime_id: runtime_id.to_string(),
        version: version.to_string(),
        variant: variant.to_string(),
    };
    if !installed_runtimes(data_dir, None)?.iter().any(|runtime| {
        runtime.runtime_id == key.runtime_id
            && runtime.version == key.version
            && runtime.variant == key.variant
    }) {
        return Err("the selected runtime is not installed".into());
    }
    let mut settings = load_settings_locked(data_dir, None)?;
    settings.default_runtime = Some(key);
    save_settings(data_dir, &settings)
}

pub fn promote_updated_default(
    data_dir: &Path,
    expected_default: &InstalledRuntimeKey,
    updated_runtime: &InstalledRuntimeKey,
) -> Result<bool, String> {
    let _settings_lock = RUNTIME_SETTINGS_LOCK
        .lock()
        .map_err(|error| format!("runtime settings lock is unavailable: {error}"))?;
    let installed = installed_runtimes(data_dir, None)?;
    if !installed.iter().any(|runtime| {
        runtime.runtime_id == updated_runtime.runtime_id
            && runtime.version == updated_runtime.version
            && runtime.variant == updated_runtime.variant
    }) {
        return Err("the updated runtime is not installed".into());
    }
    let mut settings = read_settings(data_dir)?;
    if settings.default_runtime.as_ref() != Some(expected_default) {
        return Ok(false);
    }
    settings.default_runtime = Some(updated_runtime.clone());
    save_settings(data_dir, &settings)?;
    Ok(true)
}

pub fn storage_entries(data_dir: &Path) -> Result<Vec<RuntimeStorageEntry>, String> {
    installed_runtimes(data_dir, None).map(|items| {
        items
            .into_iter()
            .map(|item| RuntimeStorageEntry {
                runtime_id: item.runtime_id,
                version: item.version,
                variant: item.variant,
                path: item.path,
                size_bytes: item.size_bytes,
            })
            .collect()
    })
}

pub fn cleanup_stale_tmp(data_dir: &Path) -> Result<(), String> {
    let root = match trusted_runtime_root(data_dir)? {
        Some(root) => root,
        None => return Ok(()),
    };
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("could not list runtime folders: {error}")),
    };
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("could not read runtime folder entry: {error}"))?;
        let metadata = entry
            .file_type()
            .map_err(|error| format!("could not inspect runtime folder: {error}"))?;
        if metadata.is_symlink() || !metadata.is_dir() {
            continue;
        }
        let children = fs::read_dir(entry.path())
            .map_err(|error| format!("could not list runtime versions: {error}"))?;
        for child in children {
            let child =
                child.map_err(|error| format!("could not read runtime version entry: {error}"))?;
            let name = child.file_name();
            if !name.to_string_lossy().ends_with(".tmp") {
                continue;
            }
            let metadata = child
                .file_type()
                .map_err(|error| format!("could not inspect temporary runtime: {error}"))?;
            if metadata.is_symlink() || !metadata.is_dir() {
                continue;
            }
            let install_name = name.to_string_lossy();
            let install_name = install_name
                .strip_suffix(".tmp")
                .ok_or_else(|| "temporary runtime folder has an invalid name".to_string())?;
            let lock_path = child
                .path()
                .with_file_name(format!("{install_name}.install.lock"));
            let lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(|error| {
                    format!(
                        "could not open runtime installation lock {}: {error}",
                        lock_path.display()
                    )
                })?;
            match FileExt::try_lock(&lock) {
                Ok(()) => {}
                Err(fs4::TryLockError::WouldBlock) => continue,
                Err(fs4::TryLockError::Error(error)) => {
                    return Err(format!("could not lock stale runtime folder: {error}"));
                }
            }
            fs::remove_dir_all(child.path())
                .map_err(|error| format!("could not remove stale runtime folder: {error}"))?;
        }
    }
    Ok(())
}

pub fn cleanup_stale_tmp_best_effort(data_dir: &Path) {
    if let Err(error) = cleanup_stale_tmp(data_dir) {
        eprintln!("could not clean up stale runtime folders: {error}");
    }
}

fn runtime_card(
    runtime: &RuntimeEntry,
    hardware: &HwFacts,
    all_installed: &[InstalledRuntime],
) -> RuntimeCard {
    let offered = runtime
        .variants
        .iter()
        .map(|variant| variant.meta.clone())
        .collect::<Vec<_>>();
    let recommended = pick_variant(&offered, hardware);
    let recommendation_reason = match recommended.map(|variant| variant.kind) {
        Some(Kind::Cuda) => "Your NVIDIA driver supports this CUDA build.",
        Some(Kind::Vulkan) => "A discrete GPU is available; CUDA is unavailable or unsupported.",
        _ => "CPU is the compatible fallback for this PC.",
    }
    .to_string();
    RuntimeCard {
        id: runtime.id.clone(),
        display_name: runtime.display_name.clone(),
        version: runtime.version.clone(),
        license: runtime.license.clone(),
        homepage: runtime.homepage.clone(),
        recommended_variant: recommended.map(|variant| variant.variant.clone()),
        recommendation_reason,
        variants: runtime
            .variants
            .iter()
            .map(|variant| RuntimeVariantCard {
                variant: variant.meta.variant.clone(),
                kind: variant.meta.kind,
                requires_cuda_driver: variant.meta.requires_cuda_driver,
                size_bytes: variant.files.iter().map(|file| file.size_bytes).sum(),
            })
            .collect(),
        installed: all_installed
            .iter()
            .filter(|installed| installed.runtime_id == runtime.id)
            .cloned()
            .collect(),
    }
}

async fn install_variant(
    app: &tauri::AppHandle,
    gate: &Arc<NetGate>,
    data_dir: &Path,
    runtime: &RuntimeEntry,
    variant: &RuntimeVariant,
) -> Result<RuntimeInstallResult, String> {
    let runtime_dir = ensure_runtime_folder(data_dir, &[&runtime.id]).await?;
    let folder_name = format!("{}-{}", runtime.version, variant.meta.variant);
    let final_path = runtime_dir.join(&folder_name);
    let temporary = runtime_dir.join(format!("{folder_name}.tmp"));
    let lock_path = runtime_dir.join(format!("{folder_name}.install.lock"));
    let _install_lock = open_install_lock(&lock_path)?;
    if path_exists(&final_path).await? {
        return Err("this runtime version is already installed".into());
    }
    if path_exists(&temporary).await? {
        return Err("a temporary installation already exists and needs cleanup".into());
    }
    let downloads_dir = ensure_runtime_folder(
        data_dir,
        &[
            "_downloads",
            &runtime.id,
            &runtime.version,
            &variant.meta.variant,
        ],
    )
    .await?;
    let mut archives = Vec::with_capacity(variant.files.len());
    let total_size = variant
        .files
        .iter()
        .fold(0_u64, |sum, file| sum.saturating_add(file.size_bytes));
    for (index, file) in variant.files.iter().enumerate() {
        let url = Url::parse(&file.url)
            .map_err(|error| format!("runtime download URL is invalid: {error}"))?;
        let filename = url
            .path_segments()
            .and_then(Iterator::last)
            .filter(|name| is_safe_component(name))
            .ok_or_else(|| "runtime download filename is invalid".to_string())?;
        let destination = downloads_dir.join(filename);
        let progress_id = runtime_progress_id(runtime, &variant.meta.variant);
        let spec = DownloadSpec {
            id: format!("{progress_id}:{index}"),
            url: file.url.clone(),
            dest: destination.clone(),
            sha256: file.sha256.clone(),
            size: file.size_bytes,
            purpose: Purpose::RuntimeDownload,
        };
        let completed_bytes = variant.files[..index].iter().fold(0_u64, |sum, previous| {
            sum.saturating_add(previous.size_bytes)
        });
        let app_handle = app.clone();
        let downloaded = match download(gate, &spec, &CancellationToken::new(), move |progress| {
            let mut progress = progress;
            progress.done = completed_bytes.saturating_add(progress.done);
            progress.total = total_size;
            if progress.state == DlState::Done {
                progress.state = DlState::Downloading;
            }
            if let Err(error) = app_handle.emit("runtimes://progress", progress) {
                eprintln!("could not emit runtime progress: {error}");
            }
        })
        .await
        {
            Ok(path) => path,
            Err(error) => {
                let message = error.to_string();
                emit_progress(
                    app,
                    Progress {
                        id: progress_id.clone(),
                        state: DlState::Failed(message.clone()),
                        done: 0,
                        total: total_size,
                        bytes_per_sec: 0,
                        eta_secs: None,
                    },
                );
                return Err(message);
            }
        };
        archives.push(downloaded);
    }

    if path_exists(&temporary).await? || path_exists(&final_path).await? {
        return Err("this runtime version or a temporary install already exists".into());
    }

    emit_progress(
        app,
        Progress {
            id: runtime_progress_id(runtime, &variant.meta.variant),
            state: DlState::Verifying,
            done: total_size,
            total: total_size,
            bytes_per_sec: 0,
            eta_secs: None,
        },
    );
    tokio::fs::create_dir(&temporary)
        .await
        .map_err(|error| format!("could not create temporary runtime folder: {error}"))?;
    let extraction = async {
        for archive in &archives {
            let archive = archive.clone();
            let destination = temporary.clone();
            tokio::task::spawn_blocking(move || {
                extract_zip_safely(&archive, &destination, &RUNTIME_LIMITS)
            })
            .await
            .map_err(|error| format!("runtime extraction task failed: {error}"))??;
        }
        let executable = safe_runtime_file(&temporary, &variant.server_exe)?;
        let smoke_path = executable.clone();
        tokio::task::spawn_blocking(move || smoke_test(&smoke_path))
            .await
            .map_err(|error| format!("runtime smoke test task failed: {error}"))??;
        let record = RuntimeInstallRecord {
            schema: 1,
            runtime_id: runtime.id.clone(),
            version: runtime.version.clone(),
            variant: variant.meta.variant.clone(),
            server_exe: variant.server_exe.clone(),
        };
        let record_bytes = serde_json::to_vec(&record)
            .map_err(|error| format!("could not encode runtime install record: {error}"))?;
        tokio::fs::write(temporary.join(INSTALL_RECORD_FILE), record_bytes)
            .await
            .map_err(|error| format!("could not write runtime install record: {error}"))?;
        tokio::fs::rename(&temporary, &final_path)
            .await
            .map_err(|error| format!("could not finish runtime installation: {error}"))?;
        Ok::<(), String>(())
    }
    .await;

    if let Err(error) = extraction {
        match tokio::fs::remove_dir_all(&temporary).await {
            Ok(()) => {}
            Err(cleanup_error) if cleanup_error.kind() == std::io::ErrorKind::NotFound => {}
            Err(cleanup_error) => {
                return Err(format!(
                    "{error}; temporary runtime cleanup failed: {cleanup_error}"
                ));
            }
        }
        emit_progress(
            app,
            Progress {
                id: runtime_progress_id(runtime, &variant.meta.variant),
                state: DlState::Failed(error.clone()),
                done: total_size,
                total: total_size,
                bytes_per_sec: 0,
                eta_secs: None,
            },
        );
        return Err(error);
    }

    let warning = remove_archives(&archives).await;
    if let Some(warning) = &warning {
        eprintln!("{warning}");
    }
    let installed = RuntimeInstallResult {
        runtime_id: runtime.id.clone(),
        version: runtime.version.clone(),
        variant: variant.meta.variant.clone(),
        path: final_path.to_string_lossy().into_owned(),
        warning,
    };
    emit_progress(
        app,
        Progress {
            id: runtime_progress_id(runtime, &variant.meta.variant),
            state: DlState::Done,
            done: total_size,
            total: total_size,
            bytes_per_sec: 0,
            eta_secs: None,
        },
    );
    let key = InstalledRuntimeKey {
        runtime_id: installed.runtime_id.clone(),
        version: installed.version.clone(),
        variant: installed.variant.clone(),
    };
    set_default_after_install(data_dir, &key)?;
    Ok(installed)
}

fn runtime_progress_id(runtime: &RuntimeEntry, variant: &str) -> String {
    format!("runtime-{}-{}-{variant}", runtime.id, runtime.version)
}

fn open_install_lock(path: &Path) -> Result<fs::File, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("could not open runtime installation lock: {error}"))?;
    match FileExt::try_lock(&file) {
        Ok(()) => Ok(file),
        Err(fs4::TryLockError::WouldBlock) => {
            Err("an installation of this runtime variant is already in progress".into())
        }
        Err(fs4::TryLockError::Error(error)) => {
            Err(format!("could not lock runtime installation: {error}"))
        }
    }
}

async fn remove_archives(archives: &[PathBuf]) -> Option<String> {
    let mut errors = Vec::new();
    for archive in archives {
        match tokio::fs::remove_file(archive).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => errors.push(format!("{}: {error}", archive.display())),
        }
    }
    if errors.is_empty() {
        None
    } else {
        Some(format!(
            "Runtime installed, but could not remove download archive(s): {}",
            errors.join("; ")
        ))
    }
}

fn emit_progress(app: &tauri::AppHandle, progress: Progress) {
    if let Err(error) = app.emit("runtimes://progress", progress) {
        eprintln!("could not emit runtime progress: {error}");
    }
}

fn safe_runtime_file(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let relative_path = Path::new(relative);
    if relative.is_empty()
        || relative.contains(['\\', ':'])
        || relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err("runtime server executable path is unsafe".into());
    }
    let root = fs::canonicalize(root)
        .map_err(|error| format!("could not resolve temporary runtime folder: {error}"))?;
    let file = root.join(relative_path);
    let metadata = fs::symlink_metadata(&file)
        .map_err(|error| format!("runtime server executable is missing: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("runtime server executable is not a regular file".into());
    }
    let canonical = fs::canonicalize(&file)
        .map_err(|error| format!("could not resolve runtime server executable: {error}"))?;
    if !canonical.starts_with(&root) {
        return Err("runtime server executable resolves outside the install folder".into());
    }
    Ok(canonical)
}

fn smoke_test(executable: &Path) -> Result<(), String> {
    let mut command = Command::new(executable);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("could not run llama-server.exe --version: {error}"))?;
    let deadline = Instant::now() + SMOKE_TEST_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(if status.code() == Some(0xC0000135_u32 as i32) {
                    "A Windows component is missing. Install the Microsoft Visual C++ Redistributable (x64) and try again.".into()
                } else {
                    format!("llama-server.exe --version exited with {status}")
                });
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                stop_smoke_child(&mut child).map_err(|error| {
                    format!("runtime smoke test timed out and could not be stopped: {error}")
                })?;
                return Err("llama-server.exe --version timed out after 15 seconds".into());
            }
            Err(error) => {
                let message = format!("could not wait for runtime smoke test: {error}");
                return match stop_smoke_child(&mut child) {
                    Ok(()) => Err(message),
                    Err(stop_error) => Err(format!(
                        "{message}; could not stop child process: {stop_error}"
                    )),
                };
            }
        }
    }
}

fn stop_smoke_child(child: &mut Child) -> Result<(), String> {
    if let Err(kill_error) = child.kill() {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => return Err(format!("could not kill child process: {kill_error}")),
            Err(wait_error) => {
                return Err(format!(
                    "could not kill child process: {kill_error}; could not inspect process state: {wait_error}"
                ));
            }
        }
    }
    child
        .wait()
        .map(|_| ())
        .map_err(|error| format!("could not reap child process: {error}"))
}

async fn path_exists(path: &Path) -> Result<bool, String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("could not inspect runtime path: {error}")),
    }
}

fn load_manifest(data_dir: &Path, bundled_json: &str) -> Result<LoadedManifest, String> {
    let bundled = parse_manifest(bundled_json.as_bytes())
        .map_err(|error| format!("bundled runtime manifest is invalid: {error}"))?;
    let path = data_dir.join(RUNTIME_CACHE_FILE);
    match fs::read(&path) {
        Ok(bytes) => {
            let cache: SignedRuntimeCache = match serde_json::from_slice(&bytes) {
                Ok(cache) => cache,
                Err(error) => {
                    return Ok(discard_invalid_cache(
                        &path,
                        bundled,
                        format!("cached runtime manifest data is invalid: {error}"),
                    ));
                }
            };
            if let Err(error) =
                verify_catalog(&cache.manifest_json, &cache.signature, CATALOG_PUBLIC_KEYS)
            {
                return Ok(discard_invalid_cache(
                    &path,
                    bundled,
                    format!("cached runtime manifest signature is invalid: {error}"),
                ));
            }
            match parse_manifest(&cache.manifest_json) {
                Ok(cached) if cached.generated_at > bundled.generated_at => Ok(LoadedManifest {
                    manifest: cached,
                    signature_verified: true,
                    warning: None,
                }),
                Ok(_) => Ok(LoadedManifest {
                    manifest: bundled,
                    signature_verified: false,
                    warning: None,
                }),
                Err(error) => Ok(discard_invalid_cache(
                    &path,
                    bundled,
                    format!("cached runtime manifest is invalid: {error}"),
                )),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LoadedManifest {
            manifest: bundled,
            signature_verified: false,
            warning: None,
        }),
        Err(error) => Ok(LoadedManifest {
            manifest: bundled,
            signature_verified: false,
            warning: Some(format!(
                "Cached runtime manifest could not be read; using the bundled manifest. {error}"
            )),
        }),
    }
}

fn discard_invalid_cache(path: &Path, bundled: RuntimeManifest, reason: String) -> LoadedManifest {
    let warning = match fs::remove_file(path) {
        Ok(()) => {
            format!("Cached runtime manifest was rejected; using the bundled manifest. {reason}")
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            format!("Cached runtime manifest was rejected; using the bundled manifest. {reason}")
        }
        Err(error) => format!(
            "Cached runtime manifest was rejected; using the bundled manifest. {reason} Cache removal failed: {error}"
        ),
    };
    eprintln!("{warning}");
    LoadedManifest {
        manifest: bundled,
        signature_verified: false,
        warning: Some(warning),
    }
}

fn parse_manifest(bytes: &[u8]) -> Result<RuntimeManifest, String> {
    if bytes.len() > manifest::MAX_MANIFEST_BYTES {
        return Err("runtime manifest exceeds the 1 MiB limit".into());
    }
    let runtime_manifest: RuntimeManifest = serde_json::from_slice(bytes)
        .map_err(|error| format!("runtime manifest JSON is invalid: {error}"))?;
    manifest::validate(&runtime_manifest)?;
    Ok(runtime_manifest)
}

fn is_runtime_manifest_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("raw.githubusercontent.com")
        && url.path() == "/panthak4tech/aangan/main/catalog/runtimes.v1.json"
        && url.port().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

async fn fetch_limited(
    gate: &Arc<NetGate>,
    url: &Url,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut response = gate
        .get(Purpose::RuntimeManifest, url.as_str(), None)
        .await
        .map_err(|error| format!("could not download {label}: {error}"))?;
    if !response.status().is_success() {
        let status = response.status();
        response
            .finish(false, &format!("HTTP {status}"))
            .map_err(|error| error.to_string())?;
        return Err(format!(
            "{label} server returned an unexpected status: {status}"
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        response
            .finish(false, "exceeds the size limit")
            .map_err(|error| error.to_string())?;
        return Err(format!("{label} exceeds the size limit"));
    }
    let mut bytes = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => {
                let message = format!("could not read {label} response: {error}");
                response
                    .finish(false, &message)
                    .map_err(|finish_error| finish_error.to_string())?;
                return Err(message);
            }
        };
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            response
                .finish(false, "exceeds the size limit")
                .map_err(|error| error.to_string())?;
            return Err(format!("{label} exceeds the size limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    response
        .finish(true, "ok")
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

pub(crate) fn load_settings(data_dir: &Path) -> Result<RuntimeSettings, String> {
    let _settings_lock = RUNTIME_SETTINGS_LOCK
        .lock()
        .map_err(|error| format!("runtime settings lock is unavailable: {error}"))?;
    load_settings_locked(data_dir, None)
}

fn set_default_after_install(
    data_dir: &Path,
    installed_key: &InstalledRuntimeKey,
) -> Result<(), String> {
    let _settings_lock = RUNTIME_SETTINGS_LOCK
        .lock()
        .map_err(|error| format!("runtime settings lock is unavailable: {error}"))?;
    load_settings_locked(data_dir, Some(installed_key)).map(|_| ())
}

fn load_settings_locked(
    data_dir: &Path,
    preferred_default: Option<&InstalledRuntimeKey>,
) -> Result<RuntimeSettings, String> {
    let mut settings = read_settings(data_dir)?;
    let installed = installed_runtimes(data_dir, None)?;
    let current_is_installed = settings.default_runtime.as_ref().is_some_and(|key| {
        installed
            .iter()
            .any(|runtime| runtime_matches_key(runtime, key))
    });
    if current_is_installed {
        return Ok(settings);
    }

    let replacement = preferred_default
        .filter(|key| {
            installed
                .iter()
                .any(|runtime| runtime_matches_key(runtime, key))
        })
        .cloned()
        .or_else(|| {
            settings
                .default_runtime
                .as_ref()
                .and_then(|key| select_default_runtime(&installed, Some(&key.variant)))
        })
        .or_else(|| (installed.len() == 1).then(|| runtime_key(&installed[0])));
    if settings.default_runtime != replacement {
        settings.default_runtime = replacement;
        save_settings(data_dir, &settings)?;
    }
    Ok(settings)
}

fn read_settings(data_dir: &Path) -> Result<RuntimeSettings, String> {
    match fs::read(data_dir.join(RUNTIME_SETTINGS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| format!("runtime settings are invalid: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(RuntimeSettings::default())
        }
        Err(error) => Err(format!("could not read runtime settings: {error}")),
    }
}

fn runtime_matches_key(runtime: &InstalledRuntime, key: &InstalledRuntimeKey) -> bool {
    runtime.runtime_id == key.runtime_id
        && runtime.version == key.version
        && runtime.variant == key.variant
}

fn runtime_key(runtime: &InstalledRuntime) -> InstalledRuntimeKey {
    InstalledRuntimeKey {
        runtime_id: runtime.runtime_id.clone(),
        version: runtime.version.clone(),
        variant: runtime.variant.clone(),
    }
}

fn select_default_runtime(
    installed: &[InstalledRuntime],
    preferred_variant: Option<&str>,
) -> Option<InstalledRuntimeKey> {
    let same_variant = preferred_variant
        .map(|variant| {
            installed
                .iter()
                .filter(|runtime| runtime.variant == variant)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let candidates: Vec<_> = if same_variant.is_empty() {
        installed.iter().collect()
    } else {
        same_variant
    };

    candidates
        .into_iter()
        .max_by(|left, right| {
            compare_runtime_versions(&left.version, &right.version)
                .then_with(|| left.runtime_id.cmp(&right.runtime_id))
                .then_with(|| left.variant.cmp(&right.variant))
        })
        .map(runtime_key)
}

fn compare_runtime_versions(left: &str, right: &str) -> std::cmp::Ordering {
    match (
        left.strip_prefix('b')
            .and_then(|value| value.parse::<u64>().ok()),
        right
            .strip_prefix('b')
            .and_then(|value| value.parse::<u64>().ok()),
    ) {
        (Some(left), Some(right)) => left.cmp(&right),
        _ => left.cmp(right),
    }
}

fn save_settings(data_dir: &Path, settings: &RuntimeSettings) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("could not encode runtime settings: {error}"))?;
    write_atomic(
        &data_dir.join(RUNTIME_SETTINGS_FILE),
        &bytes,
        "runtime settings",
    )
}

pub(crate) fn installed_runtimes(
    data_dir: &Path,
    default_runtime: Option<&InstalledRuntimeKey>,
) -> Result<Vec<InstalledRuntime>, String> {
    let root = match trusted_runtime_root(data_dir)? {
        Some(root) => root,
        None => return Ok(Vec::new()),
    };
    let runtime_dirs = fs::read_dir(&root)
        .map_err(|error| format!("could not list installed runtimes: {error}"))?;
    let mut installed = Vec::new();
    for runtime_dir in runtime_dirs {
        let runtime_dir =
            runtime_dir.map_err(|error| format!("could not read a runtime folder: {error}"))?;
        let metadata = runtime_dir
            .file_type()
            .map_err(|error| format!("could not inspect a runtime folder: {error}"))?;
        if metadata.is_symlink() || !metadata.is_dir() || runtime_dir.file_name() == "_downloads" {
            continue;
        }
        let versions = fs::read_dir(runtime_dir.path())
            .map_err(|error| format!("could not list runtime versions: {error}"))?;
        for version_dir in versions {
            let version_dir = version_dir
                .map_err(|error| format!("could not read a runtime version folder: {error}"))?;
            let metadata = version_dir
                .file_type()
                .map_err(|error| format!("could not inspect a runtime version folder: {error}"))?;
            if metadata.is_symlink() || !metadata.is_dir() {
                continue;
            }
            let record_path = version_dir.path().join(INSTALL_RECORD_FILE);
            let record_bytes = match fs::read(&record_path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    eprintln!(
                        "skipping runtime install record {}: could not read it: {error}",
                        record_path.display()
                    );
                    continue;
                }
            };
            let record: RuntimeInstallRecord = match serde_json::from_slice(&record_bytes) {
                Ok(record) => record,
                Err(error) => {
                    eprintln!(
                        "skipping runtime install record {}: invalid JSON: {error}",
                        record_path.display()
                    );
                    continue;
                }
            };
            if record.schema != 1
                || !is_safe_component(&record.runtime_id)
                || !is_safe_component(&record.version)
                || !is_safe_component(&record.variant)
                || record.variant.ends_with(".tmp")
                || record.runtime_id != runtime_dir.file_name().to_string_lossy()
            {
                eprintln!(
                    "skipping runtime install record {}: invalid schema or identity",
                    record_path.display()
                );
                continue;
            }
            let expected_dir = format!("{}-{}", record.version, record.variant);
            if version_dir.file_name().to_string_lossy() != expected_dir {
                eprintln!(
                    "skipping runtime install record {}: folder name does not match its identity",
                    record_path.display()
                );
                continue;
            }
            let size_bytes = match directory_size(&version_dir.path()) {
                Ok(size) => size,
                Err(error) => {
                    eprintln!(
                        "skipping runtime install record {}: could not size it: {error}",
                        record_path.display()
                    );
                    continue;
                }
            };
            installed.push(InstalledRuntime {
                runtime_id: record.runtime_id.clone(),
                version: record.version.clone(),
                variant: record.variant.clone(),
                path: version_dir.path().to_string_lossy().into_owned(),
                size_bytes,
                is_default: default_runtime.is_some_and(|key| {
                    key.runtime_id == record.runtime_id
                        && key.version == record.version
                        && key.variant == record.variant
                }),
            });
        }
    }
    installed.sort_by(|left, right| {
        (&left.runtime_id, &left.version, &left.variant).cmp(&(
            &right.runtime_id,
            &right.version,
            &right.variant,
        ))
    });
    Ok(installed)
}

fn directory_size(path: &Path) -> Result<u64, String> {
    let entries = fs::read_dir(path)
        .map_err(|error| format!("could not list runtime install folder: {error}"))?;
    let mut total = 0_u64;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("could not read runtime install entry: {error}"))?;
        let metadata = entry
            .file_type()
            .map_err(|error| format!("could not inspect runtime install entry: {error}"))?;
        if metadata.is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            total = total.saturating_add(directory_size(&entry.path())?);
        } else if metadata.is_file() {
            total = total.saturating_add(
                entry
                    .metadata()
                    .map_err(|error| format!("could not inspect runtime file size: {error}"))?
                    .len(),
            );
        }
    }
    Ok(total)
}

fn is_safe_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn write_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("could not determine the {label} directory"))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create the {label} directory: {error}"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("could not create a temporary {label} file: {error}"))?;
    temporary
        .write_all(bytes)
        .map_err(|error| format!("could not write {label}: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("could not flush {label}: {error}"))?;
    temporary
        .persist(path)
        .map_err(|error| format!("could not save {label}: {}", error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install_record(runtime_dir: &Path) {
        install_record_for(runtime_dir, "llama.cpp", "b1234", "cpu");
    }

    fn install_record_for(runtime_dir: &Path, runtime_id: &str, version: &str, variant: &str) {
        fs::create_dir_all(runtime_dir).unwrap();
        let record = RuntimeInstallRecord {
            schema: 1,
            runtime_id: runtime_id.into(),
            version: version.into(),
            variant: variant.into(),
            server_exe: "llama-server.exe".into(),
        };
        fs::write(
            runtime_dir.join(INSTALL_RECORD_FILE),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn removal_only_deletes_a_runtime_inside_the_managed_root() {
        let data = tempfile::tempdir().unwrap();
        let install = data.path().join("runtimes/llama.cpp/b1234-cpu");
        install_record(&install);
        let outside = data.path().join("outside.txt");
        fs::write(&outside, b"keep").unwrap();
        set_default(data.path(), "llama.cpp", "b1234", "cpu").unwrap();

        remove(data.path(), "llama.cpp", "b1234", "cpu").unwrap();

        assert!(!install.exists());
        assert_eq!(fs::read(outside).unwrap(), b"keep");
        assert!(
            load_settings(data.path())
                .unwrap()
                .default_runtime
                .is_none()
        );
    }

    #[test]
    fn newly_installed_runtime_becomes_default_only_when_no_valid_default_exists() {
        let data = tempfile::tempdir().unwrap();
        let first = data.path().join("runtimes/llama.cpp/b1234-cpu");
        install_record_for(&first, "llama.cpp", "b1234", "cpu");
        let first_key = InstalledRuntimeKey {
            runtime_id: "llama.cpp".into(),
            version: "b1234".into(),
            variant: "cpu".into(),
        };

        set_default_after_install(data.path(), &first_key).unwrap();
        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(first_key.clone())
        );

        let second = data.path().join("runtimes/llama.cpp/b1235-cuda");
        install_record_for(&second, "llama.cpp", "b1235", "cuda");
        let second_key = InstalledRuntimeKey {
            runtime_id: "llama.cpp".into(),
            version: "b1235".into(),
            variant: "cuda".into(),
        };

        set_default_after_install(data.path(), &second_key).unwrap();
        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(first_key)
        );
    }

    #[test]
    fn updated_runtime_promotion_preserves_a_newer_user_default_choice() {
        let data = tempfile::tempdir().unwrap();
        let old_default = InstalledRuntimeKey {
            runtime_id: "llama.cpp".into(),
            version: "b12867".into(),
            variant: "cuda-12.4".into(),
        };
        let updated = InstalledRuntimeKey {
            runtime_id: "llama.cpp".into(),
            version: "b13050".into(),
            variant: "cuda-12.4".into(),
        };
        let user_default = InstalledRuntimeKey {
            runtime_id: "llama.cpp".into(),
            version: "b1234".into(),
            variant: "cpu".into(),
        };
        install_record_for(
            &data.path().join("runtimes/llama.cpp/b12867-cuda-12.4"),
            &old_default.runtime_id,
            &old_default.version,
            &old_default.variant,
        );
        install_record_for(
            &data.path().join("runtimes/llama.cpp/b13050-cuda-12.4"),
            &updated.runtime_id,
            &updated.version,
            &updated.variant,
        );
        install_record_for(
            &data.path().join("runtimes/llama.cpp/b1234-cpu"),
            &user_default.runtime_id,
            &user_default.version,
            &user_default.variant,
        );
        save_settings(
            data.path(),
            &RuntimeSettings {
                default_runtime: Some(old_default.clone()),
            },
        )
        .unwrap();

        assert!(promote_updated_default(data.path(), &old_default, &updated).unwrap());
        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(updated.clone())
        );

        set_default(
            data.path(),
            &user_default.runtime_id,
            &user_default.version,
            &user_default.variant,
        )
        .unwrap();
        assert!(!promote_updated_default(data.path(), &old_default, &updated).unwrap());
        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(user_default)
        );
    }

    #[test]
    fn newly_installed_runtime_replaces_a_stale_default() {
        let data = tempfile::tempdir().unwrap();
        let installed = data.path().join("runtimes/llama.cpp/b1234-cpu");
        install_record_for(&installed, "llama.cpp", "b1234", "cpu");
        fs::write(
            data.path().join(RUNTIME_SETTINGS_FILE),
            serde_json::to_vec(&RuntimeSettings {
                default_runtime: Some(InstalledRuntimeKey {
                    runtime_id: "llama.cpp".into(),
                    version: "b9999".into(),
                    variant: "cpu".into(),
                }),
            })
            .unwrap(),
        )
        .unwrap();
        let installed_key = InstalledRuntimeKey {
            runtime_id: "llama.cpp".into(),
            version: "b1234".into(),
            variant: "cpu".into(),
        };

        set_default_after_install(data.path(), &installed_key).unwrap();

        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(installed_key)
        );
    }

    #[test]
    fn removing_default_promotes_newest_runtime_with_the_same_variant() {
        let data = tempfile::tempdir().unwrap();
        let old_default = data.path().join("runtimes/llama.cpp/b9000-cuda");
        let newest_same_variant = data.path().join("runtimes/llama.cpp/b12000-cuda");
        let newest_overall = data.path().join("runtimes/llama.cpp/b13000-cpu");
        install_record_for(&old_default, "llama.cpp", "b9000", "cuda");
        install_record_for(&newest_same_variant, "llama.cpp", "b12000", "cuda");
        install_record_for(&newest_overall, "llama.cpp", "b13000", "cpu");
        set_default(data.path(), "llama.cpp", "b9000", "cuda").unwrap();

        remove(data.path(), "llama.cpp", "b9000", "cuda").unwrap();

        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(InstalledRuntimeKey {
                runtime_id: "llama.cpp".into(),
                version: "b12000".into(),
                variant: "cuda".into(),
            })
        );
    }

    #[test]
    fn removing_default_falls_back_to_newest_runtime_when_variant_is_unavailable() {
        let data = tempfile::tempdir().unwrap();
        let old_default = data.path().join("runtimes/llama.cpp/b9000-vulkan");
        let older = data.path().join("runtimes/llama.cpp/b12000-cuda");
        let newest = data.path().join("runtimes/llama.cpp/b13000-cpu");
        install_record_for(&old_default, "llama.cpp", "b9000", "vulkan");
        install_record_for(&older, "llama.cpp", "b12000", "cuda");
        install_record_for(&newest, "llama.cpp", "b13000", "cpu");
        set_default(data.path(), "llama.cpp", "b9000", "vulkan").unwrap();

        remove(data.path(), "llama.cpp", "b9000", "vulkan").unwrap();

        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(InstalledRuntimeKey {
                runtime_id: "llama.cpp".into(),
                version: "b13000".into(),
                variant: "cpu".into(),
            })
        );
    }

    #[test]
    fn stale_default_heals_to_the_newest_matching_variant_on_read() {
        let data = tempfile::tempdir().unwrap();
        let older = data.path().join("runtimes/llama.cpp/b9999-cpu");
        let newest = data.path().join("runtimes/llama.cpp/b13050-cpu");
        let other_variant = data.path().join("runtimes/llama.cpp/b14000-cuda");
        install_record_for(&older, "llama.cpp", "b9999", "cpu");
        install_record_for(&newest, "llama.cpp", "b13050", "cpu");
        install_record_for(&other_variant, "llama.cpp", "b14000", "cuda");
        fs::write(
            data.path().join(RUNTIME_SETTINGS_FILE),
            serde_json::to_vec(&RuntimeSettings {
                default_runtime: Some(InstalledRuntimeKey {
                    runtime_id: "llama.cpp".into(),
                    version: "b15000".into(),
                    variant: "cpu".into(),
                }),
            })
            .unwrap(),
        )
        .unwrap();

        assert_eq!(
            load_settings(data.path()).unwrap().default_runtime,
            Some(InstalledRuntimeKey {
                runtime_id: "llama.cpp".into(),
                version: "b13050".into(),
                variant: "cpu".into(),
            })
        );
    }

    #[test]
    fn startup_migration_selects_the_only_installed_runtime_idempotently() {
        let data = tempfile::tempdir().unwrap();
        let only = data.path().join("runtimes/llama.cpp/b1234-cpu");
        install_record_for(&only, "llama.cpp", "b1234", "cpu");

        let first = load_settings(data.path()).unwrap();
        let saved = fs::read(data.path().join(RUNTIME_SETTINGS_FILE)).unwrap();
        let second = load_settings(data.path()).unwrap();
        let saved_again = fs::read(data.path().join(RUNTIME_SETTINGS_FILE)).unwrap();

        assert_eq!(first.default_runtime, second.default_runtime);
        assert_eq!(saved, saved_again);
        assert_eq!(
            second.default_runtime,
            Some(InstalledRuntimeKey {
                runtime_id: "llama.cpp".into(),
                version: "b1234".into(),
                variant: "cpu".into(),
            })
        );
    }

    #[test]
    fn removal_keeps_the_install_when_settings_cannot_be_read() {
        let data = tempfile::tempdir().unwrap();
        let install = data.path().join("runtimes/llama.cpp/b1234-cpu");
        install_record(&install);
        fs::write(data.path().join(RUNTIME_SETTINGS_FILE), b"{invalid").unwrap();

        assert!(remove(data.path(), "llama.cpp", "b1234", "cpu").is_err());
        assert!(install.is_dir());
    }

    #[test]
    fn removal_rejects_traversal_components() {
        let data = tempfile::tempdir().unwrap();
        let outside = data.path().join("outside");
        fs::create_dir(&outside).unwrap();

        let error = remove(data.path(), "..", "b1234", "cpu").unwrap_err();

        assert!(error.contains("invalid"));
        assert!(outside.exists());
    }

    #[test]
    fn startup_cleanup_removes_only_stale_temporary_runtime_directories() {
        let data = tempfile::tempdir().unwrap();
        let runtime_dir = data.path().join("runtimes/llama.cpp");
        let temporary = runtime_dir.join("b1234-cpu.tmp");
        let installed = runtime_dir.join("b1234-cpu");
        fs::create_dir_all(&temporary).unwrap();
        fs::create_dir_all(&installed).unwrap();

        cleanup_stale_tmp(data.path()).unwrap();

        assert!(!temporary.exists());
        assert!(installed.exists());
    }

    #[test]
    fn startup_cleanup_keeps_a_temporary_directory_owned_by_an_active_install() {
        let data = tempfile::tempdir().unwrap();
        let runtime_dir = data.path().join("runtimes/llama.cpp");
        let temporary = runtime_dir.join("b1234-cpu.tmp");
        fs::create_dir_all(&temporary).unwrap();
        let lock = open_install_lock(&runtime_dir.join("b1234-cpu.install.lock")).unwrap();

        cleanup_stale_tmp(data.path()).unwrap();

        assert!(temporary.exists());
        drop(lock);
        cleanup_stale_tmp(data.path()).unwrap();
        assert!(!temporary.exists());
    }

    #[test]
    fn startup_cleanup_errors_do_not_block_app_setup() {
        let data = tempfile::tempdir().unwrap();
        let runtime_root = data.path().join("runtimes");
        fs::write(&runtime_root, b"not a directory").unwrap();

        cleanup_stale_tmp_best_effort(data.path());

        assert!(runtime_root.is_file());
    }

    #[test]
    fn server_executable_must_exist_inside_the_install_folder() {
        let directory = tempfile::tempdir().unwrap();
        let error = safe_runtime_file(directory.path(), "llama-server.exe").unwrap_err();

        assert!(error.contains("missing"));
    }

    #[test]
    fn bundled_runtime_manifest_is_valid_and_has_llama_cpp() {
        let bundled = include_str!("../../../../catalog/runtimes.v1.json");

        let manifest = parse_manifest(bundled.as_bytes()).unwrap();

        let llama = manifest
            .runtimes
            .iter()
            .find(|runtime| runtime.id == "llama.cpp")
            .expect("bundled manifest contains llama.cpp");
        assert!(!llama.variants.is_empty());
    }

    #[test]
    fn installed_inventory_skips_damaged_and_misnamed_entries() {
        let data = tempfile::tempdir().unwrap();
        let runtime_dir = data.path().join("runtimes/llama.cpp");
        let healthy = runtime_dir.join("b1234-cpu");
        install_record(&healthy);
        let damaged = runtime_dir.join("b2222-cpu");
        fs::create_dir_all(&damaged).unwrap();
        fs::write(damaged.join(INSTALL_RECORD_FILE), b"{invalid").unwrap();
        let renamed = runtime_dir.join("backup");
        install_record(&renamed);
        let staging = runtime_dir.join("b1234-cpu.tmp");
        install_record(&staging);

        let installed = installed_runtimes(data.path(), None).unwrap();

        assert_eq!(installed.len(), 1);
        assert_eq!(
            installed[0].path,
            healthy
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .to_string()
        );
    }

    #[test]
    fn runtime_manifest_update_status_distinguishes_new_same_and_old() {
        let current = RuntimeManifest {
            schema: 1,
            generated_at: "2026-11-01T00:00:00Z".into(),
            runtimes: Vec::new(),
        };
        let mut candidate = current.clone();
        assert_eq!(
            manifest_update_status(&candidate, &current).unwrap(),
            RuntimeUpdateStatus::Unchanged
        );
        candidate.generated_at = "2026-11-02T00:00:00Z".into();
        assert_eq!(
            manifest_update_status(&candidate, &current).unwrap(),
            RuntimeUpdateStatus::Updated
        );
        candidate.generated_at = "2026-10-31T23:59:59Z".into();
        assert!(manifest_update_status(&candidate, &current).is_err());
    }

    #[tokio::test]
    async fn archive_cleanup_errors_are_reported_as_warnings() {
        let directory = tempfile::tempdir().unwrap();

        let warning = remove_archives(&[directory.path().to_path_buf()]).await;

        assert!(
            warning
                .unwrap()
                .starts_with("Runtime installed, but could not remove download archive(s):")
        );
    }

    #[test]
    fn broken_runtime_manifest_cache_is_removed_without_leaving_install_files() {
        let data = tempfile::tempdir().unwrap();
        let cache = data.path().join(RUNTIME_CACHE_FILE);
        let broken = SignedRuntimeCache {
            manifest_json: b"{ invalid manifest".to_vec(),
            signature: "invalid signature".into(),
        };
        fs::write(&cache, serde_json::to_vec(&broken).unwrap()).unwrap();
        let bundled = include_str!("../../../../catalog/runtimes.v1.json");

        let loaded = load_manifest(data.path(), bundled).unwrap();

        assert_eq!(loaded.manifest.runtimes[0].id, "llama.cpp");
        assert!(loaded.warning.is_some());
        assert!(!cache.exists());
        assert!(!data.path().join("runtimes").exists());
    }
}
