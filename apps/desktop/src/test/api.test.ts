import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import packageMetadata from "../../package.json";
import { APP_INFO, MODELS, PRESETS } from "@/api/presets";

vi.mock("@tauri-apps/api/core", () => {
  class MockChannel<T> {
    onmessage: ((message: T) => void) | undefined;
  }
  return { Channel: MockChannel, invoke: vi.fn() };
});
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));

import { open, save } from "@tauri-apps/plugin-dialog";

type CapabilityPermission = string | {
  identifier: string;
  allow?: Array<{ url: string }>;
};

beforeEach(() => {
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  window.localStorage.removeItem("aangan.catalog.subscribedFamilies");
  window.localStorage.removeItem("aangan.catalog.refreshAlwaysAllowed");
  window.localStorage.removeItem("aangan.network.offlineMode");
  vi.resetModules();
});

afterEach(() => {
  vi.useRealTimers();
  vi.clearAllMocks();
});

describe("browser API wrappers", () => {
  it("authorizes opener URLs while keeping their scope on HTTP and HTTPS", async () => {
    const capability = JSON.parse(
      await readFile(resolve(process.cwd(), "src-tauri/capabilities/default.json"), "utf8"),
    ) as { permissions: CapabilityPermission[] };
    expect(capability.permissions).toContain("opener:allow-open-url");
    const urlScope = capability.permissions.find(
      (permission): permission is Exclude<CapabilityPermission, string> =>
        typeof permission !== "string" && permission.identifier === "opener:allow-default-urls",
    );
    expect(urlScope?.allow?.map(({ url }) => url)).toEqual([
      "http://*",
      "https://*",
    ]);
  });

  it("uses browser fallbacks for chat tokenization and never invokes chat commands", async () => {
    const { sendChat, stopChat, tokenizeChatText } = await import("@/api/api");

    await expect(tokenizeChatText("12345")).resolves.toBe(2);
    await expect(sendChat({
      messages: [{ role: "user", content: "hello" }],
      temperature: null,
      max_tokens: null,
      conversation_id: null,
    }, () => undefined)).rejects.toThrow("Chat is available only in the desktop app.");
    await expect(stopChat("request-1")).resolves.toBeUndefined();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("wires desktop chat API commands and forwards channel messages", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      configurable: true,
      value: {},
    });
    vi.mocked(invoke).mockResolvedValueOnce(12).mockResolvedValueOnce("request-1");
    const { sendChat, stopChat, tokenizeChatText } = await import("@/api/api");
    const received: unknown[] = [];
    const request = {
      messages: [{ role: "user" as const, content: "hello" }],
      temperature: null,
      max_tokens: null,
      conversation_id: "conversation-1",
    };

    await expect(tokenizeChatText("hello")).resolves.toBe(12);
    await expect(sendChat(request, (event) => received.push(event))).resolves.toBe("request-1");
    const invokeArgs = vi.mocked(invoke).mock.calls[1][1];
    if (!invokeArgs || Array.isArray(invokeArgs) || !("onEvent" in invokeArgs)) {
      throw new Error("chat_send did not receive a Tauri channel");
    }
    const channel = invokeArgs.onEvent as {
      onmessage: ((event: unknown) => void) | undefined;
    };
    const event = { type: "delta", text: "hello" };
    channel.onmessage?.(event);
    await stopChat("request-1");

    expect(invoke).toHaveBeenNthCalledWith(1, "chat_tokenize", { text: "hello" });
    expect(invoke).toHaveBeenNthCalledWith(2, "chat_send", {
      request,
      onEvent: expect.anything(),
    });
    expect(received).toEqual([event]);
    expect(invoke).toHaveBeenNthCalledWith(3, "chat_stop", { requestId: "request-1" });
  });

  it("uses the desktop package version for About metadata", () => {
    expect(APP_INFO.version).toBe(packageMetadata.version);
  });

  it("returns a cloned preset and clears unrequested bandwidth measurements", async () => {
    vi.useFakeTimers();
    const { scanHardware } = await import("@/api/api");
    const request = scanHardware();
    await vi.advanceTimersByTimeAsync(1500);
    const profile = await request;

    expect(profile).not.toBe(PRESETS.desktop_3060);
    expect(profile.memory.read_bandwidth_gbps).toBeNull();
    expect(profile.memory.bandwidth_source).toBe("not_measured");
    expect(profile.gpus).toEqual(PRESETS.desktop_3060.gpus);
  });

  it("rejects mock scans when the developer failure switch is enabled", async () => {
    vi.useFakeTimers();
    const devPreset = await import("@/api/devPreset");
    devPreset.setFailScans(true);
    const { scanHardware } = await import("@/api/api");
    const request = scanHardware(false);
    const rejection = expect(request).rejects.toThrow("mock_scan_failed");
    await vi.advanceTimersByTimeAsync(1500);

    await rejection;
    devPreset.setFailScans(false);
  });

  it("ranks model recommendations in the browser mock", async () => {
    vi.useFakeTimers();
    const { recommendModels } = await import("@/api/api");
    const request = recommendModels(PRESETS.desktop_3060, 4096);
    await vi.advanceTimersByTimeAsync(1500);
    const recommendations = await request;

    expect(recommendations).toHaveLength(MODELS.length);
    expect(recommendations[0].rank).toBe(1);
  });

  it("does nothing when the native save dialog is cancelled", async () => {
    vi.mocked(save).mockResolvedValue(null);
    const { saveHardwareReport } = await import("@/api/api");

    await expect(saveHardwareReport("{}")).resolves.toBeNull();
    expect(save).toHaveBeenCalledWith({
      defaultPath: expect.stringMatching(/^aangan-hardware-report-\d{4}-\d{2}-\d{2}\.json$/),
      filters: [{ name: "JSON", extensions: ["json"] }],
    });
    expect(invoke).not.toHaveBeenCalled();
  });

  it("does nothing when the model-folder picker is cancelled", async () => {
    vi.mocked(open).mockResolvedValue(null);
    const { chooseModelFolder } = await import("@/api/api");

    await expect(chooseModelFolder()).resolves.toBeNull();
    expect(open).toHaveBeenCalledWith({ directory: true, multiple: false });
    expect(invoke).not.toHaveBeenCalled();
  });

  it("saves the report to the selected path", async () => {
    vi.mocked(save).mockResolvedValue("C:\\reports\\report.json");
    vi.mocked(invoke).mockResolvedValue({ path: "C:\\reports\\report.json", bytes: 2 });
    const { saveHardwareReport } = await import("@/api/api");

    await expect(saveHardwareReport("{}")).resolves.toBe("C:\\reports\\report.json");
    expect(invoke).toHaveBeenCalledWith("save_text_file", {
      path: "C:\\reports\\report.json",
      contents: "{}",
    });
  });

  it("exports a chat through the save dialog using a sanitized filename", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      configurable: true,
      value: {},
    });
    vi.mocked(save).mockResolvedValue("C:\\exports\\chat.md");
    vi.mocked(invoke)
      .mockResolvedValueOnce("# Chat export")
      .mockResolvedValueOnce({ path: "C:\\exports\\chat.md", bytes: 13 });
    const { exportChat } = await import("@/api/api");

    await expect(exportChat("conversation-1", "Bad: chat. ", "markdown"))
      .resolves.toBe("C:\\exports\\chat.md");
    expect(invoke).toHaveBeenNthCalledWith(1, "chat_export", {
      id: "conversation-1",
      format: "markdown",
    });
    expect(save).toHaveBeenCalledWith({
      defaultPath: "Bad_ chat.md",
      filters: [{ name: "Markdown", extensions: ["md"] }],
    });
    expect(invoke).toHaveBeenNthCalledWith(2, "save_text_file", {
      path: "C:\\exports\\chat.md",
      contents: "# Chat export",
    });
  });

  it("exports JSON chats and returns null when the native save dialog is cancelled", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      configurable: true,
      value: {},
    });
    vi.mocked(invoke).mockResolvedValueOnce('{"schema_version":1}');
    vi.mocked(save).mockResolvedValue(null);
    const { exportChat } = await import("@/api/api");

    await expect(exportChat("conversation-2", "CON", "json")).resolves.toBeNull();
    expect(save).toHaveBeenCalledWith({
      defaultPath: "aangan-chat.json",
      filters: [{ name: "JSON", extensions: ["json"] }],
    });
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("chat_export", {
      id: "conversation-2",
      format: "json",
    });
  });

  it("uses a safe fallback filename for empty chat titles and propagates save errors", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      configurable: true,
      value: {},
    });
    vi.mocked(invoke).mockResolvedValueOnce("# export");
    vi.mocked(save).mockResolvedValue("C:\\exports\\chat.md");
    vi.mocked(invoke).mockRejectedValueOnce(new Error("disk full"));
    const { exportChat } = await import("@/api/api");

    await expect(exportChat("conversation-3", "", "markdown")).rejects.toThrow("disk full");
    expect(save).toHaveBeenCalledWith({
      defaultPath: "aangan-chat.md",
      filters: [{ name: "Markdown", extensions: ["md"] }],
    });
  });

  it("maps chat management wrappers to native command names and argument keys", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      configurable: true,
      value: {},
    });
    vi.mocked(invoke).mockResolvedValue([]);
    const {
      createChatConversation,
      deleteAllChats,
      deleteChatConversation,
      getChatConversation,
      listChatConversations,
      renameChatConversation,
      retryChatStorage,
      resetChatStorage,
      setChatParams,
      setChatSystemPrompt,
    } = await import("@/api/api");

    await listChatConversations();
    await getChatConversation("conversation-1");
    await createChatConversation();
    await createChatConversation("model-a");
    await renameChatConversation("conversation-1", "New title");
    await setChatSystemPrompt("conversation-1", "Be brief.");
    await setChatParams("conversation-1", 0.4, 128);
    await deleteChatConversation("conversation-1");
    await deleteAllChats();
    await retryChatStorage();
    await resetChatStorage();

    expect(invoke).toHaveBeenNthCalledWith(1, "chat_list_conversations");
    expect(invoke).toHaveBeenNthCalledWith(2, "chat_get_conversation", { id: "conversation-1" });
    expect(invoke).toHaveBeenNthCalledWith(3, "chat_create_conversation", { modelId: null });
    expect(invoke).toHaveBeenNthCalledWith(4, "chat_create_conversation", { modelId: "model-a" });
    expect(invoke).toHaveBeenNthCalledWith(5, "chat_rename", {
      id: "conversation-1",
      title: "New title",
    });
    expect(invoke).toHaveBeenNthCalledWith(6, "chat_set_system_prompt", {
      id: "conversation-1",
      prompt: "Be brief.",
    });
    expect(invoke).toHaveBeenNthCalledWith(7, "chat_set_params", {
      id: "conversation-1",
      temperature: 0.4,
      maxTokens: 128,
    });
    expect(invoke).toHaveBeenNthCalledWith(8, "chat_delete_conversation", {
      id: "conversation-1",
    });
    expect(invoke).toHaveBeenNthCalledWith(9, "chat_delete_all");
    expect(invoke).toHaveBeenNthCalledWith(10, "chat_storage_retry");
    expect(invoke).toHaveBeenNthCalledWith(11, "chat_storage_reset");
  });

  it("blocks chat management commands in browser mode", async () => {
    const {
      createChatConversation,
      deleteAllChats,
      deleteChatConversation,
      getChatConversation,
      exportChat,
      listChatConversations,
      renameChatConversation,
      retryChatStorage,
      resetChatStorage,
      setChatParams,
      setChatSystemPrompt,
    } = await import("@/api/api");
    const actions = [
      createChatConversation(),
      getChatConversation("conversation-1"),
      renameChatConversation("conversation-1", "title"),
      setChatSystemPrompt("conversation-1", "prompt"),
      setChatParams("conversation-1", null, null),
      deleteChatConversation("conversation-1"),
      deleteAllChats(),
      retryChatStorage(),
      resetChatStorage(),
    ];

    await expect(listChatConversations()).resolves.toEqual([]);
    for (const action of actions) {
      await expect(action).rejects.toThrow("Chat storage is available only in the desktop app.");
    }
    await expect(exportChat("conversation-1", "title", "json"))
      .rejects.toThrow("Chat export is available only in the desktop app.");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("propagates native save failures", async () => {
    vi.mocked(save).mockResolvedValue("C:\\reports\\report.json");
    vi.mocked(invoke).mockRejectedValue(new Error("disk full"));
    const { saveHardwareReport } = await import("@/api/api");

    await expect(saveHardwareReport("{}")).rejects.toThrow("disk full");
  });

  it("copies report contents through the clipboard API", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    const { copyHardwareReport } = await import("@/api/api");

    await copyHardwareReport("{}");
    expect(writeText).toHaveBeenCalledWith("{}");
  });

  it("delegates app-path lookup to the Tauri command", async () => {
    const appPaths = {
      data_dir: "C:\\Users\\partv\\AppData\\Local\\io.github.panthak4tech.aangan",
      data_dir_exists: true,
    };
    vi.mocked(invoke).mockResolvedValue(appPaths);
    const { getAppPaths } = await import("@/api/api");

    await expect(getAppPaths()).resolves.toEqual(appPaths);
    expect(invoke).toHaveBeenCalledWith("get_app_paths");
  });

  it("binds runtime installation requests to the displayed version", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      configurable: true,
      value: {},
    });
    const { installRuntime } = await import("@/api/api");

    await installRuntime("llama.cpp", "b1234", "cpu");

    expect(invoke).toHaveBeenCalledWith("runtime_install", {
      runtimeId: "llama.cpp",
      version: "b1234",
      variant: "cpu",
    });
  });

  it("opens the bundled third-party notices through Tauri", async () => {
    const { openThirdPartyNotices } = await import("@/api/api");

    await openThirdPartyNotices();
    expect(invoke).toHaveBeenCalledWith("open_third_party_notices");
  });

  it("opens the Aangan repository through the Rust command", async () => {
    const { openAanganRepository } = await import("@/api/api");

    await openAanganRepository();
    expect(invoke).toHaveBeenCalledWith("open_aangan_repository");
  });

  it("uses browser storage for catalog preferences without refreshing over the webview", async () => {
    const {
      getCatalogInfo,
      refreshCatalog,
      resetCatalog,
      setCatalogRefreshConsent,
      setSubscribedFamilies,
    } = await import("@/api/api");

    const initial = await getCatalogInfo();
    expect(initial.subscribed_families).toEqual(["qwen2.5"]);
    expect(initial.refresh_catalog_always_allowed).toBe(false);
    await setSubscribedFamilies([]);
    await setCatalogRefreshConsent(true);
    expect((await getCatalogInfo()).subscribed_families).toEqual([]);
    expect((await getCatalogInfo()).refresh_catalog_always_allowed).toBe(true);
    await expect(resetCatalog()).resolves.toEqual(await getCatalogInfo());
    await expect(refreshCatalog(true)).rejects.toThrow(
      "Catalog refresh is available only in the desktop app.",
    );
    expect(invoke).not.toHaveBeenCalled();
  });

  it("surfaces invalid browser catalog settings", async () => {
    window.localStorage.setItem("aangan.catalog.subscribedFamilies", "{");
    const { getCatalogInfo } = await import("@/api/api");

    await expect(getCatalogInfo()).rejects.toThrow();
  });

  it("persists offline mode in browser mocks without network activity", async () => {
    const {
      clearNetworkActivity,
      getNetworkActivity,
      getNetworkState,
      listenNetworkState,
      setOfflineMode,
    } = await import("@/api/api");

    await expect(getNetworkState()).resolves.toMatchObject({
      offlineMode: false,
      active: 0,
      hosts: [],
    });
    await expect(getNetworkActivity()).resolves.toEqual([]);
    await expect(setOfflineMode(true)).resolves.toMatchObject({ offlineMode: true });
    await clearNetworkActivity();
    await expect(listenNetworkState(vi.fn())).resolves.toBeTypeOf("function");
    expect(invoke).not.toHaveBeenCalled();
    expect(listen).not.toHaveBeenCalled();
  });

  it("does not start model downloads or access Storage from the browser", async () => {
    const { getStorageInfo, listDownloads, listenDownloadProgress, startDownload } =
      await import("@/api/api");

    await expect(listDownloads()).resolves.toEqual([]);
    await expect(listenDownloadProgress(vi.fn())).resolves.toBeTypeOf("function");
    await expect(startDownload("model", PRESETS.desktop_3060, 4096)).rejects.toThrow(
      "Model downloads are available only in the desktop app.",
    );
    await expect(getStorageInfo()).rejects.toThrow(
      "Model storage is available only in the desktop app.",
    );
    expect(invoke).not.toHaveBeenCalled();
  });
});

it("delegates scans and recommendations to Tauri when its runtime is present", async () => {
  Object.defineProperty(window, "__TAURI_INTERNALS__", {
    configurable: true,
    value: {},
  });
  const info = {
      generated_at: "2026-10-21T13:30:00Z",
      families: ["qwen2.5"],
      subscribed_families: ["qwen2.5"],
      refresh_catalog_always_allowed: true,
      warning: null,
      signature_verified: false,
  };
  const refreshResult = {
    generated_at: info.generated_at,
    model_count: 7,
    added: 0,
    updated: 0,
  };
  vi.mocked(invoke)
    .mockResolvedValueOnce(PRESETS.desktop_3060)
    .mockResolvedValueOnce([])
    .mockResolvedValueOnce(info)
    .mockResolvedValueOnce(info)
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce(info)
    .mockResolvedValueOnce(refreshResult);
  const {
    getCatalogInfo,
    recommendModels,
    refreshCatalog,
    resetCatalog,
    scanHardware,
    setCatalogRefreshConsent,
    setSubscribedFamilies,
  } = await import("@/api/api");

  await expect(scanHardware(true)).resolves.toEqual(PRESETS.desktop_3060);
  await expect(recommendModels(PRESETS.desktop_3060, 8192)).resolves.toEqual([]);
  expect(await getCatalogInfo()).toEqual(info);
  await setSubscribedFamilies(["qwen2.5"]);
  await setCatalogRefreshConsent(true);
  await resetCatalog();
  await expect(refreshCatalog(false)).resolves.toEqual(refreshResult);
  expect(invoke).toHaveBeenNthCalledWith(1, "scan_hardware", { measureBandwidth: true });
  expect(invoke).toHaveBeenNthCalledWith(2, "recommend_models", {
    profile: PRESETS.desktop_3060,
    context: 8192,
  });
  expect(invoke).toHaveBeenNthCalledWith(3, "get_catalog_info");
  expect(invoke).toHaveBeenNthCalledWith(4, "set_subscribed_families", {
    families: ["qwen2.5"],
  });
  expect(invoke).toHaveBeenNthCalledWith(5, "set_catalog_refresh_consent", {
    alwaysAllowed: true,
  });
  expect(invoke).toHaveBeenNthCalledWith(6, "reset_catalog");
  expect(invoke).toHaveBeenNthCalledWith(7, "refresh_catalog", { consentOnce: false });
});

it("requests the selected Models view from Rust", async () => {
  Object.defineProperty(window, "__TAURI_INTERNALS__", {
    configurable: true,
    value: {},
  });
  const expected = { selection: { rows: [], hidden_count: 0, relaxed: false }, downloads: [] };
  vi.mocked(invoke).mockResolvedValue(expected);
  const { listModelsView } = await import("@/api/api");

  await expect(listModelsView(PRESETS.desktop_3060, true)).resolves.toEqual(expected);
  expect(invoke).toHaveBeenCalledWith("list_models_view", {
    profile: PRESETS.desktop_3060,
    showAll: true,
  });
});

it("delegates network gate state and offline changes to Tauri", async () => {
  Object.defineProperty(window, "__TAURI_INTERNALS__", {
    configurable: true,
    value: {},
  });
  const state = {
    offlineMode: true,
    active: 0,
    hosts: [],
    purposes: [],
    bytesDown: 0,
  };
  vi.mocked(invoke)
    .mockResolvedValueOnce(state)
    .mockResolvedValueOnce([])
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce(state);
  const unlisten = vi.fn();
  vi.mocked(listen).mockResolvedValue(unlisten);
  const { clearNetworkActivity, getNetworkActivity, getNetworkState, listenNetworkState, setOfflineMode } =
    await import("@/api/api");

  await expect(getNetworkState()).resolves.toEqual(state);
  await expect(getNetworkActivity()).resolves.toEqual([]);
  await clearNetworkActivity();
  await expect(setOfflineMode(true)).resolves.toEqual(state);
  await expect(listenNetworkState(vi.fn())).resolves.toBe(unlisten);

  expect(invoke).toHaveBeenNthCalledWith(1, "get_network_state");
  expect(invoke).toHaveBeenNthCalledWith(2, "get_network_activity");
  expect(invoke).toHaveBeenNthCalledWith(3, "clear_network_activity");
  expect(invoke).toHaveBeenNthCalledWith(4, "set_offline_mode", { offlineMode: true });
  expect(listen).toHaveBeenCalledWith("network://state", expect.any(Function));
});

it("opens network access documentation through the native shell", async () => {
  Object.defineProperty(window, "__TAURI_INTERNALS__", {
    configurable: true,
    value: {},
  });
  vi.mocked(invoke).mockResolvedValue(undefined);
  const { openNetworkDocs } = await import("@/api/api");

  await expect(openNetworkDocs()).resolves.toBeUndefined();
  expect(invoke).toHaveBeenCalledWith("open_network_docs");
});

it("routes download and storage controls through Tauri commands", async () => {
  Object.defineProperty(window, "__TAURI_INTERNALS__", {
    configurable: true,
    value: {},
  });
  const progress = {
    id: "model",
    state: { kind: "queued" },
    done: 0,
    total: 1024,
    bytesPerSec: 0,
    etaSecs: null,
  };
  vi.mocked(invoke).mockResolvedValue([progress]);
  const unlisten = vi.fn();
  vi.mocked(listen).mockResolvedValue(unlisten);
  const {
    cancelDownload,
    deleteStorageFile,
    getStorageInfo,
    listDownloads,
    listenDownloadProgress,
    openModelFileFolder,
    openModelFolder,
    pauseDownload,
    promoteUpdatedRuntimeDefault,
    resumeDownload,
    setModelFolder,
    stopRuntime,
    startDownload,
  } = await import("@/api/api");

  await listDownloads();
  await listenDownloadProgress(vi.fn());
  await startDownload("model", PRESETS.desktop_3060, 4096);
  await pauseDownload("model");
  await resumeDownload("model");
  await cancelDownload("model", false);
  await setModelFolder("C:\\models");
  await getStorageInfo();
  await deleteStorageFile("C:\\models\\model.gguf", "model");
  await stopRuntime(42);
  await promoteUpdatedRuntimeDefault(
    { runtimeId: "llama.cpp", version: "b12867", variant: "cuda-12.4" },
    { runtimeId: "llama.cpp", version: "b13050", variant: "cuda-12.4" },
  );
  await openModelFolder();
  await openModelFileFolder("C:\\models\\model.gguf");

  expect(invoke).toHaveBeenNthCalledWith(1, "downloads_list");
  expect(listen).toHaveBeenCalledWith("downloads://progress", expect.any(Function));
  expect(invoke).toHaveBeenNthCalledWith(2, "download_model", {
    modelId: "model",
    profile: PRESETS.desktop_3060,
    context: 4096,
  });
  expect(invoke).toHaveBeenNthCalledWith(3, "download_pause", { id: "model" });
  expect(invoke).toHaveBeenNthCalledWith(4, "download_resume", { id: "model" });
  expect(invoke).toHaveBeenNthCalledWith(5, "download_cancel", {
    id: "model",
    deletePartial: false,
  });
  expect(invoke).toHaveBeenNthCalledWith(6, "set_model_folder", { folder: "C:\\models" });
  expect(invoke).toHaveBeenNthCalledWith(7, "get_storage_info");
  expect(invoke).toHaveBeenNthCalledWith(8, "delete_storage_file", {
    path: "C:\\models\\model.gguf",
    modelId: "model",
  });
  expect(invoke).toHaveBeenNthCalledWith(9, "runtime_stop", { expectedSessionId: 42 });
  expect(invoke).toHaveBeenNthCalledWith(10, "runtime_promote_updated_default", {
    expectedDefault: {
      runtimeId: "llama.cpp",
      version: "b12867",
      variant: "cuda-12.4",
    },
    updatedRuntime: {
      runtimeId: "llama.cpp",
      version: "b13050",
      variant: "cuda-12.4",
    },
  });
  expect(invoke).toHaveBeenNthCalledWith(11, "open_model_folder");
  expect(invoke).toHaveBeenNthCalledWith(12, "open_model_file_folder", {
    path: "C:\\models\\model.gguf",
  });
});
