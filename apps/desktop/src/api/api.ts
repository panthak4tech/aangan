import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { getDevPreset, getFailScans } from "./devPreset";
import { rankModels } from "./estimate";
import { APP_INFO, MODELS, PRESETS } from "./presets";
import type {
  AppPaths,
  ChatConversation,
  ChatConversationSummary,
  CatalogInfo,
  CatalogRefreshResult,
  ChatEvent,
  ChatRequest,
  CtxPoint,
  DeleteStorageResult,
  DownloadProgress,
  HardwareProfile,
  ModelsViewData,
  NetworkActivity,
  NetworkState,
  Recommendation,
  RuntimeCatalog,
  RuntimeEndpoint,
  RuntimeInstallResult,
  RuntimeKey,
  RuntimeLogEntry,
  RuntimeStatus,
  StorageInfo,
} from "./types";

export { APP_INFO };

const inTauri =
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const DELAY_MS = 1500;
const BANDWIDTH_EXTRA_MS = 2000;
const OFFLINE_MODE_KEY = "aangan.network.offlineMode";
const wait = (ms: number) =>
  new Promise<void>((resolve) => setTimeout(resolve, ms));

export async function scanHardware(
  measureBandwidth = false,
): Promise<HardwareProfile> {
  if (!inTauri) {
    await wait(measureBandwidth ? DELAY_MS + BANDWIDTH_EXTRA_MS : DELAY_MS);
    if (getFailScans()) {
      throw new Error("mock_scan_failed: could not read GPU adapters (DXGI)");
    }

    const profile = structuredClone(PRESETS[getDevPreset()]);
    if (!measureBandwidth) {
      profile.memory.read_bandwidth_gbps = null;
      profile.memory.bandwidth_source = "not_measured";
    }
    return profile;
  }

  return invoke<HardwareProfile>("scan_hardware", { measureBandwidth });
}

export async function contextTable(modelId: string): Promise<CtxPoint[]> {
  if (!inTauri) {
    const ctxs = [2048, 4096, 8192, 16384, 32768];
    return ctxs.map((ctx) => ({
      ctx,
      kv_bytes: ctx * 12288,
      total_bytes: ctx * 12288 + 500_000_000,
      fit: ctx <= 8192 ? "good" : ctx <= 16384 ? "slow" : "too_slow",
      est_tok_s: ctx <= 8192 ? 18 : 10,
    }));
  }
  return invoke<CtxPoint[]>("context_table", { modelId });
}

export async function getModelContext(modelId: string): Promise<number | null> {
  if (!inTauri) return null;
  return invoke<number | null>("get_model_context", { modelId });
}

export async function setModelContext(modelId: string, ctx: number): Promise<void> {
  if (!inTauri) return;
  return invoke<void>("set_model_context", { modelId, ctx });
}

export function defaultModelContext(table: CtxPoint[]): number {
  const reference = table.find((point) => point.ctx === 2048)?.fit;
  if (!reference) return table[0]?.ctx ?? 2048;
  return table
    .filter((point) => point.ctx <= 8192 && point.fit === reference)
    .map((point) => point.ctx)
    .reduce((largest, ctx) => Math.max(largest, ctx), 2048);
}

export async function resolveModelContext(
  modelId: string,
  fallbackContext: number,
): Promise<number> {
  const table = await contextTable(modelId);
  const saved = await getModelContext(modelId);
  if (saved !== null && table.some((point) => point.ctx === saved)) return saved;
  if (table.some((point) => point.ctx === fallbackContext)) return fallbackContext;
  const defaultCtx = defaultModelContext(table);
  return table.some((point) => point.ctx === defaultCtx)
    ? defaultCtx
    : table[0]?.ctx ?? fallbackContext;
}

export async function recommendModels(
  profile: HardwareProfile,
  context: number,
): Promise<Recommendation[]> {
  if (!inTauri) {
    await wait(DELAY_MS);
    return rankModels(profile, MODELS, context);
  }

  return invoke<Recommendation[]>("recommend_models", { profile, context });
}

export async function listModelsView(
  profile: HardwareProfile,
  showAll: boolean,
): Promise<ModelsViewData> {
  if (!inTauri) {
    const recommendations = await recommendModels(profile, 4096);
    const rows = showAll ? recommendations : recommendations.slice(0, 6);
    return {
      selection: {
        rows: rows.map(({ model, estimate }) => ({
          model_id: model.id,
          family: model.family,
          quant: model.quant,
          fit: estimate.fit,
          est_tok_s: estimate.decode_tps,
          downloaded: false,
          model,
          estimate,
        })),
        hidden_count: recommendations.length - rows.length,
        relaxed: false,
      },
      downloads: [],
    };
  }
  return invoke<ModelsViewData>("list_models_view", { profile, showAll });
}

export async function getAppPaths(): Promise<AppPaths> {
  return invoke<AppPaths>("get_app_paths");
}

export async function openAanganRepository(): Promise<void> {
  return invoke<void>("open_aangan_repository");
}

export async function openThirdPartyNotices(): Promise<void> {
  return invoke<void>("open_third_party_notices");
}

export async function getCatalogInfo(): Promise<CatalogInfo> {
  if (!inTauri) {
    const stored = window.localStorage.getItem("aangan.catalog.subscribedFamilies");
    const families = [...new Set(MODELS.map((model) => model.family))];
    const selected = stored ? JSON.parse(stored) as string[] : families;
    return {
      generated_at: "2026-10-21T13:30:00Z",
      families,
      subscribed_families: selected.filter((family) => families.includes(family)),
      refresh_catalog_always_allowed:
        window.localStorage.getItem("aangan.catalog.refreshAlwaysAllowed") === "true",
      warning: null,
      signature_verified: false,
    };
  }
  return invoke<CatalogInfo>("get_catalog_info");
}

export async function setSubscribedFamilies(families: string[]): Promise<CatalogInfo> {
  if (!inTauri) {
    window.localStorage.setItem("aangan.catalog.subscribedFamilies", JSON.stringify(families));
    return getCatalogInfo();
  }
  return invoke<CatalogInfo>("set_subscribed_families", { families });
}

export async function setCatalogRefreshConsent(alwaysAllowed: boolean): Promise<void> {
  if (!inTauri) {
    window.localStorage.setItem("aangan.catalog.refreshAlwaysAllowed", String(alwaysAllowed));
    return;
  }
  return invoke<void>("set_catalog_refresh_consent", { alwaysAllowed });
}

export async function resetCatalog(): Promise<CatalogInfo> {
  if (!inTauri) return getCatalogInfo();
  return invoke<CatalogInfo>("reset_catalog");
}

export async function refreshCatalog(consentOnce: boolean): Promise<CatalogRefreshResult> {
  if (!inTauri) {
    throw new Error("Catalog refresh is available only in the desktop app.");
  }
  return invoke<CatalogRefreshResult>("refresh_catalog", { consentOnce });
}

export async function listDownloads(): Promise<DownloadProgress[]> {
  if (!inTauri) return [];
  return invoke<DownloadProgress[]>("downloads_list");
}

export async function listenDownloadProgress(
  onProgress: (progress: DownloadProgress) => void,
): Promise<UnlistenFn> {
  if (!inTauri) return () => {};
  return listen<DownloadProgress>("downloads://progress", (event) => onProgress(event.payload));
}

export async function listRuntimes(): Promise<RuntimeCatalog> {
  if (!inTauri) {
    return {
      generatedAt: "2026-11-18T00:00:00Z",
      signatureVerified: false,
      warning: null,
      updateStatus: null,
      defaultRuntime: null,
      runtimes: [],
    };
  }
  return invoke<RuntimeCatalog>("runtimes_list");
}

export async function checkRuntimeUpdates(): Promise<RuntimeCatalog> {
  if (!inTauri) throw new Error("Runtime updates are available only in the desktop app.");
  return invoke<RuntimeCatalog>("runtime_check_updates");
}

export async function installRuntime(
  runtimeId: string,
  version: string,
  variant: string,
): Promise<RuntimeInstallResult> {
  if (!inTauri) throw new Error("Runtime installation is available only in the desktop app.");
  return invoke<RuntimeInstallResult>("runtime_install", { runtimeId, version, variant });
}

export async function removeRuntime(
  runtimeId: string,
  version: string,
  variant: string,
): Promise<void> {
  if (!inTauri) throw new Error("Runtime management is available only in the desktop app.");
  return invoke<void>("runtime_remove", { runtimeId, version, variant });
}

export async function setDefaultRuntime(
  runtimeId: string,
  version: string,
  variant: string,
): Promise<void> {
  if (!inTauri) throw new Error("Runtime management is available only in the desktop app.");
  return invoke<void>("runtime_set_default", { runtimeId, version, variant });
}

export async function promoteUpdatedRuntimeDefault(
  expectedDefault: RuntimeKey,
  updatedRuntime: RuntimeKey,
): Promise<boolean> {
  return invoke<boolean>("runtime_promote_updated_default", {
    expectedDefault,
    updatedRuntime,
  });
}

export async function listenRuntimeProgress(
  onProgress: (progress: DownloadProgress) => void,
): Promise<UnlistenFn> {
  if (!inTauri) return () => {};
  return listen<DownloadProgress>("runtimes://progress", (event) => onProgress(event.payload));
}

export async function startRuntime(modelId: string, ctx = 4096): Promise<RuntimeStatus> {
  if (!inTauri) return { state: { kind: "stopped" }, port: null, apiKeyVisible: false, modelId: null };
  return invoke<RuntimeStatus>("runtime_start", { modelId, ctx });
}

export async function stopRuntime(expectedSessionId?: number): Promise<RuntimeStatus> {
  if (!inTauri) return { state: { kind: "stopped" }, port: null, apiKeyVisible: false, modelId: null };
  return invoke<RuntimeStatus>("runtime_stop", { expectedSessionId: expectedSessionId ?? null });
}

export async function getRuntimeStatus(): Promise<RuntimeStatus> {
  if (!inTauri) return { state: { kind: "stopped" }, port: null, apiKeyVisible: false, modelId: null };
  return invoke<RuntimeStatus>("runtime_status");
}

export async function getRuntimeLogs(): Promise<RuntimeLogEntry[]> {
  if (!inTauri) return [];
  return invoke<RuntimeLogEntry[]>("runtime_logs");
}

export async function clearRuntimeLogs(): Promise<void> {
  if (!inTauri) return;
  return invoke<void>("runtime_clear_logs");
}

export async function copyRuntimeDiagnostics(): Promise<string> {
  if (!inTauri) return "";
  return invoke<string>("runtime_copy_diagnostics");
}

export async function getRuntimeEndpoint(): Promise<RuntimeEndpoint | null> {
  if (!inTauri) return null;
  return invoke<RuntimeEndpoint | null>("runtime_endpoint");
}

export async function listenRuntimeState(
  onState: (status: RuntimeStatus) => void,
): Promise<UnlistenFn> {
  if (!inTauri) return () => {};
  return listen<RuntimeStatus>("runtime://state", (event) => onState(event.payload));
}

export async function listenRuntimeLogs(
  onLog: (entry: RuntimeLogEntry) => void,
): Promise<UnlistenFn> {
  if (!inTauri) return () => {};
  return listen<RuntimeLogEntry>("runtime://log", (event) => onLog(event.payload));
}

export async function startDownload(
  modelId: string,
  profile: HardwareProfile,
  context: number,
): Promise<DownloadProgress> {
  if (!inTauri) {
    throw new Error("Model downloads are available only in the desktop app.");
  }
  return invoke<DownloadProgress>("download_model", { modelId, profile, context });
}

export async function pauseDownload(id: string): Promise<DownloadProgress> {
  if (!inTauri) throw new Error("Model downloads are available only in the desktop app.");
  return invoke<DownloadProgress>("download_pause", { id });
}

export async function resumeDownload(id: string): Promise<DownloadProgress> {
  if (!inTauri) throw new Error("Model downloads are available only in the desktop app.");
  return invoke<DownloadProgress>("download_resume", { id });
}

export async function cancelDownload(
  id: string,
  deletePartial: boolean,
): Promise<DownloadProgress> {
  if (!inTauri) throw new Error("Model downloads are available only in the desktop app.");
  return invoke<DownloadProgress>("download_cancel", { id, deletePartial });
}

export async function getModelFolder(): Promise<string> {
  if (!inTauri) throw new Error("Model storage settings are available only in the desktop app.");
  return invoke<string>("get_model_folder");
}

export async function chooseModelFolder(): Promise<string | null> {
  const selected = await open({ directory: true, multiple: false });
  return typeof selected === "string" ? selected : null;
}

export async function setModelFolder(folder: string): Promise<string> {
  if (!inTauri) throw new Error("Model storage settings are available only in the desktop app.");
  return invoke<string>("set_model_folder", { folder });
}

export async function openModelFolder(): Promise<void> {
  if (!inTauri) throw new Error("Model storage settings are available only in the desktop app.");
  return invoke<void>("open_model_folder");
}

export async function getStorageInfo(): Promise<StorageInfo> {
  if (!inTauri) throw new Error("Model storage is available only in the desktop app.");
  return invoke<StorageInfo>("get_storage_info");
}

export async function tokenizeChatText(text: string): Promise<number> {
  if (!inTauri) return Math.ceil(text.length / 4);
  return invoke<number>("chat_tokenize", { text });
}

export async function sendChat(
  request: ChatRequest,
  onEvent: (event: ChatEvent) => void,
): Promise<string> {
  if (!inTauri) throw new Error("Chat is available only in the desktop app.");
  const channel = new Channel<ChatEvent>();
  channel.onmessage = onEvent;
  return invoke<string>("chat_send", { request, onEvent: channel });
}

export async function stopChat(requestId: string): Promise<void> {
  if (!inTauri) return;
  return invoke<void>("chat_stop", { requestId });
}

export async function listChatConversations(): Promise<ChatConversationSummary[]> {
  if (!inTauri) return [];
  return invoke<ChatConversationSummary[]>("chat_list_conversations");
}

export async function getChatConversation(id: string): Promise<ChatConversation> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<ChatConversation>("chat_get_conversation", { id });
}

export async function createChatConversation(
  modelId: string | null = null,
): Promise<ChatConversationSummary> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<ChatConversationSummary>("chat_create_conversation", { modelId });
}

export async function renameChatConversation(id: string, title: string): Promise<void> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<void>("chat_rename", { id, title });
}

export async function setChatSystemPrompt(id: string, prompt: string): Promise<void> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<void>("chat_set_system_prompt", { id, prompt });
}

export async function setChatParams(
  id: string,
  temperature: number | null,
  maxTokens: number | null,
): Promise<void> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<void>("chat_set_params", { id, temperature, maxTokens });
}

export async function deleteChatConversation(id: string): Promise<void> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<void>("chat_delete_conversation", { id });
}

export async function deleteAllChats(): Promise<void> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<void>("chat_delete_all");
}

export async function retryChatStorage(): Promise<void> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<void>("chat_storage_retry");
}

export async function resetChatStorage(): Promise<void> {
  if (!inTauri) throw new Error("Chat storage is available only in the desktop app.");
  return invoke<void>("chat_storage_reset");
}

function safeChatFilename(title: string, extension: "md" | "json"): string {
  const cleaned = Array.from(title)
    .filter((character) => {
      const codePoint = character.codePointAt(0) ?? 0;
      return codePoint >= 0x20 && codePoint !== 0x7f;
    })
    .join("")
    .replace(/[<>:"/\\|?*]/g, "_")
    .replace(/[. ]+$/g, "")
    .trim()
  const limited = Array.from(cleaned).slice(0, 80).join("");
  const stem = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i.test(limited)
    ? "aangan-chat"
    : limited || "aangan-chat";
  return `${stem}.${extension}`;
}

export async function exportChat(
  id: string,
  title: string,
  format: "markdown" | "json",
): Promise<string | null> {
  if (!inTauri) throw new Error("Chat export is available only in the desktop app.");
  const contents = await invoke<string>("chat_export", { id, format });
  const extension = format === "markdown" ? "md" : "json";
  const path = await save({
    defaultPath: safeChatFilename(title, extension),
    filters: [{
      name: format === "markdown" ? "Markdown" : "JSON",
      extensions: [extension],
    }],
  });
  if (path === null) return null;
  const saved = await invoke<{ path: string; bytes: number }>(
    "save_text_file",
    { path, contents },
  );
  return saved.path;
}

export async function deleteStorageFile(
  path: string,
  modelId: string | null,
): Promise<DeleteStorageResult> {
  if (!inTauri) throw new Error("Model storage is available only in the desktop app.");
  return invoke<DeleteStorageResult>("delete_storage_file", { path, modelId });
}

export async function openModelFileFolder(path: string): Promise<void> {
  if (!inTauri) throw new Error("Model storage is available only in the desktop app.");
  return invoke<void>("open_model_file_folder", { path });
}

export async function openNetworkDocs(): Promise<void> {
  if (!inTauri) {
    throw new Error("Network access details are available only in the desktop app.");
  }
  return invoke<void>("open_network_docs");
}

export async function getNetworkState(): Promise<NetworkState> {
  if (!inTauri) {
    return {
      offlineMode: window.localStorage.getItem(OFFLINE_MODE_KEY) === "true",
      active: 0,
      hosts: [],
      purposes: [],
      bytesDown: 0,
    };
  }
  return invoke<NetworkState>("get_network_state");
}

export async function getNetworkActivity(): Promise<NetworkActivity[]> {
  if (!inTauri) return [];
  return invoke<NetworkActivity[]>("get_network_activity");
}

export async function clearNetworkActivity(): Promise<void> {
  if (!inTauri) return;
  return invoke<void>("clear_network_activity");
}

export async function setOfflineMode(offlineMode: boolean): Promise<NetworkState> {
  if (!inTauri) {
    window.localStorage.setItem(OFFLINE_MODE_KEY, String(offlineMode));
    return getNetworkState();
  }
  return invoke<NetworkState>("set_offline_mode", { offlineMode });
}

export async function listenNetworkState(
  onState: (state: NetworkState) => void,
): Promise<UnlistenFn> {
  if (!inTauri) return () => {};
  return listen<NetworkState>("network://state", (event) => onState(event.payload));
}

export async function saveHardwareReport(
  contents: string,
): Promise<string | null> {
  const path = await save({
    defaultPath: `aangan-hardware-report-${new Date().toISOString().slice(0, 10)}.json`,
    filters: [{ name: "JSON", extensions: ["json"] }],
  });
  if (path === null) return null;

  const saved = await invoke<{ path: string; bytes: number }>(
    "save_text_file",
    { path, contents },
  );
  return saved.path;
}

export async function copyHardwareReport(contents: string): Promise<void> {
  await navigator.clipboard.writeText(contents);
}
