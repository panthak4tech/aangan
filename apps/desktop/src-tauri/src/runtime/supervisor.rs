use crate::{
    catalog,
    runtime::{self, InstalledRuntime},
    storage,
};
#[cfg(windows)]
use aangan_runtime::supervise::job::KillOnCloseJob;
use aangan_runtime::supervise::{
    ApiKeyMode, LaunchParams, api_key_mode, build_args, loopback_status, random_key, redact,
    remove_blocked_env,
};
use fitcalc::{Placement, Tunables, recommend};
use hwprobe::{ProbeOptions, probe};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};

const LOG_LIMIT: usize = 5_000;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(180);
const KEY_ENV_NAMES: [&str; 2] = ["LLAMA_API_KEY", "LLAMA_ARG_API_KEY"];

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum RuntimeState {
    Stopped,
    Starting,
    Ready,
    Stopping,
    Failed {
        #[serde(rename = "exitCode")]
        exit_code: Option<i32>,
        #[serde(rename = "lastLines")]
        last_lines: Vec<String>,
    },
}

fn start_is_blocked(state: &RuntimeState) -> bool {
    matches!(
        state,
        RuntimeState::Starting | RuntimeState::Ready | RuntimeState::Stopping
    )
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub state: RuntimeState,
    pub port: Option<u16>,
    pub api_key_visible: bool,
    pub model_id: Option<String>,
    pub session_id: Option<u64>,
    pub ctx: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEndpoint {
    pub base_url: String,
    pub key: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLogEntry {
    pub sequence: u64,
    pub line: String,
}

struct RunningProcess {
    session_id: u64,
    child: Child,
    key: String,
    cancel_monitor: Arc<AtomicBool>,
    #[cfg(windows)]
    _job: KillOnCloseJob,
}

struct SupervisorState {
    state: RuntimeState,
    session_id: Option<u64>,
    model_id: Option<String>,
    ctx: Option<u32>,
}

#[derive(Default)]
struct LogBuffer {
    next_sequence: u64,
    entries: VecDeque<RuntimeLogEntry>,
}

impl SupervisorState {
    fn new() -> Self {
        Self {
            state: RuntimeState::Stopped,
            session_id: None,
            model_id: None,
            ctx: None,
        }
    }

    fn start_session(&mut self, session_id: u64, model_id: String, ctx: u32) {
        self.state = RuntimeState::Starting;
        self.session_id = Some(session_id);
        self.model_id = Some(model_id);
        self.ctx = Some(ctx);
    }

    fn set_unowned(&mut self, state: RuntimeState) {
        self.state = state;
        self.session_id = None;
        self.model_id = None;
        self.ctx = None;
    }

    fn update_session(&mut self, session_id: u64, state: RuntimeState, finished: bool) -> bool {
        if self.session_id != Some(session_id) {
            return false;
        }
        self.state = state;
        if finished {
            self.session_id = None;
            self.model_id = None;
            self.ctx = None;
        }
        true
    }
}

pub struct RuntimeSupervisor {
    inner: Arc<SupervisorInner>,
}

struct SupervisorInner {
    state: Mutex<SupervisorState>,
    lifecycle: Mutex<()>,
    next_session_id: AtomicU64,
    running: Mutex<Option<RunningProcess>>,
    logs: Mutex<LogBuffer>,
    port: Mutex<Option<u16>>,
    data_dir: PathBuf,
    app: AppHandle,
}

impl RuntimeSupervisor {
    pub fn new(app: AppHandle, data_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(SupervisorInner {
                state: Mutex::new(SupervisorState::new()),
                lifecycle: Mutex::new(()),
                next_session_id: AtomicU64::new(1),
                running: Mutex::new(None),
                logs: Mutex::new(LogBuffer {
                    entries: VecDeque::with_capacity(LOG_LIMIT),
                    ..LogBuffer::default()
                }),
                port: Mutex::new(None),
                data_dir,
                app,
            }),
        }
    }

    pub fn state(&self) -> RuntimeStatus {
        let (state, model_id, session_id, ctx) = self
            .inner
            .state
            .lock()
            .map(|guard| {
                (
                    guard.state.clone(),
                    guard.model_id.clone(),
                    guard.session_id,
                    guard.ctx,
                )
            })
            .unwrap_or((
                RuntimeState::Failed {
                    exit_code: None,
                    last_lines: vec!["Supervisor state is unavailable.".into()],
                },
                None,
                None,
                None,
            ));
        let port = self.inner.port.lock().ok().and_then(|guard| *guard);
        let api_key_visible = matches!(state, RuntimeState::Ready);
        RuntimeStatus {
            state,
            port,
            api_key_visible,
            model_id,
            session_id,
            ctx,
        }
    }

    pub fn logs(&self) -> Vec<RuntimeLogEntry> {
        self.inner
            .logs
            .lock()
            .map(|guard| guard.entries.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear_logs(&self) {
        if let Ok(mut logs) = self.inner.logs.lock() {
            logs.entries.clear();
        }
    }

    pub fn endpoint(&self) -> Option<RuntimeEndpoint> {
        let running = self.inner.running.lock().ok()?;
        let process = running.as_ref()?;
        let port = self.inner.port.lock().ok().and_then(|guard| *guard)?;
        let state = self.inner.state.lock().ok()?;
        endpoint_for_session(&state, process.session_id, &process.key, Some(port))
    }

    pub fn start(&self, model_id: &str, ctx: u32) -> Result<RuntimeStatus, String> {
        let _lifecycle = self
            .inner
            .lifecycle
            .lock()
            .map_err(|_| "Supervisor lifecycle state is unavailable.")?;
        if start_is_blocked(&self.state().state) {
            return Err("A runtime is already starting, running, or stopping.".into());
        }
        if self
            .inner
            .running
            .lock()
            .map_err(|_| "Supervisor process state is unavailable.")?
            .is_some()
        {
            return Err(
                "A previous runtime process must be stopped before starting another.".into(),
            );
        }
        let settings = runtime::load_settings(&self.inner.data_dir)?;
        let key = settings.default_runtime.ok_or_else(|| {
            "No default runtime is installed. Install one in Runtimes.".to_string()
        })?;
        let installed = runtime::installed_runtimes(&self.inner.data_dir, None)?
            .into_iter()
            .find(|runtime| {
                runtime.runtime_id == key.runtime_id
                    && runtime.version == key.version
                    && runtime.variant == key.variant
            })
            .ok_or_else(|| "The default runtime is not installed.".to_string())?;
        let model = find_downloaded_model(&self.inner.data_dir, model_id)?;
        let exe = find_server_exe(&installed, &self.inner.data_dir)?;
        let gpu_layers = gpu_layers_for_model(&self.inner.data_dir, model_id, ctx)?;
        let port = aangan_runtime::supervise::free_loopback_port()
            .map_err(|error| format!("could not reserve a loopback port: {error}"))?;
        let api_key =
            random_key().map_err(|error| format!("could not generate runtime API key: {error}"))?;
        let params = LaunchParams {
            exe: exe.clone(),
            model,
            port,
            ctx: ctx.max(1),
            gpu_layers,
            threads: None,
        };
        let key_mode = api_key_mode(&exe)
            .map_err(|error| format!("could not check llama-server API-key support: {error}"))?;
        let mut command = Command::new(&exe);
        for arg in build_args(&params) {
            command.arg(arg);
        }
        if key_mode == ApiKeyMode::Argument {
            command.arg("--api-key").arg(&api_key);
        }
        command
            .current_dir(&installed.path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        remove_blocked_env(&mut command);
        if key_mode == ApiKeyMode::Environment {
            for name in KEY_ENV_NAMES {
                command.env(name, &api_key);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("could not start llama-server: {error}"))?;
        let session_id = self.inner.next_session_id.fetch_add(1, Ordering::Relaxed);
        let cancel_monitor = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        let job = match KillOnCloseJob::new() {
            Ok(job) => job,
            Err(error) => {
                return Err(abort_spawned_child(
                    &mut child,
                    "could not create process kill switch",
                    error,
                ));
            }
        };
        #[cfg(windows)]
        if let Err(error) = job.assign(&child) {
            return Err(abort_spawned_child(
                &mut child,
                "could not assign llama-server to kill switch",
                error,
            ));
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let process = RunningProcess {
            session_id,
            cancel_monitor: Arc::clone(&cancel_monitor),
            child,
            key: api_key.clone(),
            #[cfg(windows)]
            _job: job,
        };
        let mut running = match self.inner.running.lock() {
            Ok(running) => running,
            Err(_) => {
                let mut process = process;
                let cleanup = terminate_child_and_reap(&mut process.child);
                return Err(format_cleanup_error(
                    "Supervisor process state is unavailable.",
                    cleanup,
                ));
            }
        };
        if running.is_some() {
            let mut process = process;
            let cleanup = terminate_child_and_reap(&mut process.child);
            return Err(format_cleanup_error(
                "A previous runtime process must be stopped before starting another.",
                cleanup,
            ));
        }
        let mut port_guard = match self.inner.port.lock() {
            Ok(port_guard) => port_guard,
            Err(_) => {
                let mut process = process;
                let cleanup = terminate_child_and_reap(&mut process.child);
                return Err(format_cleanup_error(
                    "Supervisor port state is unavailable.",
                    cleanup,
                ));
            }
        };
        *port_guard = Some(port);
        drop(port_guard);
        *running = Some(process);
        if !push_starting_state(&self.inner, session_id, model_id.to_string(), ctx) {
            if let Some(mut process) = running.take() {
                process.cancel_monitor.store(true, Ordering::Release);
                let _ = terminate_child_and_reap(&mut process.child);
            }
            if let Ok(mut port_guard) = self.inner.port.lock() {
                *port_guard = None;
            }
            return Err("Supervisor state is unavailable.".into());
        }
        drop(running);
        spawn_log_reader(&self.inner, stdout, api_key.clone());
        spawn_log_reader(&self.inner, stderr, api_key);
        spawn_monitor(Arc::clone(&self.inner), session_id, cancel_monitor, port);
        Ok(self.state())
    }

    pub fn stop(&self, expected_session_id: Option<u64>) -> Result<RuntimeStatus, String> {
        let lifecycle = self
            .inner
            .lifecycle
            .lock()
            .map_err(|_| "Supervisor lifecycle state is unavailable.")?;
        let mut running = self
            .inner
            .running
            .lock()
            .map_err(|_| "Supervisor process state is unavailable.")?;
        let Some(process) = running.as_mut() else {
            if expected_session_id.is_some() {
                return Err("The runtime session is no longer active.".into());
            }
            drop(lifecycle);
            if let Ok(mut port) = self.inner.port.lock() {
                *port = None;
            }
            push_state(&self.inner, RuntimeState::Stopped);
            return Ok(self.state());
        };
        if !stop_session_matches(expected_session_id, process.session_id) {
            return Err("The runtime session changed before it could be stopped.".into());
        }
        process.cancel_monitor.store(true, Ordering::Release);
        if !push_state_for_session(
            &self.inner,
            process.session_id,
            RuntimeState::Stopping,
            false,
        ) {
            return Err("The runtime session changed before it could be stopped.".into());
        }
        drop(lifecycle);

        if let Err(error) = stop_child(&mut process.child, Duration::from_secs(5)) {
            return Err(format!("Could not confirm llama-server stopped: {error}"));
        }

        running.take();
        drop(running);
        if let Ok(mut port) = self.inner.port.lock() {
            *port = None;
        }
        push_state(&self.inner, RuntimeState::Stopped);
        Ok(self.state())
    }

    pub fn copy_diagnostics(&self) -> String {
        let status = self.state();
        let logs = self.logs();
        let last = logs
            .iter()
            .rev()
            .take(200)
            .rev()
            .map(|entry| entry.line.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let state = serde_json::to_string(&status.state).unwrap_or_else(|_| "unknown".into());
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        let gpu = probe(&ProbeOptions {
            measure_bandwidth: false,
        })
        .ok()
        .and_then(|profile| profile.gpus.into_iter().next())
        .map(|gpu| gpu.name)
        .unwrap_or_else(|| "No GPU detected".into());
        let endpoint_key = self
            .endpoint()
            .map(|endpoint| endpoint.key)
            .unwrap_or_default();
        let last = redact(&last, &endpoint_key);
        format!(
            "Aangan runtime diagnostics\nState: {state}\nOS: {os} {arch}\nGPU: {gpu}\n\nLast 200 log lines:\n{last}"
        )
        .replace(&self.inner.data_dir.to_string_lossy().into_owned(), "<Aangan data folder>")
    }
}

fn stop_session_matches(expected_session_id: Option<u64>, current_session_id: u64) -> bool {
    expected_session_id.is_none_or(|expected| expected == current_session_id)
}

fn push_state(inner: &SupervisorInner, state: RuntimeState) {
    let Ok(mut guard) = inner.state.lock() else {
        return;
    };
    guard.set_unowned(state.clone());
    drop(guard);
    emit_state(inner, state);
}

fn push_starting_state(
    inner: &SupervisorInner,
    session_id: u64,
    model_id: String,
    ctx: u32,
) -> bool {
    let Ok(mut guard) = inner.state.lock() else {
        return false;
    };
    guard.start_session(session_id, model_id, ctx);
    drop(guard);
    emit_state(inner, RuntimeState::Starting);
    true
}

fn push_state_for_session(
    inner: &SupervisorInner,
    session_id: u64,
    state: RuntimeState,
    finished: bool,
) -> bool {
    let Ok(mut guard) = inner.state.lock() else {
        return false;
    };
    if !guard.update_session(session_id, state.clone(), finished) {
        return false;
    }
    drop(guard);
    emit_state(inner, state);
    true
}

fn endpoint_for_session(
    state: &SupervisorState,
    session_id: u64,
    key: &str,
    port: Option<u16>,
) -> Option<RuntimeEndpoint> {
    if state.session_id != Some(session_id) || !matches!(state.state, RuntimeState::Ready) {
        return None;
    }
    let port = port?;
    Some(RuntimeEndpoint {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        key: key.to_string(),
    })
}

fn stop_child(child: &mut Child, timeout: Duration) -> std::io::Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    child.kill()?;
    wait_for_child_exit(
        timeout,
        || child.try_wait().map(|status| status.is_some()),
        thread::sleep,
    )
}

fn wait_for_child_exit(
    timeout: Duration,
    mut try_wait: impl FnMut() -> std::io::Result<bool>,
    mut sleep: impl FnMut(Duration),
) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if try_wait()? {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for llama-server to exit",
            ));
        }
        sleep(Duration::from_millis(50).min(remaining));
    }
}

fn emit_state(inner: &SupervisorInner, state: RuntimeState) {
    let (model_id, session_id, ctx) = inner
        .state
        .lock()
        .map(|guard| (guard.model_id.clone(), guard.session_id, guard.ctx))
        .unwrap_or((None, None, None));
    let status = RuntimeStatus {
        api_key_visible: matches!(state, RuntimeState::Ready),
        model_id,
        session_id,
        ctx,
        state,
        port: inner.port.lock().ok().and_then(|guard| *guard),
    };
    let _ = inner.app.emit("runtime://state", status);
}

fn terminate_child_and_reap(child: &mut Child) -> Result<(), std::io::Error> {
    let kill_result = child.kill();
    match child.wait() {
        Ok(_) => Ok(()),
        Err(wait_error) => match kill_result {
            Ok(()) => Err(wait_error),
            Err(kill_error) => Err(std::io::Error::other(format!(
                "kill failed: {kill_error}; wait failed: {wait_error}"
            ))),
        },
    }
}

fn format_cleanup_error(context: &str, cleanup: Result<(), std::io::Error>) -> String {
    match cleanup {
        Ok(()) => context.to_string(),
        Err(error) => format!("{context} Child cleanup failed: {error}"),
    }
}

#[cfg(windows)]
fn abort_spawned_child(child: &mut Child, context: &str, error: std::io::Error) -> String {
    match terminate_child_and_reap(child) {
        Ok(()) => format!("{context}: {error}"),
        Err(cleanup_error) => {
            format!("{context}: {error}; could not terminate/reap child: {cleanup_error}")
        }
    }
}

fn push_log(inner: &SupervisorInner, line: &str) {
    let entry = inner
        .logs
        .lock()
        .ok()
        .map(|mut logs| append_log_line(&mut logs, line));
    if let Some(entry) = entry {
        let _ = inner.app.emit("runtime://log", entry);
    }
}

fn append_log_line(logs: &mut LogBuffer, line: &str) -> RuntimeLogEntry {
    let entry = RuntimeLogEntry {
        sequence: logs.next_sequence,
        line: line.to_string(),
    };
    logs.next_sequence = logs.next_sequence.saturating_add(1);
    if logs.entries.len() == LOG_LIMIT {
        logs.entries.pop_front();
    }
    logs.entries.push_back(entry.clone());
    entry
}

fn spawn_log_reader(
    inner: &Arc<SupervisorInner>,
    pipe: Option<impl std::io::Read + Send + 'static>,
    secret: String,
) {
    let Some(pipe) = pipe else {
        return;
    };
    let inner = Arc::clone(inner);
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    let safe = redact(trimmed, &secret);
                    push_log(&inner, &safe);
                }
                Err(_) => break,
            }
        }
    });
}

fn spawn_monitor(
    inner: Arc<SupervisorInner>,
    session_id: u64,
    cancel_monitor: Arc<AtomicBool>,
    port: u16,
) {
    thread::spawn(move || {
        let deadline = Instant::now() + HEALTH_TIMEOUT;
        let mut ready = false;
        loop {
            if cancel_monitor.load(Ordering::Acquire) {
                return;
            }
            thread::sleep(Duration::from_millis(500));
            if cancel_monitor.load(Ordering::Acquire) {
                return;
            }

            let mut running = match inner.running.lock() {
                Ok(running) => running,
                Err(_) => return,
            };
            let process_status = {
                let Some(process) = running.as_mut() else {
                    return;
                };
                if process.session_id != session_id
                    || process.cancel_monitor.load(Ordering::Acquire)
                {
                    return;
                }
                process.child.try_wait()
            };
            match process_status {
                Ok(Some(status)) => {
                    let process = running.take();
                    let logs = recent_logs(&inner);
                    if let Ok(mut current_port) = inner.port.lock() {
                        *current_port = None;
                    }
                    push_state_for_session(
                        &inner,
                        session_id,
                        RuntimeState::Failed {
                            exit_code: status.code(),
                            last_lines: logs,
                        },
                        true,
                    );
                    drop(process);
                    return;
                }
                Err(error) => {
                    let Some(mut process) = running.take() else {
                        return;
                    };
                    process.cancel_monitor.store(true, Ordering::Release);
                    push_log(
                        &inner,
                        &format!("Could not monitor llama-server process: {error}"),
                    );
                    if let Err(cleanup_error) = terminate_child_and_reap(&mut process.child) {
                        push_log(
                            &inner,
                            &format!("Could not terminate llama-server process: {cleanup_error}"),
                        );
                    }
                    let logs = recent_logs(&inner);
                    if let Ok(mut current_port) = inner.port.lock() {
                        *current_port = None;
                    }
                    push_state_for_session(
                        &inner,
                        session_id,
                        RuntimeState::Failed {
                            exit_code: None,
                            last_lines: logs,
                        },
                        true,
                    );
                    drop(process);
                    return;
                }
                Ok(None) => {}
            }

            drop(running);
            if !ready {
                if matches!(
                    loopback_status(port, "/health", Duration::from_millis(800)),
                    Ok(200)
                ) {
                    let running = match inner.running.lock() {
                        Ok(running) => running,
                        Err(_) => return,
                    };
                    let Some(process) = running.as_ref() else {
                        return;
                    };
                    if process.session_id != session_id
                        || process.cancel_monitor.load(Ordering::Acquire)
                        || cancel_monitor.load(Ordering::Acquire)
                        || !push_state_for_session(&inner, session_id, RuntimeState::Ready, false)
                    {
                        return;
                    }
                    ready = true;
                }

                if !ready && Instant::now() >= deadline {
                    let mut running = match inner.running.lock() {
                        Ok(running) => running,
                        Err(_) => return,
                    };
                    let Some(process) = running.as_ref() else {
                        return;
                    };
                    if process.session_id != session_id
                        || process.cancel_monitor.load(Ordering::Acquire)
                        || cancel_monitor.load(Ordering::Acquire)
                    {
                        return;
                    }
                    let Some(mut process) = running.take() else {
                        return;
                    };
                    process.cancel_monitor.store(true, Ordering::Release);
                    if let Err(error) = terminate_child_and_reap(&mut process.child) {
                        push_log(
                            &inner,
                            &format!("Could not terminate llama-server: {error}"),
                        );
                    }
                    let logs = recent_logs(&inner);
                    if let Ok(mut current_port) = inner.port.lock() {
                        *current_port = None;
                    }
                    push_state_for_session(
                        &inner,
                        session_id,
                        RuntimeState::Failed {
                            exit_code: None,
                            last_lines: logs,
                        },
                        true,
                    );
                    drop(process);
                    return;
                }
            }
        }
    });
}

fn recent_logs(inner: &SupervisorInner) -> Vec<String> {
    inner
        .logs
        .lock()
        .map(|guard| {
            guard
                .entries
                .iter()
                .rev()
                .take(20)
                .rev()
                .map(|entry| entry.line.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn find_downloaded_model(data_dir: &Path, model_id: &str) -> Result<PathBuf, String> {
    let loaded = catalog::load_catalog(data_dir, crate::BUNDLED_CATALOG)?;
    let download = catalog::model_download_info(&loaded.catalog, model_id)
        .ok_or_else(|| "The selected model is not in the catalog.".to_string())?;
    storage::model_files(data_dir, &loaded.catalog)?
        .model_files
        .into_iter()
        .find(|file| {
            file.model_id.as_deref() == Some(model_id) && file.size_bytes == download.size_bytes
        })
        .map(|file| PathBuf::from(file.path))
        .ok_or_else(|| "The selected model is not downloaded.".into())
}

fn find_server_exe(installed: &InstalledRuntime, data_dir: &Path) -> Result<PathBuf, String> {
    let root = fs::canonicalize(data_dir)
        .map_err(|error| format!("could not resolve Aangan data folder: {error}"))?;
    let runtime_dir = fs::canonicalize(&installed.path)
        .map_err(|error| format!("could not resolve installed runtime: {error}"))?;
    if !runtime_dir.starts_with(root.join("runtimes")) {
        return Err("Installed runtime resolves outside the runtimes folder.".into());
    }
    let record_path = runtime_dir.join("aangan-runtime.json");
    let record_bytes = fs::read(&record_path)
        .map_err(|error| format!("could not read runtime install record: {error}"))?;
    let record: serde_json::Value = serde_json::from_slice(&record_bytes)
        .map_err(|error| format!("invalid install record: {error}"))?;
    let server_exe = record
        .get("serverExe")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "Runtime install record has no server executable.".to_string())?;
    if server_exe.contains(['/', '\\']) || server_exe.contains("..") {
        return Err("Runtime server executable path is invalid.".into());
    }
    let exe = runtime_dir.join(server_exe);
    if !exe.is_file() {
        return Err("The installed llama-server executable is missing.".into());
    }
    Ok(exe)
}

fn gpu_layers_for_model(data_dir: &Path, model_id: &str, ctx: u32) -> Result<i32, String> {
    let profile = probe(&ProbeOptions {
        measure_bandwidth: false,
    })
    .map_err(|error| format!("could not probe hardware: {error}"))?;
    let loaded = catalog::load_catalog(data_dir, crate::BUNDLED_CATALOG)?;
    let recommendations = recommend(
        &profile,
        &catalog::model_specs(&loaded.catalog),
        ctx,
        &Tunables::default(),
    );
    let full_gpu = recommendations
        .iter()
        .find(|recommendation| recommendation.model.id == model_id)
        .is_some_and(|recommendation| {
            matches!(recommendation.estimate.placement, Placement::FullGpu)
        });
    Ok(if full_gpu { 999 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_is_blocked_until_the_previous_runtime_is_stopped() {
        assert!(start_is_blocked(&RuntimeState::Starting));
        assert!(start_is_blocked(&RuntimeState::Ready));
        assert!(start_is_blocked(&RuntimeState::Stopping));
        assert!(!start_is_blocked(&RuntimeState::Stopped));
        assert!(!start_is_blocked(&RuntimeState::Failed {
            exit_code: Some(1),
            last_lines: vec![],
        }));
    }

    #[test]
    fn endpoint_requires_ready_state_for_the_same_session() {
        let mut state = SupervisorState::new();
        state.start_session(1, "model-a".into(), 4096);
        assert!(endpoint_for_session(&state, 1, "key", Some(4242)).is_none());

        state.update_session(1, RuntimeState::Ready, false);
        assert!(endpoint_for_session(&state, 2, "key", Some(4242)).is_none());
        assert!(endpoint_for_session(&state, 1, "key", None).is_none());
        let endpoint = endpoint_for_session(&state, 1, "key", Some(4242))
            .expect("ready session has an endpoint");
        assert_eq!(endpoint.base_url, "http://127.0.0.1:4242/v1");
        assert_eq!(endpoint.key, "key");
    }

    #[test]
    fn active_model_tracks_runtime_session_and_clears_when_finished() {
        let mut state = SupervisorState::new();
        state.start_session(1, "model-a".into(), 4096);
        assert_eq!(state.model_id.as_deref(), Some("model-a"));

        assert!(state.update_session(1, RuntimeState::Stopping, false));
        assert_eq!(state.model_id.as_deref(), Some("model-a"));
        assert_eq!(state.session_id, Some(1));

        assert!(state.update_session(1, RuntimeState::Ready, false));
        assert_eq!(state.model_id.as_deref(), Some("model-a"));

        assert!(state.update_session(1, RuntimeState::Stopped, true));
        assert_eq!(state.model_id, None);
    }

    #[test]
    fn model_scoped_stop_rejects_a_replaced_session() {
        assert!(stop_session_matches(Some(2), 2));
        assert!(!stop_session_matches(Some(1), 2));
        assert!(stop_session_matches(None, 2));
    }

    #[test]
    fn stop_wait_is_bounded() {
        let timeout = wait_for_child_exit(Duration::from_millis(10), || Ok(false), |_| {})
            .expect_err("a process that never exits must time out");
        assert_eq!(timeout.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn ring_buffer_never_exceeds_5000_lines() {
        let mut logs = LogBuffer::default();
        for index in 0..LOG_LIMIT + 25 {
            append_log_line(&mut logs, &format!("line-{index}"));
        }
        assert_eq!(logs.entries.len(), LOG_LIMIT);
        assert_eq!(
            logs.entries.front().map(|entry| entry.line.as_str()),
            Some("line-25")
        );
        assert_eq!(
            logs.entries.back().map(|entry| entry.line.as_str()),
            Some(format!("line-{}", LOG_LIMIT + 24).as_str())
        );
    }

    #[test]
    fn log_sequences_are_unique_and_continue_after_clear() {
        let mut logs = LogBuffer::default();
        let first = append_log_line(&mut logs, "same");
        let second = append_log_line(&mut logs, "same");
        logs.entries.clear();
        let third = append_log_line(&mut logs, "after clear");

        assert!(first.sequence < second.sequence);
        assert!(second.sequence < third.sequence);
    }

    #[test]
    fn failed_state_serializes_camel_case_fields() {
        let state = RuntimeState::Failed {
            exit_code: Some(23),
            last_lines: vec!["server exited".into()],
        };

        assert_eq!(
            serde_json::to_value(state).expect("serialize failed state"),
            serde_json::json!({
                "kind": "failed",
                "exitCode": 23,
                "lastLines": ["server exited"]
            })
        );
    }

    #[test]
    fn stale_session_cannot_change_replacement_state() {
        let mut state = SupervisorState::new();
        state.start_session(1, "model-a".into(), 4096);
        state.set_unowned(RuntimeState::Stopped);
        state.start_session(2, "model-b".into(), 4096);

        assert!(!state.update_session(
            1,
            RuntimeState::Failed {
                exit_code: Some(1),
                last_lines: vec![],
            },
            true,
        ));
        assert!(matches!(state.state, RuntimeState::Starting));
        assert_eq!(state.session_id, Some(2));
    }

    #[cfg(windows)]
    #[test]
    fn failed_job_setup_terminates_and_reaps_spawned_child() {
        let mut child = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep -Seconds 30",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn test process");

        let message = abort_spawned_child(
            &mut child,
            "could not assign llama-server to kill switch",
            std::io::Error::other("test failure"),
        );

        assert!(message.contains("could not assign llama-server to kill switch"));
        assert!(child.try_wait().expect("wait for child").is_some());
    }
}
