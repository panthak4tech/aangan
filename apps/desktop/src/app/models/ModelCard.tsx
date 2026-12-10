import { Sparkles, Zap } from "lucide-react";
import type { HardwareProfile, Recommendation } from "@/api/types";
import { Badge } from "@/components/primitives/badge";
import { Card } from "@/components/primitives/card";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/primitives/tooltip";
import { en } from "@/i18n/en";
import { cn } from "@/lib/utils";
import { EstimateBadge } from "../EstimateBadge";
import { formatBytes } from "../scan/format";
import { DownloadActions } from "@/downloads/DownloadActions";
import { FitBadge } from "./FitBadge";
import { availableFor } from "./fit";

export function ModelCard({
  rec,
  profile,
  onOpen,
}: {
  rec: Recommendation;
  profile: HardwareProfile;
  onOpen: () => void;
}) {
  const t = en.views.models;
  const { model, estimate } = rec;
  const wontFit = estimate.fit === "wont_fit";
  const avail = availableFor(profile, estimate);
  const noFitReason = wontFit
    ? estimate.reasons.find((reason) => reason.startsWith("Needs about "))
      ?? t.wontFitReason(formatBytes(estimate.memory_required_bytes), formatBytes(avail.bytes))
    : null;
  const licenseKind = model.license.osi_open ? "open_source" : "open_weight";
  const memRatio = Math.min(1, estimate.memory_required_bytes / avail.bytes);

  return (
    <Card
      role="group"
      aria-label={model.name}
      onClick={onOpen}
      className={cn(
        "flex min-w-0 cursor-pointer flex-col gap-4 p-5 shadow-none transition-colors hover:border-primary/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        rec.badges.includes("best_fit") && "border-primary",
        wontFit && "opacity-70",
      )}
    >
      <div className="flex flex-wrap items-center gap-1.5">
        <FitBadge fit={estimate.fit} />
        {rec.badges.includes("best_fit") && (
          <Badge variant="accent">
            <Sparkles className="mr-1 h-3 w-3" />
            {en.badges.best_fit}
          </Badge>
        )}
        {rec.badges.includes("fastest") && (
          <Badge variant="secondary">
            <Zap className="mr-1 h-3 w-3" />
            {en.badges.fastest}
          </Badge>
        )}
        {model.tags.includes("gated") && <Badge variant="outline">{t.gated}</Badge>}
      </div>

      <div className="flex flex-col gap-0.5">
        <button
          type="button"
          aria-label={t.openDetails(model.name)}
          onClick={(event) => {
            event.stopPropagation();
            onOpen();
          }}
          className="w-fit break-words text-left font-display text-lg font-semibold leading-tight text-card-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {model.name}
        </button>
        <p className="text-xs text-muted-foreground">
          {t.params(model.params_b)} · {model.quant}
        </p>
      </div>

      <div onClick={(e) => e.stopPropagation()} className="w-fit">
        {wontFit ? (
          <span className="text-sm text-muted-foreground">{en.fit.wont_fit}</span>
        ) : (
          <EstimateBadge tps={estimate.decode_tps} />
        )}
      </div>

      <div className="flex flex-col gap-1.5 text-xs">
        {wontFit && <p className="text-sm text-muted-foreground">{noFitReason}</p>}
        <div className="flex min-w-0 justify-between gap-2">
          <span className="shrink-0 text-muted-foreground">{avail.onGpu ? t.onGpu : t.onRam}</span>
          <span className="min-w-0 break-words text-right tabular-nums text-card-foreground">
            {t.memoryNeeded(formatBytes(estimate.memory_required_bytes), formatBytes(avail.bytes))}
          </span>
        </div>
        <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
          <div
            className={cn("h-full rounded-full", wontFit ? "bg-fit-wont-fit" : "bg-primary")}
            style={{ width: `${memRatio * 100}%` }}
          />
        </div>
      </div>

      <div onClick={(event) => event.stopPropagation()}>
        {!wontFit && (
          <DownloadActions
            modelId={model.id}
            sizeBytes={model.file_size_bytes}
            profile={profile}
            context={estimate.context}
            compact
          />
        )}
      </div>

      <div className="mt-auto flex min-w-0 flex-wrap items-center justify-between gap-2 border-t border-border pt-3">
        <Tooltip>
          <TooltipTrigger asChild>
            <span onClick={(e) => e.stopPropagation()}>
              <Badge variant="outline">{t.license[licenseKind]}</Badge>
            </span>
          </TooltipTrigger>
          <TooltipContent className="max-w-xs">{t.license[`${licenseKind}_tip`]}</TooltipContent>
        </Tooltip>
        <span className="min-w-0 break-words text-right text-xs text-muted-foreground">{model.license.id}</span>
      </div>
    </Card>
  );
}
