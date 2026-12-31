import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import packageMetadata from "../../package.json";
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  cancelDownload,
  clearRuntimeLogs,
  copyHardwareReport,
  copyRuntimeDiagnostics,
  contextTable,
  defaultModelContext,
  clearNetworkActivity,
  chooseModelFolder,
  deleteAllChats,
  deleteStorageFile,
  getAppPaths,
  getCatalogInfo,
  getModelFolder,
  getNetworkActivity,
  getNetworkState,
  getRuntimeEndpoint,
  getRuntimeLogs,
  getRuntimeStatus,
  getModelContext,
  getStorageInfo,
  listenNetworkState,
  listenDownloadProgress,
  listenRuntimeLogs,
  listenRuntimeState,
  listModelsView,
  listDownloads,
  listRuntimes,
  openModelFileFolder,
  openModelFolder,
  pauseDownload,
  recommendModels,
  resolveModelContext,
  refreshCatalog,
  resetCatalog,
  openNetworkDocs,
  removeRuntime,
  resetChatStorage,
  retryChatStorage,
  saveHardwareReport,
  scanHardware,
  resumeDownload,
  setCatalogRefreshConsent,
  setOfflineMode,
  setModelFolder,
  setModelContext,
  setSubscribedFamilies,
  startDownload,
  startRuntime,
  stopRuntime,
} from "@/api/api";
import type {
  DownloadProgress,
  HardwareProfile,
  ModelsViewData,
  Recommendation,
  RuntimeLogEntry,
  RuntimeStatus,
  StorageInfo,
} from "@/api/types";
import { MODELS, PRESETS } from "@/api/presets";
import { rankModels } from "@/api/estimate";
import { en } from "@/i18n/en";
import { ModelsView } from "@/app/views/ModelsView";
import { ScanView } from "@/app/views/ScanView";
import { SettingsView } from "@/app/views/SettingsView";
import { DownloadsButton, DownloadsDrawer } from "@/app/downloads/DownloadsDrawer";
import { RuntimeRunCard } from "@/app/models/RuntimeRunCard";
import { FirstRunWizard } from "@/app/wizard/FirstRunWizard";
import { TooltipProvider } from "@/components/primitives/tooltip";
import { ToastProvider } from "@/components/ui/toast-provider";
import { DownloadsProvider, useDownloads } from "@/downloads/useDownloads";

function makeModelsView(
  recommendations: Recommendation[],
  options: { showAll?: boolean; downloadedIds?: Set<string>; relaxed?: boolean } = {},
): ModelsViewData {
  const rows = recommendations.map(({ model, estimate }) => ({
    model_id: model.id,
    family: model.family,
    quant: model.quant,
    fit: estimate.fit,
    est_tok_s: estimate.decode_tps,
    downloaded: options.downloadedIds?.has(model.id) ?? false,
    model,
    estimate,
  }));
  const visible = options.showAll === false ? rows.slice(0, 6) : rows;
  return {
    selection: {
      rows: visible,
      hidden_count: rows.length - visible.length,
      relaxed: options.relaxed ?? false,
    },
    downloads: [],
  };
}

vi.mock("@tauri-apps/plugin-opener", () => ({
  openPath: vi.fn(),
  revealItemInDir: vi.fn(),
}));
import { openPath, revealItemInDir } from "@tauri-apps/plugin-opener";

vi.mock("@/api/api", async () => {
  const { default: metadata } = await import("../../package.json");
  return {
    cancelDownload: vi.fn(),
    clearRuntimeLogs: vi.fn(),
    copyHardwareReport: vi.fn(),
    copyRuntimeDiagnostics: vi.fn(),
    contextTable: vi.fn(),
    defaultModelContext: vi.fn(),
    clearNetworkActivity: vi.fn(),
    chooseModelFolder: vi.fn(),
    deleteAllChats: vi.fn(),
    deleteStorageFile: vi.fn(),
    getAppPaths: vi.fn(),
    getCatalogInfo: vi.fn(),
    getModelFolder: vi.fn(),
    getNetworkActivity: vi.fn(),
    getNetworkState: vi.fn(),
    getRuntimeEndpoint: vi.fn(),
    getRuntimeLogs: vi.fn(),
    getRuntimeStatus: vi.fn(),
    getModelContext: vi.fn(),
    getStorageInfo: vi.fn(),
    listenNetworkState: vi.fn(),
    listenDownloadProgress: vi.fn(),
    listenRuntimeLogs: vi.fn(),
    listenRuntimeState: vi.fn(),
    listModelsView: vi.fn(),
    listDownloads: vi.fn(),
    listRuntimes: vi.fn(),
    openModelFileFolder: vi.fn(),
    openModelFolder: vi.fn(),
    pauseDownload: vi.fn(),
    resumeDownload: vi.fn(),
    openNetworkDocs: vi.fn(),
    recommendModels: vi.fn(),
    resolveModelContext: vi.fn(),
    refreshCatalog: vi.fn(),
    resetCatalog: vi.fn(),
    removeRuntime: vi.fn(),
    resetChatStorage: vi.fn(),
    retryChatStorage: vi.fn(),
    saveHardwareReport: vi.fn(),
    scanHardware: vi.fn(),
    setCatalogRefreshConsent: vi.fn(),
    setOfflineMode: vi.fn(),
    setModelFolder: vi.fn(),
    setModelContext: vi.fn(),
    setSubscribedFamilies: vi.fn(),
    startDownload: vi.fn(),
    startRuntime: vi.fn(),
    stopRuntime: vi.fn(),
    APP_INFO: {
      version: metadata.version,
      license: "MIT",
      languages: [
        { code: "en", available: true },
        { code: "hi", available: false },
      ],
    },
  };
});

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(contextTable).mockResolvedValue([
    { ctx: 2048, kv_bytes: 1024 ** 2, total_bytes: 1024 ** 3, fit: "good", est_tok_s: 20 },
    { ctx: 4096, kv_bytes: 2 * 1024 ** 2, total_bytes: 2 * 1024 ** 3, fit: "good", est_tok_s: 18 },
  ]);
  vi.mocked(getModelContext).mockResolvedValue(null);
  vi.mocked(setModelContext).mockResolvedValue();
  vi.mocked(defaultModelContext).mockImplementation((table) =>
    table.find((point) => point.ctx === 8192)?.ctx
      ?? table.find((point) => point.ctx === 4096)?.ctx
      ?? table[0]?.ctx
      ?? 2048,
  );
  vi.mocked(resolveModelContext).mockImplementation(async (_modelId, fallback) =>
    fallback,
  );
  window.localStorage.removeItem("aangan.models.showWontFit");
  const catalogInfo = {
    generated_at: "2026-10-21T13:30:00Z",
    families: ["qwen2.5"],
    subscribed_families: ["qwen2.5"],
    refresh_catalog_always_allowed: false,
    warning: null,
    signature_verified: false,
  };
  vi.mocked(getAppPaths).mockResolvedValue({ data_dir: "C:\\data", data_dir_exists: true });
  vi.mocked(getCatalogInfo).mockResolvedValue(catalogInfo);
  const networkState = {
    offlineMode: false,
    active: 0,
    hosts: [],
    purposes: [],
    bytesDown: 0,
  };
  vi.mocked(getNetworkState).mockResolvedValue(networkState);
  vi.mocked(getStorageInfo).mockResolvedValue({
    modelFolder: "C:\\models",
    modelFiles: [],
    incompleteDownloads: [],
    runtimeInstalls: [],
    catalogCacheBytes: 0,
    totalBytes: 0,
    chatConversationCount: 0,
    chatFileSizeBytes: 0,
  });
  vi.mocked(startDownload).mockImplementation(async (id) => ({
    id,
    state: { kind: "queued" },
    done: 0,
    total: 1024,
    bytesPerSec: 0,
    etaSecs: null,
  }));
  vi.mocked(cancelDownload).mockImplementation(async (id) => ({
    id,
    state: { kind: "cancelled" },
    done: 0,
    total: 1024,
    bytesPerSec: 0,
    etaSecs: null,
  }));
  vi.mocked(pauseDownload).mockImplementation(async (id) => ({
    id,
    state: { kind: "paused" },
    done: 512,
    total: 1024,
    bytesPerSec: 0,
    etaSecs: null,
  }));
  vi.mocked(resumeDownload).mockImplementation(async (id) => ({
    id,
    state: { kind: "queued" },
    done: 512,
    total: 1024,
    bytesPerSec: 0,
    etaSecs: null,
  }));
  vi.mocked(getModelFolder).mockResolvedValue("C:\\models");
  const stoppedRuntime: RuntimeStatus = {
    state: { kind: "stopped" },
    port: null,
    apiKeyVisible: false,
  };
  vi.mocked(getRuntimeEndpoint).mockResolvedValue(null);
  vi.mocked(getRuntimeLogs).mockResolvedValue([]);
  vi.mocked(getRuntimeStatus).mockResolvedValue(stoppedRuntime);
  vi.mocked(listModelsView).mockImplementation(async (profile, showAll) => {
    const recommendations = await recommendModels(profile, 4096);
    return makeModelsView(recommendations, { showAll });
  });
  vi.mocked(listRuntimes).mockResolvedValue({
    generatedAt: "2026-10-21T13:30:00Z",
    signatureVerified: false,
    warning: null,
    updateStatus: null,
    defaultRuntime: null,
    runtimes: [],
  });
  vi.mocked(listenRuntimeLogs).mockResolvedValue(vi.fn());
  vi.mocked(listenRuntimeState).mockResolvedValue(vi.fn());
  vi.mocked(startRuntime).mockResolvedValue(stoppedRuntime);
  vi.mocked(stopRuntime).mockResolvedValue(stoppedRuntime);
  vi.mocked(clearRuntimeLogs).mockResolvedValue();
  vi.mocked(copyRuntimeDiagnostics).mockResolvedValue("");
  vi.mocked(listDownloads).mockResolvedValue([]);
  vi.mocked(listenDownloadProgress).mockResolvedValue(vi.fn());
  vi.mocked(chooseModelFolder).mockResolvedValue(null);
  vi.mocked(setModelFolder).mockImplementation(async (folder) => folder);
  vi.mocked(deleteStorageFile).mockResolvedValue({
    downloadRecordRetired: true,
    warning: null,
  });
  vi.mocked(removeRuntime).mockResolvedValue();
  vi.mocked(openModelFileFolder).mockResolvedValue();
  vi.mocked(openModelFolder).mockResolvedValue();
  vi.mocked(getNetworkActivity).mockResolvedValue([]);
  vi.mocked(listenNetworkState).mockResolvedValue(vi.fn());
  vi.mocked(clearNetworkActivity).mockResolvedValue();
  vi.mocked(openNetworkDocs).mockResolvedValue();
  vi.mocked(setOfflineMode).mockImplementation(async (offlineMode) => ({
    ...networkState,
    offlineMode,
  }));
  vi.mocked(setSubscribedFamilies).mockImplementation(async (families) => ({
    ...catalogInfo,
    subscribed_families: families,
  }));
  vi.mocked(setCatalogRefreshConsent).mockResolvedValue();
  vi.mocked(refreshCatalog).mockResolvedValue({
    generated_at: catalogInfo.generated_at,
    model_count: 7,
    added: 0,
    updated: 0,
  });
  vi.mocked(resetCatalog).mockResolvedValue(catalogInfo);
  vi.mocked(openPath).mockResolvedValue();
  vi.mocked(revealItemInDir).mockResolvedValue();
});

function renderScanView(profile = PRESETS.laptop8_cpu) {
  return render(
    <ToastProvider>
      <ScanView
        profile={profile}
        scanning={false}
        scanError={false}
        onRescan={vi.fn()}
      />
    </ToastProvider>,
  );
}

function renderModelsView(profile: HardwareProfile | null) {
  return render(
    <DownloadsProvider>
      <ToastProvider>
        <TooltipProvider>
          <ModelsView profile={profile} />
        </TooltipProvider>
      </ToastProvider>
    </DownloadsProvider>,
  );
}

function DownloadAttemptHarness() {
  const downloads = useDownloads();
  return (
    <>
      <button onClick={() => void downloads.cancel("model", true)}>Cancel</button>
      <button onClick={() => void downloads.resume("model")}>Resume</button>
      <output>{downloads.byId("model")?.state.kind ?? "missing"}</output>
    </>
  );
}

describe("ModelsView", () => {
  it("does not let a delayed cancel forget a newer resumed attempt", async () => {
    const downloading: DownloadProgress = {
      id: "model",
      state: { kind: "downloading" },
      done: 512,
      total: 1024,
      bytesPerSec: 0,
      etaSecs: null,
    };
    vi.mocked(listDownloads).mockResolvedValue([downloading]);
    let emitProgress: ((next: DownloadProgress) => void) | undefined;
    vi.mocked(listenDownloadProgress).mockImplementation(async (onProgress) => {
      emitProgress = onProgress;
      return () => undefined;
    });
    let resolveCancel: ((progress: DownloadProgress) => void) | undefined;
    vi.mocked(cancelDownload).mockImplementation(() => new Promise((resolve) => {
      resolveCancel = resolve;
    }));
    render(<DownloadsProvider><DownloadAttemptHarness /></DownloadsProvider>);

    await waitFor(() => expect(screen.getByText("downloading")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(cancelDownload).toHaveBeenCalledWith("model", true));
    act(() => {
      emitProgress?.({ ...downloading, state: { kind: "cancelled" } });
    });
    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(screen.getByText("queued")).toBeInTheDocument());

    await act(async () => {
      resolveCancel?.({
        ...downloading,
        state: { kind: "cancelled" },
        done: 0,
      });
    });

    expect(screen.getByText("queued")).toBeInTheDocument();
  });

  it("shows the scan-first empty state when no hardware profile exists", () => {
    renderModelsView(null);

    expect(screen.getByText(en.views.models.title)).toBeInTheDocument();
    expect(screen.getByText(en.views.models.empty)).toBeInTheDocument();
  });

  it("loads recommendations and filters cards by searchable model metadata", async () => {
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    renderModelsView(PRESETS.desktop_3060);

    expect(await screen.findByText("Qwen2.5 7B Instruct")).toBeInTheDocument();
    expect(screen.getByText(/AMD Ryzen 7 5700X.*RAM.*NVIDIA GeForce RTX 3060/)).toBeInTheDocument();
    expect(screen.getByText(en.views.models.catalogSource)).toBeInTheDocument();
    fireEvent.change(screen.getByRole("textbox", { name: en.views.models.search }), {
      target: { value: "coding" },
    });
    expect(await screen.findByText("Qwen2.5 7B Instruct")).toBeInTheDocument();
    expect(screen.queryByText("Qwen2.5 0.5B Instruct")).not.toBeInTheDocument();

    fireEvent.change(screen.getByRole("textbox", { name: en.views.models.search }), {
      target: { value: "no such model" },
    });
    expect(await screen.findByText(en.views.models.noMatch)).toBeInTheDocument();
    expect(recommendModels).toHaveBeenCalledWith(PRESETS.desktop_3060, 4096);
  });

  it("shows downloaded models before recommended models", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations[recommendations.length - 1];
    vi.mocked(listModelsView).mockResolvedValue(
      makeModelsView(recommendations, {
        showAll: true,
        downloadedIds: new Set([target.model.id]),
      }),
    );
    renderModelsView(PRESETS.desktop_3060);

    const downloadedSection = await screen.findByRole("region", {
      name: en.views.models.downloaded,
    });
    expect(within(downloadedSection).getByRole("group", { name: target.model.name }))
      .toBeInTheDocument();
    expect(screen.getAllByRole("group")[0]).toHaveAccessibleName(target.model.name);
    expect(within(downloadedSection).getByRole("button", { name: en.views.models.startModel }))
      .toBeEnabled();
  });

  it("requests the full catalog only when entering search mode", async () => {
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    renderModelsView(PRESETS.desktop_3060);

    await waitFor(() => expect(listModelsView).toHaveBeenCalledTimes(1));
    const search = screen.getByRole("textbox", { name: en.views.models.search });
    fireEvent.change(search, { target: { value: "q" } });
    await waitFor(() => expect(listModelsView).toHaveBeenCalledTimes(2));
    fireEvent.change(search, { target: { value: "qw" } });

    expect(listModelsView).toHaveBeenCalledTimes(2);
  });

  it("keeps Start disabled until runtime status is known", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations[0];
    vi.mocked(listModelsView).mockResolvedValue(makeModelsView(recommendations, {
      downloadedIds: new Set([target.model.id]),
    }));
    vi.mocked(getRuntimeStatus).mockImplementation(() => new Promise(() => {}));
    renderModelsView(PRESETS.desktop_3060);

    const row = await screen.findByRole("group", { name: target.model.name });

    expect(within(row).getByRole("button", { name: en.views.models.startModel })).toBeDisabled();
  });

  it("targets Stop and retries a stopping runtime session", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations[0];
    vi.mocked(listModelsView).mockResolvedValue(makeModelsView(recommendations, {
      downloadedIds: new Set([target.model.id]),
    }));
    vi.mocked(getRuntimeStatus).mockResolvedValue({
      state: { kind: "stopping" },
      port: 4242,
      apiKeyVisible: false,
      modelId: target.model.id,
      sessionId: 17,
    });
    vi.mocked(stopRuntime).mockRejectedValueOnce(new Error("still stopping"));
    renderModelsView(PRESETS.desktop_3060);

    const row = await screen.findByRole("group", { name: target.model.name });
    fireEvent.click(within(row).getByRole("button", { name: en.views.models.retryStop }));

    await waitFor(() => expect(stopRuntime).toHaveBeenCalledWith(17));
    expect(within(row).getByRole("button", { name: en.views.models.retryStop })).toBeEnabled();
  });

  it("keeps a download entry when deleting a duplicate file and shows cleanup warnings", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations[0];
    const downloaded = makeModelsView(recommendations, {
      showAll: true,
      downloadedIds: new Set([target.model.id]),
    });
    downloaded.downloads = [{
      modelId: target.model.id,
      file: target.model.id + ".gguf",
      sizeBytes: target.model.file_size_bytes,
      sha256: "a".repeat(64),
      sourceHost: "huggingface.co",
      sizeOnDiskBytes: target.model.file_size_bytes,
      path: "C:\\models\\old-folder\\model.gguf",
    }];
    const remaining = makeModelsView(recommendations, { showAll: true });
    vi.mocked(listDownloads).mockResolvedValue([{
      id: target.model.id,
      state: { kind: "done" },
      done: target.model.file_size_bytes,
      total: target.model.file_size_bytes,
      bytesPerSec: 0,
      etaSecs: null,
    }]);
    vi.mocked(listModelsView)
      .mockResolvedValueOnce(downloaded)
      .mockResolvedValueOnce(downloaded)
      .mockResolvedValue(remaining);
    vi.mocked(deleteStorageFile).mockResolvedValue({
      downloadRecordRetired: false,
      warning: "Model file was deleted, but its empty folder could not be removed.",
    });
    renderModelsView(PRESETS.desktop_3060);

    const row = await screen.findByRole("group", { name: target.model.name });
    fireEvent.click(within(row).getByRole("button", {
      name: en.views.models.rowActions(target.model.name),
    }));
    fireEvent.click(within(row).getByRole("menuitem", { name: en.views.models.delete }));
    fireEvent.click(await screen.findByRole("button", { name: en.views.models.delete }));

    expect(await screen.findByRole("status")).toHaveTextContent("Model file was deleted");
    await waitFor(() => expect(listModelsView).toHaveBeenCalledTimes(3));
    expect(screen.getByRole("region", { name: en.views.models.downloaded })).toContainElement(
      screen.getByRole("group", { name: target.model.name }),
    );
  });

  it("opens model details from the row overflow menu", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations[0];
    vi.mocked(listModelsView).mockResolvedValue(makeModelsView(recommendations, {
      showAll: true,
    }));
    renderModelsView(PRESETS.desktop_3060);

    const card = await screen.findByRole("group", { name: target.model.name });
    fireEvent.click(within(card).getByRole("button", {
      name: en.views.models.rowActions(target.model.name),
    }));
    fireEvent.click(within(card).getByRole("menuitem", {
      name: en.views.models.details,
    }));

    expect(within(card).getByText(/max context/)).toBeVisible();
  });

  it("restores measurable progress and exposes pause and resume actions", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations.find((item) => item.estimate.fit !== "wont_fit");
    if (!target) throw new Error("Expected a fitting model in the test preset.");
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    const progress: DownloadProgress = {
      id: target.model.id,
      state: { kind: "downloading" },
      done: 1024 ** 2,
      total: 2 * 1024 ** 2,
      bytesPerSec: 512 * 1024,
      etaSecs: 2,
    };
    vi.mocked(listDownloads).mockResolvedValue([progress]);
    let emitProgress: ((next: DownloadProgress) => void) | undefined;
    vi.mocked(listenDownloadProgress).mockImplementation(async (onProgress) => {
      emitProgress = onProgress;
      return () => undefined;
    });
    vi.mocked(pauseDownload).mockImplementation(async (id) => {
      const paused: DownloadProgress = { ...progress, id, state: { kind: "paused" } };
      emitProgress?.(paused);
      return { ...progress, id };
    });
    renderModelsView(PRESETS.desktop_3060);

    const card = await screen.findByRole("group", { name: target.model.name });
    expect(within(card).getByRole("progressbar")).toHaveAttribute("aria-valuenow", "50");
    expect(within(card).getByText(en.views.downloads.percent(50))).toBeInTheDocument();
    expect(within(card).getByText(/Estimated .*\/s/)).toBeInTheDocument();

    fireEvent.click(within(card).getByRole("button", { name: en.views.downloads.pause }));
    await waitFor(() => {
      expect(pauseDownload).toHaveBeenCalledWith(target.model.id);
      expect(within(card).getByRole("button", { name: en.views.downloads.resume })).toBeInTheDocument();
    });
  });

  it("starts a user-selected model download from its recommendation card", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations.find((item) => item.estimate.fit !== "wont_fit");
    if (!target) throw new Error("Expected a fitting model in the test preset.");
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    renderModelsView(PRESETS.desktop_3060);

    const card = await screen.findByRole("group", { name: target.model.name });
    fireEvent.click(within(card).getByRole("button", { name: /Download ·/ }));

    await waitFor(() => {
      expect(startDownload).toHaveBeenCalledWith(
        target.model.id,
        PRESETS.desktop_3060,
        4096,
      );
      expect(within(card).getByRole("button", { name: en.views.downloads.pause })).toBeInTheDocument();
    });
  });

  it("deletes and resets a canceled download, ignoring late progress events", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations.find((item) => item.estimate.fit !== "wont_fit");
    if (!target) throw new Error("Expected a fitting model in the test preset.");
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    let emitProgress: ((next: DownloadProgress) => void) | undefined;
    vi.mocked(listenDownloadProgress).mockImplementation(async (onProgress) => {
      emitProgress = onProgress;
      return () => undefined;
    });
    vi.mocked(cancelDownload).mockImplementation(async (id) => {
      emitProgress?.({
        id,
        state: { kind: "cancelled" },
        done: 512,
        total: 1024,
        bytesPerSec: 0,
        etaSecs: null,
      });
      return {
        id,
        state: { kind: "cancelled" },
        done: 0,
        total: 1024,
        bytesPerSec: 0,
        etaSecs: null,
      };
    });
    renderModelsView(PRESETS.desktop_3060);

    const card = await screen.findByRole("group", { name: target.model.name });
    fireEvent.click(within(card).getByRole("button", { name: /Download ·/ }));
    fireEvent.click(await within(card).findByRole("button", { name: en.views.downloads.cancel }));

    await waitFor(() => {
      expect(cancelDownload).toHaveBeenCalledWith(target.model.id, true);
      expect(within(card).getByRole("button", { name: /Download ·/ })).toBeInTheDocument();
    });
    emitProgress?.({
      id: target.model.id,
      state: { kind: "cancelled" },
      done: 512,
      total: 1024,
      bytesPerSec: 0,
      etaSecs: null,
    });
    expect(within(card).queryByText(en.views.downloads.cancelled)).not.toBeInTheDocument();
    expect(within(card).getByRole("button", { name: /Download ·/ })).toBeInTheDocument();
  });

  it("keeps Cancel available while a download is verifying", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations.find((item) => item.estimate.fit !== "wont_fit");
    if (!target) throw new Error("Expected a fitting model in the test preset.");
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    let emitProgress: ((next: DownloadProgress) => void) | undefined;
    vi.mocked(listenDownloadProgress).mockImplementation(async (onProgress) => {
      emitProgress = onProgress;
      return () => undefined;
    });
    vi.mocked(listDownloads).mockResolvedValue([{
      id: target.model.id,
      state: { kind: "downloading" },
      done: 1024,
      total: 2048,
      bytesPerSec: 0,
      etaSecs: null,
    }]);
    renderModelsView(PRESETS.desktop_3060);

    const card = await screen.findByRole("group", { name: target.model.name });
    await waitFor(() => {
      expect(within(card).getByRole("button", { name: en.views.downloads.pause })).toBeInTheDocument();
    });
    await act(async () => {
      emitProgress?.({
        id: target.model.id,
        state: { kind: "verifying" },
        done: 2048,
        total: 2048,
        bytesPerSec: 0,
        etaSecs: null,
      });
    });

    expect(within(card).queryByRole("button", { name: en.views.downloads.pause })).not.toBeInTheDocument();
    fireEvent.click(within(card).getByRole("button", { name: en.views.downloads.cancel }));
    await waitFor(() => expect(cancelDownload).toHaveBeenCalledWith(target.model.id, true));
  });

  it("resumes a canceled partial download instead of creating a duplicate", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    const target = recommendations.find((item) => item.estimate.fit !== "wont_fit");
    if (!target) throw new Error("Expected a fitting model in the test preset.");
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    vi.mocked(listDownloads).mockResolvedValue([{
      id: target.model.id,
      state: { kind: "cancelled" },
      done: 512,
      total: 1024,
      bytesPerSec: 0,
      etaSecs: null,
    }]);
    renderModelsView(PRESETS.desktop_3060);

    const card = await screen.findByRole("group", { name: target.model.name });
    fireEvent.click(within(card).getByRole("button", { name: en.views.downloads.resume }));

    await waitFor(() => {
      expect(resumeDownload).toHaveBeenCalledWith(target.model.id);
      expect(within(card).getByRole("button", { name: en.views.downloads.pause })).toBeInTheDocument();
    });
  });

  it("does not offer downloads for models marked Won't fit", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096).map((item, index) =>
      index === 0
        ? { ...item, estimate: { ...item.estimate, fit: "wont_fit" as const } }
        : item,
    );
    const target = recommendations[0];
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    window.localStorage.setItem("aangan.models.showWontFit", "true");
    renderModelsView(PRESETS.desktop_3060);

    const card = await screen.findByRole("group", { name: target.model.name });
    expect(within(card).queryByRole("button", { name: /Download ·/ })).not.toBeInTheDocument();
  });

  it("shows a relaxed notice when the selector includes slower recommendations", async () => {
    const recommendations = rankModels(PRESETS.laptop8_cpu, MODELS, 4096).map((item) => ({
      ...item,
      estimate: { ...item.estimate, fit: "slow" as const },
    }));
    vi.mocked(listModelsView).mockResolvedValue(
      makeModelsView(recommendations, { relaxed: true }),
    );
    renderModelsView(PRESETS.laptop8_cpu);

    expect(await screen.findByRole("status")).toHaveTextContent(en.views.models.relaxed);
    expect(await screen.findByText(recommendations[0].model.name)).toBeInTheDocument();
  });

  it("persists the Show all toggle and reveals every catalog model", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    renderModelsView(PRESETS.desktop_3060);

    fireEvent.click(await screen.findByRole("button", { name: en.views.models.showAll(recommendations.length - 6) }));

    expect(await screen.findByRole("heading", { name: en.views.models.otherModels })).toBeInTheDocument();
    expect(window.localStorage.getItem("aangan.models.showAll")).toBe("true");
    expect(listModelsView).toHaveBeenLastCalledWith(PRESETS.desktop_3060, true);
  });

  it("renders a retry action after recommendation failure", async () => {
    vi.mocked(recommendModels)
      .mockRejectedValueOnce(new Error("ranking failed"))
      .mockResolvedValueOnce(rankModels(PRESETS.desktop_3060, MODELS, 4096));
    renderModelsView(PRESETS.desktop_3060);

    expect(await screen.findByText(en.views.models.loadErrorTitle)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.models.retry }));
    expect(await screen.findByText("Qwen2.5 7B Instruct")).toBeInTheDocument();
    expect(recommendModels).toHaveBeenCalledTimes(2);
  });

  it("keeps catalog models visible when no families are subscribed", async () => {
    vi.mocked(getCatalogInfo).mockResolvedValue({
      generated_at: "2026-10-21T13:30:00Z",
      families: ["qwen2.5"],
      subscribed_families: [],
      refresh_catalog_always_allowed: false,
      warning: null,
      signature_verified: false,
    });
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    renderModelsView(PRESETS.desktop_3060);

    expect(await screen.findByText("Qwen2.5 7B Instruct")).toBeInTheDocument();
  });

  it("labels catalog models that require gated access", async () => {
    const recommendations = rankModels(PRESETS.desktop_3060, MODELS, 4096);
    recommendations[0].model.tags.push("gated");
    vi.mocked(recommendModels).mockResolvedValue(recommendations);
    renderModelsView(PRESETS.desktop_3060);

    expect(await screen.findByText(en.views.models.gated)).toBeInTheDocument();
  });

  it("asks for consent before refreshing and supports a one-time refresh", async () => {
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    renderModelsView(PRESETS.desktop_3060);

    fireEvent.click(await screen.findByRole("button", { name: en.views.models.refreshCatalog }));
    expect(await screen.findByText(en.views.models.refreshConsentBody)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.models.refreshOnce }));

    expect(await screen.findByText(en.views.models.refreshUpToDate)).toBeInTheDocument();
    expect(refreshCatalog).toHaveBeenCalledWith(true);
    expect(setCatalogRefreshConsent).not.toHaveBeenCalled();
  });

  it("persists the always-allow choice before refreshing", async () => {
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    renderModelsView(PRESETS.desktop_3060);

    fireEvent.click(await screen.findByRole("button", { name: en.views.models.refreshCatalog }));
    fireEvent.click(await screen.findByRole("button", { name: en.views.models.alwaysAllowRefresh }));

    await waitFor(() => {
      expect(setCatalogRefreshConsent).toHaveBeenCalledWith(true);
      expect(refreshCatalog).toHaveBeenCalledWith(false);
    });
  });

  it("surfaces refresh network failures", async () => {
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    vi.mocked(refreshCatalog).mockRejectedValueOnce(new Error("network unavailable"));
    renderModelsView(PRESETS.desktop_3060);

    fireEvent.click(await screen.findByRole("button", { name: en.views.models.refreshCatalog }));
    fireEvent.click(screen.getByRole("button", { name: en.views.models.refreshOnce }));
    expect(
      await screen.findByText(en.views.models.refreshFailed("network unavailable")),
    ).toBeInTheDocument();
  });

  it("shows Offline mode refresh failures in a toast", async () => {
    const message = "Offline mode is on. Turn it off in Settings to use the network.";
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    vi.mocked(refreshCatalog).mockRejectedValueOnce(new Error(message));
    renderModelsView(PRESETS.desktop_3060);

    fireEvent.click(await screen.findByRole("button", { name: en.views.models.refreshCatalog }));
    fireEvent.click(screen.getByRole("button", { name: en.views.models.refreshOnce }));

    expect(await screen.findByRole("status")).toHaveTextContent(message);
    expect(screen.queryByText(en.views.models.refreshFailed(message))).not.toBeInTheDocument();
  });

  it.each([
    ["catalog_signature:untrusted", en.views.models.signatureUntrusted],
    ["catalog_signature:malformed", en.views.models.signatureMalformed],
  ])("shows signature verification failures in a toast", async (error, message) => {
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    vi.mocked(refreshCatalog).mockRejectedValueOnce(new Error(error));
    renderModelsView(PRESETS.desktop_3060);

    fireEvent.click(await screen.findByRole("button", { name: en.views.models.refreshCatalog }));
    fireEvent.click(screen.getByRole("button", { name: en.views.models.refreshOnce }));

    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent(message);
  });

  it("keeps refresh success visible if catalog status cannot reload", async () => {
    const catalogInfo = {
      generated_at: "2026-10-21T13:30:00Z",
      families: ["qwen2.5"],
      subscribed_families: ["qwen2.5"],
      refresh_catalog_always_allowed: false,
      warning: null,
      signature_verified: false,
    };
    vi.mocked(getCatalogInfo)
      .mockResolvedValueOnce(catalogInfo)
      .mockRejectedValueOnce(new Error("settings unavailable"));
    vi.mocked(recommendModels).mockResolvedValue(
      rankModels(PRESETS.desktop_3060, MODELS, 4096),
    );
    renderModelsView(PRESETS.desktop_3060);

    fireEvent.click(await screen.findByRole("button", { name: en.views.models.refreshCatalog }));
    fireEvent.click(screen.getByRole("button", { name: en.views.models.refreshOnce }));

    expect(await screen.findByText(en.views.models.refreshUpToDate)).toBeInTheDocument();
    expect(
      await screen.findByText(en.views.models.catalogWarning("settings unavailable")),
    ).toBeInTheDocument();
  });
});

describe("RuntimeRunCard", () => {
  it("waits for context initialization before enabling Start and starts with saved context", async () => {
    let resolveTable: ((table: Array<{ ctx: number; kv_bytes: number; total_bytes: number; fit: "good"; est_tok_s: number }>) => void) | undefined;
    vi.mocked(contextTable).mockImplementation(() => new Promise((resolve) => {
      resolveTable = resolve;
    }));
    vi.mocked(getModelContext).mockResolvedValue(2048);
    vi.mocked(listDownloads).mockResolvedValue([{
      id: "model",
      state: { kind: "done" },
      done: 1024,
      total: 1024,
      bytesPerSec: 0,
      etaSecs: null,
    }]);
    vi.mocked(listRuntimes).mockResolvedValue({
      generatedAt: "2026-10-21T13:30:00Z",
      signatureVerified: false,
      warning: null,
      updateStatus: null,
      defaultRuntime: {
        runtimeId: "llama.cpp",
        version: "1",
        variant: "cpu",
      },
      runtimes: [{
        id: "llama.cpp",
        displayName: "llama.cpp",
        version: "1",
        license: "MIT",
        homepage: "",
        recommendedVariant: "cpu",
        recommendationReason: "",
        variants: [],
        installed: [{
          runtimeId: "llama.cpp",
          version: "1",
          variant: "cpu",
          path: "runtime",
          sizeBytes: 1,
          isDefault: true,
        }],
      }],
    });

    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );

    expect(await screen.findByRole("button", { name: "Start" })).toBeDisabled();
    await act(async () => {
      resolveTable?.([
        { ctx: 2048, kv_bytes: 1024 ** 2, total_bytes: 1024 ** 3, fit: "good", est_tok_s: 20 },
        { ctx: 4096, kv_bytes: 2 * 1024 ** 2, total_bytes: 2 * 1024 ** 3, fit: "good", est_tok_s: 18 },
      ]);
      await Promise.resolve();
    });

    const start = await screen.findByRole("button", { name: "Start" });
    expect(start).toBeEnabled();
    fireEvent.click(start);
    await waitFor(() => expect(startRuntime).toHaveBeenCalledWith("model", 2048));
  });

  it("persists slider selection and does not offer restart for another running model", async () => {
    vi.mocked(getModelContext).mockResolvedValue(2048);
    vi.mocked(getRuntimeStatus).mockResolvedValue({
      state: { kind: "ready" },
      port: 4242,
      apiKeyVisible: true,
      modelId: "model-a",
      sessionId: 7,
      ctx: 4096,
    });

    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model-b" context={4096} />
      </DownloadsProvider>,
    );

    fireEvent.click(await screen.findByText("Advanced"));
    const slider = await screen.findByRole("slider", { name: "Context length" });
    fireEvent.change(slider, { target: { value: "1" } });
    await waitFor(() => expect(setModelContext).toHaveBeenCalledWith("model-b", 4096));
    expect(screen.queryByRole("button", { name: "Restart to apply" })).not.toBeInTheDocument();
  });

  it("restarts the same model with the selected context after stop resolves", async () => {
    vi.mocked(getModelContext).mockResolvedValue(8192);
    vi.mocked(contextTable).mockResolvedValue([
      { ctx: 2048, kv_bytes: 1024 ** 2, total_bytes: 1024 ** 3, fit: "good", est_tok_s: 20 },
      { ctx: 4096, kv_bytes: 2 * 1024 ** 2, total_bytes: 2 * 1024 ** 3, fit: "good", est_tok_s: 18 },
      { ctx: 8192, kv_bytes: 4 * 1024 ** 2, total_bytes: 4 * 1024 ** 3, fit: "good", est_tok_s: 16 },
    ]);
    vi.mocked(getRuntimeStatus).mockResolvedValue({
      state: { kind: "ready" },
      port: 4242,
      apiKeyVisible: true,
      modelId: "model",
      sessionId: 7,
      ctx: 4096,
    });
    vi.mocked(stopRuntime).mockResolvedValue({
      state: { kind: "stopped" },
      port: null,
      apiKeyVisible: false,
      modelId: null,
      sessionId: null,
      ctx: null,
    });
    vi.mocked(startRuntime).mockResolvedValue({
      state: { kind: "starting" },
      port: 4242,
      apiKeyVisible: false,
      modelId: "model",
      sessionId: 8,
      ctx: 8192,
    });

    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );

    const restart = await screen.findByRole("button", { name: "Restart to apply" });
    fireEvent.click(restart);
    await waitFor(() => expect(stopRuntime).toHaveBeenCalledWith(7));
    await waitFor(() => expect(startRuntime).toHaveBeenCalledWith("model", 8192));
  });

  it("stops before restarting the same model and does not start after stop rejects", async () => {
    vi.mocked(getModelContext).mockResolvedValue(8192);
    vi.mocked(contextTable).mockResolvedValue([
      { ctx: 2048, kv_bytes: 1024 ** 2, total_bytes: 1024 ** 3, fit: "good", est_tok_s: 20 },
      { ctx: 4096, kv_bytes: 2 * 1024 ** 2, total_bytes: 2 * 1024 ** 3, fit: "good", est_tok_s: 18 },
      { ctx: 8192, kv_bytes: 4 * 1024 ** 2, total_bytes: 4 * 1024 ** 3, fit: "good", est_tok_s: 16 },
    ]);
    vi.mocked(getRuntimeStatus).mockResolvedValue({
      state: { kind: "ready" },
      port: 4242,
      apiKeyVisible: true,
      modelId: "model",
      sessionId: 7,
      ctx: 4096,
    });
    vi.mocked(stopRuntime).mockRejectedValueOnce(new Error("stop failed"));

    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );

    const restart = await screen.findByRole("button", { name: "Restart to apply" });
    fireEvent.click(restart);
    await waitFor(() => expect(stopRuntime).toHaveBeenCalledWith(7));
    expect(startRuntime).not.toHaveBeenCalled();
  });
  it("shows a retryable error when the runtime catalog cannot be loaded", async () => {
    vi.mocked(listRuntimes).mockRejectedValueOnce(new Error("catalog unavailable"));
    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );

    expect(await screen.findByRole("alert")).toHaveTextContent(
      en.views.models.runtimeCatalogLoadFailed("catalog unavailable"),
    );
    expect(screen.queryByText(/No runtime is installed/)).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: en.views.models.retry }));

    expect(await screen.findByText(/No runtime is installed/)).toBeInTheDocument();
  });

  it("requires the selected default runtime to be installed before enabling Start", async () => {
    vi.mocked(listDownloads).mockResolvedValue([{
      id: "model",
      state: { kind: "done" },
      done: 1024,
      total: 1024,
      bytesPerSec: 0,
      etaSecs: null,
    }]);
    vi.mocked(listRuntimes).mockResolvedValueOnce({
      generatedAt: "2026-10-21T13:30:00Z",
      signatureVerified: false,
      warning: null,
      updateStatus: null,
      defaultRuntime: null,
      runtimes: [{
        id: "llama.cpp",
        displayName: "llama.cpp",
        version: "1",
        license: "MIT",
        homepage: "",
        recommendedVariant: null,
        recommendationReason: "",
        variants: [],
        installed: [{
          runtimeId: "llama.cpp",
          version: "1",
          variant: "cpu",
          path: "runtime",
          sizeBytes: 1,
          isDefault: false,
        }],
      }],
    });
    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );

    expect(await screen.findByText(en.views.models.selectDefaultRuntime)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
  });

  it("does not let a delayed status snapshot replace a newer state event", async () => {
    let resolveSnapshot: ((status: RuntimeStatus) => void) | undefined;
    let emitState: ((status: RuntimeStatus) => void) | undefined;
    vi.mocked(getRuntimeStatus).mockImplementation(() => new Promise((resolve) => {
      resolveSnapshot = resolve;
    }));
    vi.mocked(listenRuntimeState).mockImplementation(async (onState) => {
      emitState = onState;
      return () => undefined;
    });
    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );
    await waitFor(() => expect(getRuntimeStatus).toHaveBeenCalled());

    act(() => emitState?.({
      state: { kind: "ready" },
      port: 4242,
      apiKeyVisible: true,
    }));
    await act(async () => {
      resolveSnapshot?.({
        state: { kind: "starting" },
        port: 4242,
        apiKeyVisible: false,
      });
      await Promise.resolve();
    });

    expect(screen.getByText("Running on this PC only")).toBeInTheDocument();
  });

  it("unlistens event handlers that finish registering after unmount", async () => {
    let resolveState: ((unlisten: () => void) => void) | undefined;
    let resolveLogs: ((unlisten: () => void) => void) | undefined;
    vi.mocked(listenRuntimeState).mockImplementation(() => new Promise((resolve) => {
      resolveState = resolve;
    }));
    vi.mocked(listenRuntimeLogs).mockImplementation(() => new Promise((resolve) => {
      resolveLogs = resolve;
    }));

    const { unmount } = render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );
    await waitFor(() => {
      expect(resolveState).toBeDefined();
      expect(resolveLogs).toBeDefined();
    });

    const unlistenState = vi.fn();
    const unlistenLogs = vi.fn();
    await act(async () => {
      unmount();
      resolveState?.(unlistenState);
      resolveLogs?.(unlistenLogs);
      await Promise.resolve();
    });

    expect(unlistenState).toHaveBeenCalledOnce();
    expect(unlistenLogs).toHaveBeenCalledOnce();
  });

  it("cleans up a successful listener when the other registration fails", async () => {
    const unlistenState = vi.fn();
    vi.mocked(listenRuntimeState).mockResolvedValue(unlistenState);
    vi.mocked(listenRuntimeLogs).mockRejectedValue(new Error("log listener unavailable"));

    const { unmount } = render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );

    expect(await screen.findByText("log listener unavailable")).toBeInTheDocument();
    unmount();
    expect(unlistenState).toHaveBeenCalledOnce();
  });

  it("keeps received logs while auto-scroll is paused and copies them", async () => {
    let emitLog: ((entry: RuntimeLogEntry) => void) | undefined;
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    vi.mocked(listenRuntimeLogs).mockImplementation(async (onLog) => {
      emitLog = onLog;
      return () => undefined;
    });
    const { container } = render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );

    fireEvent.click(screen.getByText("Logs"));
    const pauseButton = await screen.findByRole("button", { name: "Pause auto-scroll" });
    await waitFor(() => expect(emitLog).toBeDefined());
    const logPane = container.querySelector("pre");
    if (!logPane) throw new Error("Runtime log pane was not rendered.");
    Object.defineProperty(logPane, "scrollHeight", { configurable: true, value: 1000 });

    fireEvent.click(pauseButton);
    expect(screen.getByRole("button", { name: "Resume auto-scroll" })).toBeInTheDocument();
    logPane.scrollTop = 0;
    act(() => emitLog?.({ sequence: 1, line: "received while paused" }));
    expect(logPane).toHaveTextContent("received while paused");
    expect(logPane.scrollTop).toBe(0);

    fireEvent.click(screen.getByRole("button", { name: "Resume auto-scroll" }));
    expect(logPane.scrollTop).toBe(1000);
    act(() => emitLog?.({ sequence: 2, line: "received after resume" }));
    expect(logPane).toHaveTextContent("received while paused");
    expect(logPane).toHaveTextContent("received after resume");

    fireEvent.click(screen.getByRole("button", { name: "Copy" }));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("received while paused\nreceived after resume");
    });
  });

  it("reconciles live logs with a delayed snapshot without duplicates", async () => {
    let resolveSnapshot: ((entries: RuntimeLogEntry[]) => void) | undefined;
    let emitLog: ((entry: RuntimeLogEntry) => void) | undefined;
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    vi.mocked(getRuntimeLogs).mockImplementation(() => new Promise((resolve) => {
      resolveSnapshot = resolve;
    }));
    vi.mocked(listenRuntimeLogs).mockImplementation(async (onLog) => {
      emitLog = onLog;
      return () => undefined;
    });
    const { container } = render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );
    await waitFor(() => expect(resolveSnapshot).toBeDefined());

    act(() => emitLog?.({ sequence: 2, line: "second" }));
    await act(async () => {
      resolveSnapshot?.([
        { sequence: 1, line: "first" },
        { sequence: 2, line: "second" },
      ]);
      await Promise.resolve();
    });
    fireEvent.click(screen.getByText("Logs"));

    const logPane = container.querySelector("pre");
    if (!logPane) throw new Error("Runtime log pane was not rendered.");
    expect(logPane.textContent).toBe("first\nsecond");
    fireEvent.click(screen.getByRole("button", { name: "Copy" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("first\nsecond"));
  });

  it("does not restore a delayed log snapshot after clearing logs", async () => {
    let resolveSnapshot: ((entries: RuntimeLogEntry[]) => void) | undefined;
    vi.mocked(getRuntimeLogs).mockImplementation(() => new Promise((resolve) => {
      resolveSnapshot = resolve;
    }));
    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );
    await waitFor(() => expect(resolveSnapshot).toBeDefined());

    fireEvent.click(screen.getByText("Logs"));
    fireEvent.click(screen.getByRole("button", { name: "Clear" }));
    await act(async () => {
      resolveSnapshot?.([{ sequence: 1, line: "cleared log" }]);
      await Promise.resolve();
    });

    const logPane = document.querySelector("pre");
    if (!logPane) throw new Error("Runtime log pane was not rendered.");
    expect(logPane).toBeEmptyDOMElement();
    expect(clearRuntimeLogs).toHaveBeenCalledOnce();
  });

  it("renders a failed-state event with the serialized exit code", async () => {
    let emitState: ((status: RuntimeStatus) => void) | undefined;
    vi.mocked(listenRuntimeState).mockImplementation(async (onState) => {
      emitState = onState;
      return () => undefined;
    });
    render(
      <DownloadsProvider>
        <RuntimeRunCard modelId="model" context={4096} />
      </DownloadsProvider>,
    );
    await waitFor(() => expect(emitState).toBeDefined());

    act(() => {
      emitState?.({
        state: { kind: "failed", exitCode: 23, lastLines: ["server exited"] },
        port: null,
        apiKeyVisible: false,
      });
    });

    expect(await screen.findByRole("alert")).toHaveTextContent("llama-server failed (exit code 23).");
  });
});

describe("ScanView", () => {
  it("shows the empty state without a profile and the scanning state while probing", () => {
    const onRescan = vi.fn();
    const { rerender } = render(
      <ToastProvider>
        <ScanView profile={null} scanning={false} scanError={false} onRescan={onRescan} />
      </ToastProvider>,
    );
    expect(screen.getByText(en.views.scan.empty)).toBeInTheDocument();

    rerender(
      <ToastProvider>
        <ScanView profile={PRESETS.desktop_3060} scanning scanError onRescan={onRescan} />
      </ToastProvider>,
    );
    expect(screen.getByLabelText(en.views.scan.scanning)).toHaveAttribute(
      "aria-busy",
      "true",
    );
    expect(screen.getByText(en.views.scan.scanFailed)).toBeInTheDocument();
  });

  it("renders CPU, integrated GPU, memory, storage and measurement details", () => {
    render(
      <ToastProvider>
        <ScanView
          profile={PRESETS.laptop16_igpu}
          scanning={false}
          scanError={false}
          onRescan={vi.fn()}
        />
      </ToastProvider>,
    );

    expect(screen.getByText(en.views.scan.integratedAlertTitle)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.integratedAlert)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.cpu.avx2)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.integrated)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.notUsedForModels)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.memory.measured)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.storage.title)).toBeInTheDocument();
  });

  it("lists integrated and discrete adapters and suppresses the integrated-only alert", () => {
    const profile = structuredClone(PRESETS.desktop_3060);
    profile.gpus.unshift(structuredClone(PRESETS.laptop16_igpu.gpus[0]));
    renderScanView(profile);

    expect(screen.getByText("Intel Iris Xe Graphics")).toBeInTheDocument();
    expect(screen.getByText("NVIDIA GeForce RTX 3060")).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.vendors.intel)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.vendors.nvidia)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.integrated)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.discrete)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.usedForModels)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.notUsedForModels)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.sharedVram)).toBeInTheDocument();
    expect(screen.getByText(en.views.scan.gpu.vram)).toBeInTheDocument();
    expect(screen.queryByText(en.views.scan.integratedAlert)).not.toBeInTheDocument();
  });

  it("does not show the built-in graphics alert when no adapter is detected", () => {
    renderScanView(PRESETS.laptop8_cpu);

    expect(screen.queryByText(en.views.scan.integratedAlert)).not.toBeInTheDocument();
  });

  it("shows success feedback after copy and saving the report", async () => {
    vi.mocked(copyHardwareReport).mockResolvedValue();
    vi.mocked(saveHardwareReport).mockResolvedValue("C:\\reports\\report.json");
    renderScanView();
    fireEvent.click(screen.getByRole("button", { name: en.views.scan.copyJson }));
    await waitFor(() =>
      expect(copyHardwareReport).toHaveBeenCalledWith(JSON.stringify(PRESETS.laptop8_cpu, null, 2)),
    );
    expect(await screen.findByText(en.views.scan.reportCopied)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.scan.saveFile }));
    expect(await screen.findByText(en.views.scan.reportSaved("C:\\reports\\report.json"))).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.scan.showInFolder }));
    await waitFor(() => expect(revealItemInDir).toHaveBeenCalledWith("C:\\reports\\report.json"));
  });

  it("shows an error toast when saving or copying fails", async () => {
    vi.mocked(copyHardwareReport).mockRejectedValue(new Error("clipboard unavailable"));
    vi.mocked(saveHardwareReport).mockRejectedValue(new Error("disk full"));
    renderScanView();

    fireEvent.click(screen.getByRole("button", { name: en.views.scan.copyJson }));
    expect(await screen.findByText(en.views.scan.copyReportFailed("clipboard unavailable"))).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.scan.saveFile }));
    expect(await screen.findByText(en.views.scan.saveFailed("disk full"))).toBeInTheDocument();
  });

  it("shows no save toast when the dialog is cancelled", async () => {
    vi.mocked(saveHardwareReport).mockResolvedValue(null);
    renderScanView();

    fireEvent.click(screen.getByRole("button", { name: en.views.scan.saveFile }));
    await waitFor(() => expect(saveHardwareReport).toHaveBeenCalled());
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });
});

describe("DownloadsDrawer", () => {
  it("shows active progress, a folder destination, and the active-count badge", async () => {
    vi.mocked(listDownloads).mockResolvedValue([{
      id: "qwen2.5-0.5b-instruct-q4_k_m",
      state: { kind: "downloading" },
      done: 1024,
      total: 2048,
      bytesPerSec: 512,
      etaSecs: 2,
    }]);
    const { unmount } = render(
      <DownloadsProvider>
        <DownloadsButton onClick={vi.fn()} />
      </DownloadsProvider>,
    );
    expect(await screen.findByRole("button", {
      name: `Downloads, ${en.views.downloads.activeCount(1)}`,
    })).toBeInTheDocument();
    unmount();

    render(
      <DownloadsProvider>
        <ToastProvider>
          <DownloadsDrawer
            open
            onOpenChange={vi.fn()}
            profile={PRESETS.desktop_3060}
          />
        </ToastProvider>
      </DownloadsProvider>,
    );

    expect(screen.getByRole("dialog").className).toContain("content-start");
    expect(await screen.findByText(en.views.downloads.savedTo("C:\\models"))).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "50");
    fireEvent.click(screen.getByRole("button", { name: en.views.downloads.openFolder }));
    await waitFor(() => expect(openModelFolder).toHaveBeenCalled());
  });
});

describe("SettingsView and FirstRunWizard", () => {
  it("changes the model folder through the native folder picker", async () => {
    vi.mocked(chooseModelFolder).mockResolvedValue("C:\\LocalModels");
    vi.mocked(setModelFolder).mockResolvedValue("C:\\LocalModels");
    vi.mocked(getStorageInfo)
      .mockResolvedValueOnce({
        modelFolder: "C:\\models",
        modelFiles: [],
        incompleteDownloads: [],
        runtimeInstalls: [],
        catalogCacheBytes: 0,
        totalBytes: 0,
        chatConversationCount: 0,
        chatFileSizeBytes: 0,
      })
      .mockResolvedValueOnce({
        modelFolder: "C:\\LocalModels",
        modelFiles: [{
          path: "C:\\LocalModels\\small.gguf",
          name: "small.gguf",
          sizeBytes: 1024,
          modelId: "small-model",
        }],
        incompleteDownloads: [],
        runtimeInstalls: [],
        catalogCacheBytes: 0,
        totalBytes: 1024,
        chatConversationCount: 0,
        chatFileSizeBytes: 0,
      });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    fireEvent.click(await screen.findByRole("button", { name: en.views.settings.storage.chooseFolder }));
    expect(await screen.findByText("C:\\LocalModels")).toBeInTheDocument();
    expect(await screen.findByText("small.gguf")).toBeInTheDocument();
    expect(setModelFolder).toHaveBeenCalledWith("C:\\LocalModels");
    expect(getStorageInfo).toHaveBeenCalledTimes(2);
  });

  it("retries loading storage after an initial error", async () => {
    vi.mocked(getStorageInfo)
      .mockRejectedValueOnce(new Error("storage unavailable"))
      .mockResolvedValueOnce({
        modelFolder: "C:\\recovered",
        modelFiles: [],
        incompleteDownloads: [],
        runtimeInstalls: [],
        catalogCacheBytes: 0,
        totalBytes: 0,
        chatConversationCount: 0,
        chatFileSizeBytes: 0,
      });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      en.views.settings.storage.loadFailed("storage unavailable"),
    );
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.storage.retry }));

    expect(await screen.findByText("C:\\recovered")).toBeInTheDocument();
    expect(getStorageInfo).toHaveBeenCalledTimes(2);
  });

  it("refreshes storage inventory after a model download completes", async () => {
    vi.mocked(getStorageInfo)
      .mockResolvedValueOnce({
        modelFolder: "C:\\models",
        modelFiles: [],
        incompleteDownloads: [],
        runtimeInstalls: [],
        catalogCacheBytes: 0,
        totalBytes: 0,
        chatConversationCount: 0,
        chatFileSizeBytes: 0,
      })
      .mockResolvedValueOnce({
        modelFolder: "C:\\models",
        modelFiles: [{
          path: "C:\\models\\family\\small.gguf",
          name: "small.gguf",
          sizeBytes: 1024,
          modelId: "small-model",
        }],
        incompleteDownloads: [],
        runtimeInstalls: [],
        catalogCacheBytes: 0,
        totalBytes: 1024,
        chatConversationCount: 0,
        chatFileSizeBytes: 0,
      });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(await screen.findByText(en.views.settings.storage.emptyModels)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.storage.refresh }));

    expect(await screen.findByText("C:\\models\\family\\small.gguf")).toBeInTheDocument();
    expect(getStorageInfo).toHaveBeenCalledTimes(2);
  });

  it("ignores an outdated storage refresh after changing folders", async () => {
    const originalInfo: StorageInfo = {
      modelFolder: "C:\\models",
      modelFiles: [{
        path: "C:\\models\\small.gguf",
        name: "small.gguf",
        sizeBytes: 1024,
        modelId: "small-model",
      }],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 1024,
      chatConversationCount: 0,
      chatFileSizeBytes: 0,
    };
    const updatedInfo: StorageInfo = {
      modelFolder: "C:\\LocalModels",
      modelFiles: [{
        path: "C:\\LocalModels\\new.gguf",
        name: "new.gguf",
        sizeBytes: 2048,
        modelId: "new-model",
      }],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 2048,
      chatConversationCount: 0,
      chatFileSizeBytes: 0,
    };
    let resolveStaleInfo: ((info: StorageInfo) => void) | undefined;
    vi.mocked(getStorageInfo)
      .mockResolvedValueOnce(originalInfo)
      .mockImplementationOnce(() => new Promise((resolve) => {
        resolveStaleInfo = resolve;
      }))
      .mockResolvedValueOnce(updatedInfo);
    vi.mocked(chooseModelFolder).mockResolvedValue("C:\\LocalModels");
    render(<ToastProvider><SettingsView /></ToastProvider>);

    fireEvent.click(await screen.findByRole("button", { name: en.views.settings.storage.delete }));
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.storage.confirmDelete }));
    await waitFor(() => expect(resolveStaleInfo).toBeDefined());

    fireEvent.click(screen.getByRole("button", { name: en.views.settings.storage.chooseFolder }));
    expect(await screen.findByText("new.gguf")).toBeInTheDocument();
    expect(screen.getByText("C:\\LocalModels")).toBeInTheDocument();
    resolveStaleInfo?.(originalInfo);
    await waitFor(() => expect(getStorageInfo).toHaveBeenCalledTimes(3));
    expect(screen.getByText("C:\\LocalModels")).toBeInTheDocument();
    expect(screen.queryByText("C:\\models")).not.toBeInTheDocument();
  });

  it("confirms storage deletion and removes the download from the shared list", async () => {
    vi.mocked(getStorageInfo).mockResolvedValue({
      modelFolder: "C:\\models",
      modelFiles: [
        {
          path: "C:\\models\\family-a\\small.gguf",
          name: "small.gguf",
          sizeBytes: 1024,
          modelId: "small-model-a",
        },
        {
          path: "C:\\models\\family-b\\small.gguf",
          name: "small.gguf",
          sizeBytes: 2048,
          modelId: "small-model-b",
        },
      ],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 3072,
      chatConversationCount: 0,
      chatFileSizeBytes: 0,
    });
    const onDownloadDeleted = vi.fn();
    render(<ToastProvider><SettingsView onDownloadDeleted={onDownloadDeleted} /></ToastProvider>);

    const firstPath = await screen.findByText("C:\\models\\family-a\\small.gguf");
    expect(screen.getByText("C:\\models\\family-b\\small.gguf")).toBeInTheDocument();
    const firstFileRow = firstPath.closest("li");
    if (!firstFileRow) throw new Error("Expected the first Storage file row.");
    fireEvent.click(within(firstFileRow).getByRole("button", { name: en.views.settings.storage.delete }));
    expect(await screen.findByText(en.views.settings.storage.deleteDescription(
      "small.gguf",
      "C:\\models\\family-a\\small.gguf",
    ))).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.storage.confirmDelete }));

    await waitFor(() => {
      expect(deleteStorageFile).toHaveBeenCalledWith(
        "C:\\models\\family-a\\small.gguf",
        "small-model-a",
      );
      expect(onDownloadDeleted).toHaveBeenCalledWith("small-model-a");
    });
  });

  it("confirms deleting every saved chat and refreshes the storage count", async () => {
    const info: StorageInfo = {
      modelFolder: "C:\\models",
      modelFiles: [],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 0,
      chatConversationCount: 2,
      chatFileSizeBytes: 2048,
    };
    vi.mocked(getStorageInfo)
      .mockResolvedValueOnce(info)
      .mockResolvedValueOnce({ ...info, chatConversationCount: 0, chatFileSizeBytes: 512 });
    vi.mocked(deleteAllChats).mockResolvedValue();
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(await screen.findByText(/^Chats: 2 conversations,/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.storage.deleteAllChats }));
    expect(await screen.findByText(en.views.settings.storage.deleteAllChatsDescription)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", {
      name: en.views.settings.storage.confirmDeleteAllChats,
    }));

    await waitFor(() => {
      expect(deleteAllChats).toHaveBeenCalledOnce();
      expect(screen.getByText(/^Chats: 0 conversations,/)).toBeInTheDocument();
    });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("shows a storage error when deleting all chats fails", async () => {
    vi.mocked(getStorageInfo).mockResolvedValue({
      modelFolder: "C:\\models",
      modelFiles: [],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 0,
      chatConversationCount: 1,
      chatFileSizeBytes: 4096,
    });
    vi.mocked(deleteAllChats).mockRejectedValueOnce(new Error("database locked"));
    render(<ToastProvider><SettingsView /></ToastProvider>);

    fireEvent.click(await screen.findByRole("button", {
      name: en.views.settings.storage.deleteAllChats,
    }));
    fireEvent.click(screen.getByRole("button", {
      name: en.views.settings.storage.confirmDeleteAllChats,
    }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      en.views.settings.storage.deleteAllChatsFailed("database locked"),
    );
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });

  it("refreshes chat inventory after deletion cleanup fails after the rows were removed", async () => {
    const info: StorageInfo = {
      modelFolder: "C:\\models",
      modelFiles: [],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 0,
      chatConversationCount: 1,
      chatFileSizeBytes: 4096,
    };
    vi.mocked(getStorageInfo)
      .mockResolvedValueOnce(info)
      .mockResolvedValueOnce({ ...info, chatConversationCount: 0, chatFileSizeBytes: 512 });
    vi.mocked(deleteAllChats).mockRejectedValueOnce(new Error("VACUUM failed"));
    render(<ToastProvider><SettingsView /></ToastProvider>);

    fireEvent.click(await screen.findByRole("button", {
      name: en.views.settings.storage.deleteAllChats,
    }));
    fireEvent.click(screen.getByRole("button", {
      name: en.views.settings.storage.confirmDeleteAllChats,
    }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      en.views.settings.storage.deleteAllChatsFailed("VACUUM failed"),
    );
    expect(await screen.findByText(/^Chats: 0 conversations,/)).toBeInTheDocument();
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(screen.getByRole("button", {
      name: en.views.settings.storage.confirmDeleteAllChats,
    })).toBeEnabled();
  });

  it("offers chat storage retry and explicit reset when the database is unavailable", async () => {
    vi.mocked(getStorageInfo).mockResolvedValue({
      modelFolder: "C:\\models",
      modelFiles: [],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 0,
      chatConversationCount: 0,
      chatFileSizeBytes: 0,
      chatStorageError: "database is corrupt",
    });
    vi.mocked(retryChatStorage).mockResolvedValue();
    vi.mocked(resetChatStorage).mockResolvedValue();
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      en.views.settings.storage.chatStorageFailed("database is corrupt"),
    );
    fireEvent.click(screen.getByRole("button", {
      name: en.views.settings.storage.retryChatStorage,
    }));
    await waitFor(() => expect(retryChatStorage).toHaveBeenCalledOnce());

    fireEvent.click(screen.getByRole("button", {
      name: en.views.settings.storage.resetChatStorage,
    }));
    expect(await screen.findByText(en.views.settings.storage.resetChatStorageDescription))
      .toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", {
      name: en.views.settings.storage.confirmResetChatStorage,
    }));
    await waitFor(() => expect(resetChatStorage).toHaveBeenCalledOnce());
  });

  it("keeps the shared download when deleting a Storage copy that did not retire its record", async () => {
    vi.mocked(getStorageInfo).mockResolvedValue({
      modelFolder: "C:\\models",
      modelFiles: [{
        path: "C:\\models\\family-a\\small.gguf",
        name: "small.gguf",
        sizeBytes: 1024,
        modelId: "small-model-a",
      }],
      incompleteDownloads: [],
      runtimeInstalls: [],
      catalogCacheBytes: 0,
      totalBytes: 1024,
      chatConversationCount: 0,
      chatFileSizeBytes: 0,
    });
    vi.mocked(deleteStorageFile).mockResolvedValueOnce({
      downloadRecordRetired: false,
      warning: null,
    });
    const onDownloadDeleted = vi.fn();
    render(<ToastProvider><SettingsView onDownloadDeleted={onDownloadDeleted} /></ToastProvider>);

    const filePath = await screen.findByText("C:\\models\\family-a\\small.gguf");
    const fileRow = filePath.closest("li");
    if (!fileRow) throw new Error("Expected the Storage file row.");
    fireEvent.click(within(fileRow).getByRole("button", { name: en.views.settings.storage.delete }));
    fireEvent.click(await screen.findByRole("button", { name: en.views.settings.storage.confirmDelete }));

    await waitFor(() => expect(deleteStorageFile).toHaveBeenCalledWith(
      "C:\\models\\family-a\\small.gguf",
      "small-model-a",
    ));
    expect(onDownloadDeleted).not.toHaveBeenCalled();
  });

  it("confirms runtime removal from Storage and refreshes the inventory", async () => {
    const installedInfo = {
      modelFolder: "C:\\models",
      modelFiles: [],
      incompleteDownloads: [],
      runtimeInstalls: [{
        runtimeId: "llama.cpp",
        version: "b12503",
        variant: "cuda-12.4",
        path: "C:\\data\\runtimes\\llama.cpp\\b12503-cuda-12.4",
        sizeBytes: 1024,
      }],
      catalogCacheBytes: 0,
      totalBytes: 1024,
      chatConversationCount: 0,
      chatFileSizeBytes: 0,
    };
    const removedInfo = {
      ...installedInfo,
      runtimeInstalls: [],
      totalBytes: 0,
    };
    vi.mocked(getStorageInfo)
      .mockResolvedValueOnce(installedInfo)
      .mockResolvedValueOnce(removedInfo);
    render(<ToastProvider><SettingsView /></ToastProvider>);

    const runtimeText = await screen.findByText(
      "llama.cpp · b12503 · cuda-12.4",
    );
    const runtimeRow = runtimeText.closest("li");
    if (!runtimeRow) throw new Error("Expected the runtime Storage row.");
    fireEvent.click(within(runtimeRow).getByRole("button", {
      name: en.views.settings.storage.removeRuntime,
    }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(
      en.views.settings.storage.removeRuntimeDescription("b12503", "cuda-12.4"),
    )).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole("button", {
      name: en.views.settings.storage.removeRuntime,
    }));

    await waitFor(() => {
      expect(removeRuntime).toHaveBeenCalledWith(
        "llama.cpp",
        "b12503",
        "cuda-12.4",
      );
      expect(getStorageInfo).toHaveBeenCalledTimes(2);
    });
    expect(screen.queryByText("llama.cpp · b12503 · cuda-12.4")).not.toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByText(en.views.settings.storage.total("0 B"))).toBeInTheDocument();
  });

  it("renders the real data path and supports open and copy actions", async () => {
    const dataDir = "C:\\Users\\partv\\AppData\\Local\\Aangan";
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    vi.mocked(getAppPaths).mockResolvedValue({ data_dir: dataDir, data_dir_exists: true });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(await screen.findByText(dataDir)).toBeInTheDocument();
    expect(screen.getByText(en.views.settings.privacy.title)).toBeInTheDocument();
    expect(screen.getByText(en.views.settings.catalog.source)).toBeInTheDocument();
    expect(screen.getByText(en.views.settings.language.options.hi)).toBeInTheDocument();
    expect(screen.getByText(packageMetadata.version)).toBeInTheDocument();
    expect(screen.getByText(en.views.settings.about.notices)).toBeInTheDocument();
    expect(screen.getByText(en.views.settings.data.hint)).toBeInTheDocument();
    expect(screen.getByText(
      en.views.settings.data.chatPrivacy(`${dataDir}\\chats\\chats.db`),
    )).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: en.views.settings.data.openFolder }));
    await waitFor(() => expect(openPath).toHaveBeenCalledWith(dataDir));
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.data.copyPath }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(dataDir));
    expect(await screen.findByText(en.views.settings.data.copied)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.about.notices }));
    expect(
      await screen.findByRole(
        "heading",
        { name: "Aangan" },
        { timeout: 10_000 },
      ),
    ).toBeInTheDocument();
  });

  it("labels an active refreshed catalog as signature-verified", async () => {
    vi.mocked(getCatalogInfo).mockResolvedValue({
      generated_at: "2026-10-22T13:30:00Z",
      families: ["qwen2.5"],
      subscribed_families: ["qwen2.5"],
      refresh_catalog_always_allowed: false,
      warning: null,
      signature_verified: true,
    });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(
      await screen.findByText(/Catalog generated .*Signature: verified/),
    ).toBeInTheDocument();
  });

  it("shows network activity and saves the Offline mode preference", async () => {
    const activity = {
      id: 1,
      startedMs: Date.parse("2026-10-22T13:30:00Z"),
      purpose: "catalog" as const,
      host: "raw.githubusercontent.com",
      via: null,
      bytesDown: 128,
      ok: true,
      note: "ok",
    };
    vi.mocked(getNetworkActivity).mockResolvedValue([activity]);
    vi.mocked(setOfflineMode).mockResolvedValue({
      offlineMode: true,
      active: 0,
      hosts: [],
      purposes: [],
      bytesDown: 0,
    });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    const offlineCheckbox = await screen.findByRole("checkbox", { name: /Offline mode/ });
    expect(offlineCheckbox).not.toBeChecked();
    fireEvent.click(offlineCheckbox);
    await waitFor(() => expect(setOfflineMode).toHaveBeenCalledWith(true));
    await waitFor(() => expect(offlineCheckbox).toBeChecked());

    fireEvent.click(await screen.findByRole("button", { name: en.views.settings.network.seeActivity }));
    expect(await screen.findByText("raw.githubusercontent.com")).toBeInTheDocument();
    expect(screen.getByText("Model list")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.views.settings.network.clearActivity }));
    await waitFor(() => expect(clearNetworkActivity).toHaveBeenCalledOnce());
  });

  it("opens network documentation from Privacy settings", async () => {
    render(<ToastProvider><SettingsView /></ToastProvider>);

    fireEvent.click(await screen.findByRole("button", { name: en.views.settings.privacy.networkDetails }));

    await waitFor(() => expect(openNetworkDocs).toHaveBeenCalledOnce());
  });

  it("shows the full retained network activity list on the Activity page", async () => {
    const records = Array.from({ length: 12 }, (_, index) => ({
      id: index + 1,
      startedMs: Date.parse("2026-10-22T13:30:00Z") + index,
      purpose: "catalog" as const,
      host: `host-${index + 1}.example`,
      via: null,
      bytesDown: 128,
      ok: true,
      note: "ok",
    }));
    vi.mocked(getNetworkActivity).mockResolvedValue(records);
    render(<ToastProvider><SettingsView /></ToastProvider>);

    fireEvent.click(await screen.findByRole("button", { name: en.views.settings.network.seeActivity }));

    expect(await screen.findByText("host-12.example")).toBeInTheDocument();
    expect(screen.getByText("host-1.example")).toBeInTheDocument();
    expect(screen.getByRole("table")).toBeInTheDocument();
  });

  it("updates active network status from gate events", async () => {
    const activeState = {
      offlineMode: false,
      active: 1,
      hosts: ["raw.githubusercontent.com"],
      purposes: ["catalog" as const],
      bytesDown: 64,
    };
    vi.mocked(listenNetworkState).mockImplementation(async (onState) => {
      onState(activeState);
      return () => undefined;
    });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(await screen.findByText(en.views.settings.network.activeRequests(1))).toBeInTheDocument();
    expect(
      screen.getByText(en.views.settings.network.activeHosts("raw.githubusercontent.com")),
    ).toBeInTheDocument();
  });

  it("applies and persists appearance choices", () => {
    window.localStorage.removeItem("aangan.theme");
    document.documentElement.removeAttribute("data-theme");
    render(<ToastProvider><SettingsView /></ToastProvider>);

    expect(screen.getByText(en.views.settings.appearance.description)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("radio", { name: en.views.settings.appearance.options.dark }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(window.localStorage.getItem("aangan.theme")).toBe("dark");

    fireEvent.click(screen.getByRole("radio", { name: en.views.settings.appearance.options.light }));
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(window.localStorage.getItem("aangan.theme")).toBe("light");
  });

  it("shows an explicit loading skeleton while reading the data path", () => {
    vi.mocked(getAppPaths).mockReturnValue(new Promise(() => {}));
    render(<ToastProvider><SettingsView /></ToastProvider>);
    expect(screen.getByRole("status", { name: en.views.settings.data.loading })).toBeInTheDocument();
  });

  it("shows an explicit data-path error", async () => {
    vi.mocked(getAppPaths).mockRejectedValue(new Error("path access denied"));
    render(<ToastProvider><SettingsView /></ToastProvider>);
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't read the data folder: path access denied",
    );
  });

  it("saves model-family subscriptions and resets the catalog", async () => {
    vi.mocked(getAppPaths).mockResolvedValue({ data_dir: "C:\\data", data_dir_exists: true });
    render(<ToastProvider><SettingsView /></ToastProvider>);

    const familyCheckbox = await screen.findByRole("checkbox", { name: "qwen2.5" });
    fireEvent.click(familyCheckbox);
    await waitFor(() => expect(setSubscribedFamilies).toHaveBeenCalledWith([]));

    fireEvent.click(screen.getByRole("checkbox", { name: en.views.settings.catalog.alwaysAllow }));
    await waitFor(() => expect(setCatalogRefreshConsent).toHaveBeenCalledWith(true));

    fireEvent.click(screen.getByRole("button", { name: en.views.settings.catalog.reset }));
    expect(await screen.findByText(en.views.settings.catalog.resetComplete)).toBeInTheDocument();
    expect(resetCatalog).toHaveBeenCalledOnce();
  });

  it("reports failures when saving catalog preferences or resetting the cache", async () => {
    vi.mocked(getAppPaths).mockResolvedValue({ data_dir: "C:\\data", data_dir_exists: true });
    vi.mocked(setSubscribedFamilies).mockRejectedValueOnce(new Error("family write failed"));
    vi.mocked(setCatalogRefreshConsent).mockRejectedValueOnce(new Error("consent write failed"));
    vi.mocked(resetCatalog).mockRejectedValueOnce(new Error("cache reset failed"));
    render(<ToastProvider><SettingsView /></ToastProvider>);

    fireEvent.click(await screen.findByRole("checkbox", { name: "qwen2.5" }));
    expect(
      await screen.findByText(en.views.settings.catalog.saveFailed("family write failed")),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole("checkbox", { name: en.views.settings.catalog.alwaysAllow }));
    expect(
      await screen.findByText(en.views.settings.catalog.saveFailed("consent write failed")),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: en.views.settings.catalog.reset }));
    expect(
      await screen.findByText(en.views.settings.catalog.resetFailed("cache reset failed")),
    ).toBeInTheDocument();
  });

  it("completes first-run scanning and reports the selected bandwidth option", async () => {
    vi.mocked(scanHardware).mockResolvedValue(PRESETS.desktop_3060);
    const onComplete = vi.fn();
    render(<FirstRunWizard onComplete={onComplete} />);

    fireEvent.click(screen.getByRole("button", { name: en.wizard.welcome.cta }));
    expect(scanHardware).toHaveBeenCalledWith(true);
    expect(await screen.findByText(en.wizard.done.title)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.wizard.done.cta }));

    expect(onComplete).toHaveBeenCalledWith(PRESETS.desktop_3060, true);
  });

  it("shows scan errors and can copy diagnostic details", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });
    vi.mocked(scanHardware).mockRejectedValue(new Error("probe failed"));
    render(<FirstRunWizard onComplete={vi.fn()} />);

    fireEvent.click(screen.getByRole("button", { name: en.wizard.welcome.cta }));
    expect(await screen.findByText(en.wizard.error.title)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: en.wizard.error.copy }));
    await waitFor(() => expect(writeText).toHaveBeenCalled());
    expect(writeText.mock.calls[0][0]).toContain('"kind": "scan_failed"');
  });
});
