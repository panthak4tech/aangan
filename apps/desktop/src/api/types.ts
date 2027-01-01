export type GpuVendor = "nvidia" | "amd" | "intel" | "other";

export interface AppPaths {
  data_dir: string;
  data_dir_exists: boolean;
}

export interface CatalogInfo {
  generated_at: string;
  families: string[];
  subscribed_families: string[];
  refresh_catalog_always_allowed: boolean;
  warning: string | null;
  signature_verified: boolean;
}

export interface CatalogRefreshResult {
  generated_at: string;
  model_count: number;
  added: number;
  updated: number;
}

export type NetworkPurpose =
  | "catalog"
  | "runtime_manifest"
  | "model_download"
  | "runtime_download";

export interface NetworkState {
  offlineMode: boolean;
  active: number;
  hosts: string[];
  purposes: NetworkPurpose[];
  bytesDown: number;
}

export interface NetworkActivity {
  id: number;
  startedMs: number;
  purpose: NetworkPurpose;
  host: string;
  via: string | null;
  bytesDown: number;
  ok: boolean | null;
  note: string;
}

export type DownloadState =
  | { kind: "queued" }
  | { kind: "downloading" }
  | { kind: "verifying" }
  | { kind: "done" }
  | { kind: "paused" }
  | { kind: "cancelled" }
  | { kind: "failed"; message: string };

export interface DownloadProgress {
  id: string;
  state: DownloadState;
  done: number;
  total: number;
  bytesPerSec: number;
  etaSecs: number | null;
}

export interface StorageFile {
  path: string;
  name: string;
  sizeBytes: number;
  modelId: string | null;
}

export interface StorageInfo {
  modelFolder: string;
  modelFiles: StorageFile[];
  incompleteDownloads: StorageFile[];
  runtimeInstalls: RuntimeStorageEntry[];
  catalogCacheBytes: number;
  totalBytes: number;
  chatConversationCount: number;
  chatFileSizeBytes: number;
  chatStorageError?: string | null;
}

export type ChatMessageStatus =
  | "streaming"
  | "complete"
  | "stopped"
  | "error"
  | "interrupted";

export interface StoredChatMessage {
  id: number;
  conversation_id: string;
  role: "user" | "assistant";
  content: string;
  status: ChatMessageStatus;
  prompt_tokens: number | null;
  completion_tokens: number | null;
  gen_tok_s: number | null;
  created_at: number;
}

export interface ChatConversationSummary {
  id: string;
  title: string;
  model_id: string | null;
  updated_at: number;
}

export interface ChatConversation extends ChatConversationSummary {
  system_prompt: string;
  params_json: string;
  created_at: number;
  messages: StoredChatMessage[];
}

export type ChatRole = "system" | "user" | "assistant";

export interface ChatMessageRequest {
  role: ChatRole;
  content: string;
}

export interface ChatRequest {
  messages: ChatMessageRequest[];
  temperature: number | null;
  max_tokens: number | null;
  conversation_id: string | null;
  retry_message_id?: number | null;
}

export type ChatErrorKind =
  | "serverNotReady"
  | "contextFull"
  | "serverCrashed"
  | "busy"
  | "badResponse"
  | "other";

export type ChatEvent =
  | { type: "started"; request_id: string }
  | { type: "conversation"; conversationId: string }
  | { type: "delta"; text: string }
  | { type: "usage"; prompt_tokens: number; completion_tokens: number }
  | { type: "timings"; prompt_tok_s: number; gen_tok_s: number }
  | { type: "finished"; reason: string }
  | { type: "stopped" }
  | { type: "error"; kind: ChatErrorKind; message: string };

export interface DeleteStorageResult {
  downloadRecordRetired: boolean;
  warning: string | null;
}

export interface RuntimeStorageEntry {
  runtimeId: string;
  version: string;
  variant: string;
  path: string;
  sizeBytes: number;
}

export type RuntimeKind = "cpu" | "vulkan" | "cuda";

export interface RuntimeVariant {
  variant: string;
  kind: RuntimeKind;
  requiresCudaDriver: number | null;
  sizeBytes: number;
}

export interface InstalledRuntime extends RuntimeStorageEntry {
  isDefault: boolean;
}

export interface RuntimeKey {
  runtimeId: string;
  version: string;
  variant: string;
}

export interface RuntimeCard {
  id: string;
  displayName: string;
  version: string;
  license: string;
  homepage: string;
  recommendedVariant: string | null;
  recommendationReason: string;
  variants: RuntimeVariant[];
  installed: InstalledRuntime[];
}

export interface RuntimeCatalog {
  generatedAt: string;
  signatureVerified: boolean;
  warning: string | null;
  updateStatus: "updated" | "unchanged" | null;
  defaultRuntime: RuntimeKey | null;
  runtimes: RuntimeCard[];
}

export interface RuntimeInstallResult {
  runtimeId: string;
  version: string;
  variant: string;
  path: string;
  warning: string | null;
}

export type RuntimeProcessState =
  | { kind: "stopped" }
  | { kind: "starting" }
  | { kind: "ready" }
  | { kind: "stopping" }
  | { kind: "failed"; exitCode: number | null; lastLines: string[] };

export interface RuntimeStatus {
  state: RuntimeProcessState;
  port: number | null;
  apiKeyVisible: boolean;
  modelId?: string | null;
  sessionId?: number | null;
  ctx?: number | null;
}

export interface RuntimeEndpoint {
  baseUrl: string;
  key: string;
}

export interface RuntimeLogEntry {
  sequence: number;
  line: string;
}

export interface GpuInfo {
  name: string;
  vendor: GpuVendor;
  dedicated_vram_bytes: number;
  shared_memory_bytes: number;
  is_integrated: boolean;
  bandwidth_gbps: number | null;
  bandwidth_source: string;
}

export interface HardwareProfile {
  schema_version: number;
  os: { name: string; version: string; arch: string };
  cpu: {
    brand: string;
    physical_cores: number;
    logical_cores: number;
    features: string[];
  };
  memory: {
    total_bytes: number;
    available_bytes: number;
    read_bandwidth_gbps: number | null;
    bandwidth_source: string;
  };
  gpus: GpuInfo[];
  disks: { mount: string; total_bytes: number; available_bytes: number }[];
}

export type Fit = "great" | "good" | "slow" | "too_slow" | "wont_fit";

export type Placement =
  | { kind: "full_gpu" }
  | { kind: "partial_gpu"; gpu_layers: number; total_layers: number }
  | { kind: "cpu_only" }
  | { kind: "no_fit" };

export interface CtxPoint {
  ctx: number;
  kv_bytes: number;
  total_bytes: number;
  fit: Fit;
  est_tok_s: number;
}

export interface ModelSpec {
  id: string;
  name: string;
  family: string;
  params_b: number;
  active_params_b: number;
  quant: string;
  file_size_bytes: number;
  n_layers: number;
  n_kv_heads: number;
  head_dim: number;
  context_max: number;
  license: { id: string; osi_open: boolean; url: string };
  tags: string[];
  verified: boolean;
}

export interface Estimate {
  model_id: string;
  placement: Placement;
  fit: Fit;
  decode_tps: number;
  memory_required_bytes: number;
  weights_bytes: number;
  kv_cache_bytes: number;
  overhead_bytes: number;
  context: number;
  confidence: "estimated" | "measured";
  reasons: string[];
}

export interface Recommendation {
  model: ModelSpec;
  estimate: Estimate;
  rank: number;
  badges: string[];
}

export interface ModelPick {
  model_id: string;
  family: string;
  quant: string;
  fit: Fit;
  est_tok_s: number;
  downloaded: boolean;
  model: ModelSpec;
  estimate: Estimate;
}

export interface ModelSelection {
  rows: ModelPick[];
  hidden_count: number;
  relaxed: boolean;
}

export interface ModelDownloadView {
  modelId: string;
  file: string;
  sizeBytes: number;
  sha256: string;
  sourceHost: string;
  sizeOnDiskBytes: number | null;
  path: string | null;
}

export interface ModelsViewData {
  selection: ModelSelection;
  downloads: ModelDownloadView[];
}
