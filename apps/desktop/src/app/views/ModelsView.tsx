import { LayoutGrid, MoreHorizontal, RefreshCw, Search } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  deleteStorageFile,
  getCatalogInfo,
  getRuntimeStatus,
  listModelsView,
  listenRuntimeState,
  refreshCatalog,
  resolveModelContext,
  setCatalogRefreshConsent,
  startRuntime,
  stopRuntime,
} from "@/api/api";
import type {
  CatalogInfo,
  HardwareProfile,
  ModelDownloadView,
  ModelPick,
  ModelsViewData,
  Recommendation,
  RuntimeStatus,
} from "@/api/types";
import { ErrorState } from "@/components/aangan/ErrorState";
import { Badge } from "@/components/primitives/badge";
import { Button } from "@/components/primitives/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/primitives/dialog";
import { Input } from "@/components/primitives/input";
import { Skeleton } from "@/components/primitives/skeleton";
import { useToast } from "@/components/ui/toast-provider";
import { en } from "@/i18n/en";
import { useDownloads } from "@/downloads/useDownloads";
import { DownloadActions } from "@/downloads/DownloadActions";
import { EstimateBadge } from "../EstimateBadge";
import { FitBadge } from "../models/FitBadge";
import { EmptyView } from "./EmptyView";
import { formatBytes } from "../scan/format";
import { formatTransferSize } from "@/downloads/format";

interface Props {
  profile: HardwareProfile | null;
  onOpenModel?: (rec: Recommendation) => void;
}

const SHOW_ALL_KEY = "aangan.models.showAll";

export function ModelsView({ profile, onOpenModel }: Props) {
  const t = en.views.models;
  const [query, setQuery] = useState("");
  const [showAll, setShowAll] = useState(
    () => window.localStorage.getItem(SHOW_ALL_KEY) === "true",
  );
  const [viewData, setViewData] = useState<ModelsViewData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [runtimeStatus, setRuntimeStatus] = useState<RuntimeStatus | null>(null);
  const [runtimeError, setRuntimeError] = useState<string | null>(null);
  const [runtimeWorking, setRuntimeWorking] = useState(false);
  const runtimeStatusEventVersion = useRef(0);
  const [deleteTarget, setDeleteTarget] = useState<ModelDownloadView | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [deleteNotice, setDeleteNotice] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [catalogInfo, setCatalogInfo] = useState<CatalogInfo | null>(null);
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [consentOpen, setConsentOpen] = useState(false);
  const [refreshNotice, setRefreshNotice] = useState<string | null>(null);
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const toast = useToast();
  const downloads = useDownloads();
  const completedDownloads = downloads.list
    .filter((download) => download.state.kind === "done")
    .map((download) => download.id)
    .sort()
    .join(",");
  const includeAllModels = showAll || query.trim().length > 0;

  useEffect(() => {
    let live = true;
    getCatalogInfo()
      .then((info) => live && setCatalogInfo(info))
      .catch((reason: unknown) => live && setCatalogError(errorMessage(reason)))
      .finally(() => live && setCatalogLoading(false));
    return () => {
      live = false;
    };
  }, []);

  useEffect(() => {
    if (!profile) return;
    let live = true;
    setViewData(null);
    setError(null);
    listModelsView(profile, includeAllModels)
      .then((data) => live && setViewData(data))
      .catch((reason: unknown) => live && setError(errorMessage(reason)));
    return () => {
      live = false;
    };
  }, [profile, includeAllModels, attempt, completedDownloads]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void listenRuntimeState((status) => {
      if (!active) return;
      runtimeStatusEventVersion.current += 1;
      setRuntimeStatus(status);
    })
      .then((stopListening) => {
        if (active) unlisten = stopListening;
        else stopListening();
      })
      .catch((reason: unknown) => active && setRuntimeError(errorMessage(reason)));
    const snapshotVersion = runtimeStatusEventVersion.current;
    void getRuntimeStatus()
      .then((status) => {
        if (active && runtimeStatusEventVersion.current === snapshotVersion) {
          setRuntimeStatus((current) => current ?? status);
        }
      })
      .catch((reason: unknown) => active && setRuntimeError(errorMessage(reason)));
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  const visibleRows = useMemo(() => {
    const rows = viewData?.selection.rows ?? [];
    const search = query.trim().toLowerCase();
    return rows.filter((row) =>
      !search
      || row.model.name.toLowerCase().includes(search)
      || row.family.toLowerCase().includes(search)
      || row.quant.toLowerCase().includes(search)
      || row.model.id.toLowerCase().includes(search)
      || row.model.tags.some((tag) => tag.toLowerCase().includes(search)),
    );
  }, [viewData, query]);
  const metadataById = new Map(
    viewData?.downloads.map((item) => [item.modelId, item]) ?? [],
  );
  const isDownloaded = (row: ModelPick) =>
    row.downloaded
    || metadataById.get(row.model_id)?.path != null
    || downloads.byId(row.model_id)?.state.kind === "done";
  const downloadedRows = visibleRows.filter(isDownloaded);
  const availableRows = visibleRows.filter((row) => !isDownloaded(row));
  const recommendedRows = showAll ? availableRows.slice(0, 6) : availableRows;
  const otherRows = showAll ? availableRows.slice(6) : [];
  if (!profile) return <EmptyView title={t.title} body={t.empty} icon={LayoutGrid} />;

  const primaryGpu = profile.gpus
    .filter((gpu) => !gpu.is_integrated)
    .sort((left, right) => right.dedicated_vram_bytes - left.dedicated_vram_bytes)[0]
    ?? profile.gpus[0];
  const gpuName = primaryGpu?.name ?? t.noGpuDetected;
  const gpuMemory = primaryGpu
    ? primaryGpu.dedicated_vram_bytes > 0
      ? `${formatBytes(primaryGpu.dedicated_vram_bytes)} VRAM`
      : t.sharedGpuMemory
    : null;
  const selectedRecommendation = (pick: ModelPick): Recommendation => ({
    model: pick.model,
    estimate: pick.estimate,
    rank: 0,
    badges: [],
  });

  const changeRuntime = async (operation: () => Promise<RuntimeStatus>) => {
    setRuntimeWorking(true);
    setRuntimeError(null);
    const version = runtimeStatusEventVersion.current;
    try {
      const status = await operation();
      if (runtimeStatusEventVersion.current === version) {
        runtimeStatusEventVersion.current += 1;
        setRuntimeStatus(status);
      }
    } catch (reason) {
      setRuntimeError(errorMessage(reason));
    } finally {
      setRuntimeWorking(false);
    }
  };

  const startModel = (pick: ModelPick) =>
    changeRuntime(async () =>
      startRuntime(
        pick.model_id,
        await resolveModelContext(pick.model_id, pick.estimate.context),
      ),
    );

  const confirmDelete = async () => {
    if (!deleteTarget?.path) return;
    setDeleting(true);
    setDeleteError(null);
    setDeleteNotice(null);
    try {
      const result = await deleteStorageFile(deleteTarget.path, deleteTarget.modelId);
      if (result.downloadRecordRetired) downloads.forget(deleteTarget.modelId);
      setDeleteTarget(null);
      setDeleteNotice(result.warning);
      setAttempt((current) => current + 1);
    } catch (reason) {
      setDeleteError(errorMessage(reason));
    } finally {
      setDeleting(false);
    }
  };

  const runRefresh = async (consentOnce: boolean, alwaysAllow = false) => {
    setRefreshing(true);
    setRefreshError(null);
    setRefreshNotice(null);
    try {
      if (alwaysAllow) await setCatalogRefreshConsent(true);
      const result = await refreshCatalog(consentOnce);
      setRefreshNotice(
        result.added === 0 && result.updated === 0
          ? t.refreshUpToDate
          : t.refreshSuccess(result.model_count, result.added, result.updated),
      );
      setAttempt((current) => current + 1);
      try {
        setCatalogInfo(await getCatalogInfo());
        setCatalogError(null);
      } catch (reason) {
        setCatalogError(errorMessage(reason));
      }
    } catch (reason) {
      const message = errorMessage(reason);
      if (message === "catalog_signature:untrusted") {
        toast(t.signatureUntrusted, { variant: "destructive" });
      } else if (message === "catalog_signature:malformed") {
        toast(t.signatureMalformed, { variant: "destructive" });
      } else if (message.startsWith("Offline mode is on.")) {
        toast(message, { variant: "destructive" });
      } else {
        setRefreshError(t.refreshFailed(message));
      }
    } finally {
      setRefreshing(false);
      setConsentOpen(false);
    }
  };

  const requestRefresh = () => {
    setRefreshError(null);
    setRefreshNotice(null);
    if (!catalogInfo) return;
    if (catalogInfo.refresh_catalog_always_allowed) {
      void runRefresh(false);
    } else {
      setConsentOpen(true);
    }
  };

  return (
    <section className="flex min-w-0 flex-col gap-6">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex flex-col gap-1">
          <h1 className="font-display text-3xl font-semibold tracking-tight">{t.title}</h1>
          <p className="text-sm text-muted-foreground">
            {t.pcSummary(
              profile.cpu.brand,
              formatBytes(profile.memory.total_bytes),
              gpuName,
              gpuMemory,
            )}
          </p>
        </div>
        <Button
          variant="outline"
          onClick={requestRefresh}
          disabled={catalogLoading || !catalogInfo || refreshing}
        >
          <RefreshCw className={refreshing ? "animate-spin" : ""} />
          {t.refreshCatalog}
        </Button>
      </div>

      {catalogError && <p role="alert" className="text-sm text-destructive">{t.catalogWarning(catalogError)}</p>}
      {catalogInfo?.warning && (
        <p role="alert" className="text-sm text-destructive">
          {t.catalogWarning(catalogInfo.warning)}
        </p>
      )}
      {refreshNotice && <p role="status" className="text-sm text-muted-foreground">{refreshNotice}</p>}
      {refreshError && <p role="alert" className="text-sm text-destructive">{refreshError}</p>}
      {catalogInfo && <p className="text-xs text-muted-foreground">{t.catalogSource}</p>}

      {runtimeError && <p role="alert" className="text-sm text-destructive">{runtimeError}</p>}
      {deleteNotice && <p role="status" className="text-sm text-muted-foreground">{deleteNotice}</p>}

      <div className="flex min-w-0 flex-wrap items-end gap-4">
        <div className="relative min-w-0 flex-1">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-muted-foreground" />
          <Input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={t.search}
            aria-label={t.search}
            className="bg-card pl-9"
          />
        </div>
      </div>

      {error && (
        <ErrorState
          title={t.loadErrorTitle}
          body={t.loadError(error)}
          actions={<Button onClick={() => setAttempt((value) => value + 1)}>{t.retry}</Button>}
        />
      )}

      {!viewData && !error && (
        <div className="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
          {Array.from({ length: 3 }, (_, i) => (
            <Skeleton key={i} className="h-64 rounded-xl" />
          ))}
        </div>
      )}

      {viewData && downloadedRows.length === 0 && (
        <section className="flex min-w-0 flex-wrap items-center justify-between gap-4 rounded-xl border border-border bg-card p-4">
          <div className="min-w-0">
            <h2 className="font-medium text-foreground">{t.quickStartTitle}</h2>
            <p className="text-sm text-muted-foreground">{t.quickStartDescription}</p>
          </div>
          <Button disabled title={t.comingSoon}>{t.quickStart}</Button>
        </section>
      )}

      {viewData?.selection.relaxed && (
        <p role="status" className="text-sm text-muted-foreground">{t.relaxed}</p>
      )}

      {viewData && query.trim() && visibleRows.length === 0 && (
        <p className="text-sm text-muted-foreground">{t.noMatch}</p>
      )}

      {viewData && !query.trim() && downloadedRows.length === 0 && recommendedRows.length === 0 && (
        <p className="text-sm text-muted-foreground">{t.noRecommended}</p>
      )}

      {downloadedRows.length > 0 && (
        <ModelSection title={t.downloaded}>
          {downloadedRows.map((pick) => (
            <ModelListRow
              key={pick.model_id}
              pick={pick}
              downloaded={isDownloaded(pick)}
              downloadInfo={metadataById.get(pick.model_id)}
              profile={profile}
              runningStatus={runtimeStatus}
              runtimeWorking={runtimeWorking}
              onStart={() => void startModel(pick)}
              onStop={(sessionId) => void changeRuntime(() => stopRuntime(sessionId))}
              onOpen={() => onOpenModel?.(selectedRecommendation(pick))}
              onDelete={setDeleteTarget}
            />
          ))}
        </ModelSection>
      )}

      {recommendedRows.length > 0 && (
        <ModelSection title={t.recommendedForPc}>
          {recommendedRows.map((pick) => (
            <ModelListRow
              key={pick.model_id}
              pick={pick}
              downloaded={isDownloaded(pick)}
              downloadInfo={metadataById.get(pick.model_id)}
              profile={profile}
              runningStatus={runtimeStatus}
              runtimeWorking={runtimeWorking}
              onStart={() => void startModel(pick)}
              onStop={(sessionId) => void changeRuntime(() => stopRuntime(sessionId))}
              onOpen={() => onOpenModel?.(selectedRecommendation(pick))}
              onDelete={setDeleteTarget}
            />
          ))}
        </ModelSection>
      )}

      {otherRows.length > 0 && (
        <ModelSection title={t.otherModels}>
          {otherRows.map((pick) => (
            <ModelListRow
              key={pick.model_id}
              pick={pick}
              downloaded={isDownloaded(pick)}
              downloadInfo={metadataById.get(pick.model_id)}
              profile={profile}
              runningStatus={runtimeStatus}
              runtimeWorking={runtimeWorking}
              onStart={() => void startModel(pick)}
              onStop={(sessionId) => void changeRuntime(() => stopRuntime(sessionId))}
              onOpen={() => onOpenModel?.(selectedRecommendation(pick))}
              onDelete={setDeleteTarget}
            />
          ))}
        </ModelSection>
      )}

      {viewData && !query.trim() && (
        <div className="flex justify-end">
          <Button
            variant="outline"
            aria-expanded={showAll}
            onClick={() => {
              const next = !showAll;
              window.localStorage.setItem(SHOW_ALL_KEY, String(next));
              setShowAll(next);
            }}
          >
            {showAll
              ? t.showRecommendedOnly
              : t.showAll(viewData.selection.hidden_count)}
          </Button>
        </div>
      )}

      <Dialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open && !deleting) {
            setDeleteTarget(null);
            setDeleteError(null);
          }
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t.deleteTitle}</DialogTitle>
            <DialogDescription>
              {deleteTarget ? t.deleteDescription(deleteTarget.file) : ""}
            </DialogDescription>
            {deleteTarget?.path && (
              <code className="break-all text-xs text-muted-foreground">{deleteTarget.path}</code>
            )}
          </DialogHeader>
          {deleteError && <p role="alert" className="text-sm text-destructive">{deleteError}</p>}
          <DialogFooter>
            <Button
              variant="outline"
              onClick={() => setDeleteTarget(null)}
              disabled={deleting}
            >
              {t.cancelRefresh}
            </Button>
            <Button
              variant="destructive"
              onClick={() => void confirmDelete()}
              disabled={deleting}
            >
              {deleting ? t.deleting : t.delete}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={consentOpen} onOpenChange={setConsentOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t.refreshConsentTitle}</DialogTitle>
            <DialogDescription>{t.refreshConsentBody}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setConsentOpen(false)}>
              {t.cancelRefresh}
            </Button>
            <Button variant="outline" onClick={() => void runRefresh(false, true)} disabled={refreshing}>
              {t.alwaysAllowRefresh}
            </Button>
            <Button onClick={() => void runRefresh(true)} disabled={refreshing}>
              {t.refreshOnce}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  );
}

function ModelSection({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex min-w-0 flex-col gap-3" aria-label={title}>
      <h2 className="font-display text-xl font-semibold">{title}</h2>
      <div className="flex min-w-0 flex-col gap-3">{children}</div>
    </section>
  );
}

function ModelListRow({
  pick,
  downloaded,
  downloadInfo,
  profile,
  runningStatus,
  runtimeWorking,
  onStart,
  onStop,
  onOpen,
  onDelete,
}: {
  pick: ModelPick;
  downloaded: boolean;
  downloadInfo: ModelDownloadView | undefined;
  profile: HardwareProfile;
  runningStatus: RuntimeStatus | null;
  runtimeWorking: boolean;
  onStart: () => void;
  onStop: (sessionId: number) => void;
  onOpen: () => void;
  onDelete: (info: ModelDownloadView) => void;
}) {
  const t = en.views.models;
  const [copyError, setCopyError] = useState<string | null>(null);
  const [actionsOpen, setActionsOpen] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const state = runningStatus?.state.kind;
  const sessionId = runningStatus?.sessionId;
  const runningThisModel = runningStatus?.modelId === pick.model_id;
  const anotherModelRunning = Boolean(
    state && ["starting", "ready", "stopping"].includes(state) && !runningThisModel,
  );
  const sizeBytes = downloaded
    ? downloadInfo?.sizeOnDiskBytes ?? pick.model.file_size_bytes
    : pick.model.file_size_bytes;

  const copyHash = async () => {
    if (!downloadInfo?.sha256) return;
    setCopyError(null);
    try {
      await navigator.clipboard.writeText(downloadInfo.sha256);
    } catch (reason) {
      setCopyError(errorMessage(reason));
    }
  };

  return (
    <article
      role="group"
      aria-label={pick.model.name}
      className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-3 rounded-xl border border-border bg-card p-4"
    >
      <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1">
        <FitBadge fit={pick.fit} />
        <button
          type="button"
          onClick={onOpen}
          className="min-w-0 break-words text-left font-medium text-card-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {pick.model.name}
        </button>
        <span className="text-xs text-muted-foreground">{pick.family} · {pick.quant}</span>
        {pick.model.tags.includes("gated") && <Badge variant="outline">{t.gated}</Badge>}
      </div>
      <span className="shrink-0 text-xs text-muted-foreground">
        {downloaded ? t.onDisk(formatBytes(sizeBytes)) : formatTransferSize(pick.model.file_size_bytes)}
      </span>
      {pick.fit === "wont_fit" ? (
        <span className="text-sm text-muted-foreground">{en.fit.wont_fit}</span>
      ) : (
        <EstimateBadge tps={pick.est_tok_s} />
      )}
      {downloaded ? (
        runningThisModel && state === "ready" ? (
          <Button
            size="sm"
            onClick={() => sessionId != null && onStop(sessionId)}
            disabled={runtimeWorking || sessionId == null}
          >
            {t.stopModel}
          </Button>
        ) : anotherModelRunning ? (
          <Button size="sm" disabled>{t.anotherModelRunning}</Button>
        ) : state === "starting" && runningThisModel ? (
          <Button size="sm" disabled>{t.startingModel}</Button>
        ) : state === "stopping" && runningThisModel ? (
          <Button
            size="sm"
            onClick={() => sessionId != null && onStop(sessionId)}
            disabled={runtimeWorking || sessionId == null}
          >
            {t.retryStop}
          </Button>
        ) : (
          <Button size="sm" onClick={onStart} disabled={runtimeWorking || state == null}>
            {t.startModel}
          </Button>
        )
      ) : pick.fit === "wont_fit" ? (
        <span className="text-sm text-muted-foreground">{t.notDownloadable}</span>
      ) : (
        <DownloadActions
          modelId={pick.model_id}
          sizeBytes={pick.model.file_size_bytes}
          profile={profile}
          context={pick.estimate.context}
          compact
        />
      )}
      <div className="relative ml-auto">
        <Button
          variant="ghost"
          size="icon"
          aria-label={t.rowActions(pick.model.name)}
          aria-expanded={actionsOpen}
          onClick={() => setActionsOpen((open) => !open)}
        >
          <MoreHorizontal />
        </Button>
        {actionsOpen && (
          <div
            role="menu"
            aria-label={t.rowActions(pick.model.name)}
            className="absolute right-0 z-20 min-w-32 rounded-md border border-border bg-popover p-1 shadow-md"
          >
            <button
              type="button"
              role="menuitem"
              className="w-full rounded-sm px-3 py-2 text-left text-sm text-popover-foreground hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              onClick={() => {
                setDetailsOpen(true);
                setActionsOpen(false);
              }}
            >
              {t.details}
            </button>
            {downloaded && downloadInfo && (
              <button
                type="button"
                role="menuitem"
                className="w-full rounded-sm px-3 py-2 text-left text-sm text-destructive hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                onClick={() => {
                  onDelete(downloadInfo);
                  setActionsOpen(false);
                }}
              >
                {t.delete}
              </button>
            )}
          </div>
        )}
      </div>
      <details
        open={detailsOpen}
        className="basis-full min-w-0 border-t border-border pt-2"
      >
        <summary
          onClick={(event) => {
            event.preventDefault();
            setDetailsOpen((open) => !open);
          }}
          className="w-fit cursor-pointer text-sm font-medium text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {t.details}
        </summary>
        <div className="mt-2 flex min-w-0 flex-col gap-1 text-xs text-muted-foreground">
          <p>{t.modelDetails(pick.quant, pick.model.context_max, pick.model.license.id)}</p>
          {downloadInfo && <p>{t.sourceHost(downloadInfo.sourceHost)}</p>}
          {downloadInfo?.sha256 && (
            <div className="flex min-w-0 flex-wrap items-center gap-2">
              <code className="break-all">{downloadInfo.sha256}</code>
              <Button variant="outline" size="sm" onClick={() => void copyHash()}>
                {t.copyHash}
              </Button>
            </div>
          )}
          {copyError && <p role="alert" className="text-destructive">{copyError}</p>}
          {downloaded && downloadInfo && (
            <Button
              variant="destructive"
              size="sm"
              className="mt-1 w-fit"
              onClick={() => onDelete(downloadInfo)}
              disabled={!downloadInfo.path}
            >
              {t.delete}
            </Button>
          )}
        </div>
      </details>
    </article>
  );
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
