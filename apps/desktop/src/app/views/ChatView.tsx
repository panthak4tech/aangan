import { useEffect, useMemo, useRef, useState } from "react";
import {
  Copy,
  Menu,
  MessageSquarePlus,
  MoreHorizontal,
  Send,
  Square,
  Trash2,
  Pencil,
  Download,
  Settings2,
  AlertTriangle,
  RotateCcw,
} from "lucide-react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  createChatConversation,
  deleteChatConversation,
  exportChat,
  getChatConversation,
  getRuntimeStatus,
  listChatConversations,
  listenRuntimeState,
  renameChatConversation,
  sendChat,
  setChatParams,
  setChatSystemPrompt,
  stopChat,
  stopRuntime,
  tokenizeChatText,
} from "@/api/api";
import type {
  ChatEvent,
  ChatConversation,
  ChatConversationSummary,
  ChatRequest,
  RuntimeStatus,
  StoredChatMessage,
} from "@/api/types";
import { Button } from "@/components/primitives/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/primitives/dialog";
import { cn } from "@/lib/utils";

const TEMP_ASSISTANT_ID = -1;
const CONTEXT_RESERVE = 256;
const EMPTY_MESSAGES: StoredChatMessage[] = [];

function parseParams(paramsJson: string): { temperature: number | null; max_tokens: number | null } {
  try {
    const params = JSON.parse(paramsJson) as {
      temperature?: number | null;
      max_tokens?: number | null;
    };
    return {
      temperature: params.temperature ?? null,
      max_tokens: params.max_tokens ?? null,
    };
  } catch {
    return { temperature: null, max_tokens: null };
  }
}

function estimateHistoryUsage(messages: readonly StoredChatMessage[]) {
  let lastCompleteIndex = -1;
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const message = messages[index];
    if (message.role === "assistant" && message.status === "complete") {
      lastCompleteIndex = index;
      break;
    }
  }
  const lastComplete = lastCompleteIndex >= 0 ? messages[lastCompleteIndex] : null;
  const usageCoversHistory = lastComplete?.prompt_tokens != null
    && lastComplete.completion_tokens != null;
  const measured = usageCoversHistory && lastComplete
    ? (lastComplete.prompt_tokens ?? 0) + (lastComplete.completion_tokens ?? 0)
    : 0;
  const unmeasured = messages
    .slice(usageCoversHistory ? lastCompleteIndex + 1 : 0)
    .reduce((tokens, message) => tokens + Math.ceil(message.content.length / 4), 0);
  return { tokens: measured + unmeasured, approximate: unmeasured > 0 };
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function relativeTime(timestamp: number): string {
  const seconds = Math.max(0, Math.floor(Date.now() / 1000 - timestamp));
  if (seconds < 60) return "Just now";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}

function chatFooter(message: StoredChatMessage): string | null {
  if (message.status === "stopped") return "Stopped";
  if (message.status === "interrupted") return "Interrupted";
  if (message.status === "error") return "Error";
  if (message.status === "complete") {
    const speed = message.gen_tok_s;
    const tokens = message.completion_tokens;
    if (speed != null && tokens != null) {
      return `${speed.toFixed(1)} tokens/s · ${tokens} tokens`;
    }
  }
  return null;
}

export function ChatView({
  active = true,
  onGoToModels,
}: {
  active?: boolean;
  onGoToModels: () => void;
}) {
  const [conversations, setConversations] = useState<ChatConversationSummary[]>([]);
  const [conversation, setConversation] = useState<ChatConversation | null>(null);
  const [conversationLoading, setConversationLoading] = useState(true);
  const [runtime, setRuntime] = useState<RuntimeStatus>({
    state: { kind: "stopped" },
    port: null,
    apiKeyVisible: false,
  });
  const [draft, setDraft] = useState("");
  const [draftTokens, setDraftTokens] = useState(0);
  const [draftApproximate, setDraftApproximate] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [reconciling, setReconciling] = useState(false);
  const [liveTokensPerSecond, setLiveTokensPerSecond] = useState<number | null>(null);
  const [requestId, setRequestId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [systemOpen, setSystemOpen] = useState(false);
  const [systemPrompt, setSystemPrompt] = useState("");
  const [temperature, setTemperature] = useState<number | null>(null);
  const [maxTokens, setMaxTokens] = useState<number | null>(null);
  const [settingsDraft, setSettingsDraft] = useState({
    systemPrompt: "",
    temperature: null as number | null,
    maxTokens: null as number | null,
  });
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const [renameTarget, setRenameTarget] = useState<ChatConversationSummary | null>(null);
  const [renameTitle, setRenameTitle] = useState("");
  const [deleteTarget, setDeleteTarget] = useState<ChatConversationSummary | null>(null);
  const [retryTarget, setRetryTarget] = useState<{ userMessageId: number; text: string; laterExchanges: number } | null>(null);
  const [linkTarget, setLinkTarget] = useState<string | null>(null);
  const [linkError, setLinkError] = useState<string | null>(null);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [sidebarOpen, setSidebarOpen] = useState(() => window.innerWidth >= 1001);
  const draftTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const messageEnd = useRef<HTMLDivElement | null>(null);
  const draftInput = useRef<HTMLTextAreaElement | null>(null);
  const selectedConversationId = useRef<string | null>(null);
  const conversationLoadVersion = useRef(0);
  const systemDialogVersion = useRef(0);
  const previouslyActive = useRef(active);
  const tokenizationVersion = useRef(0);
  const inFlightRequest = useRef<symbol | null>(null);
  const stopWhenStarted = useRef(false);
  const streamingConversationId = useRef<string | null>(null);
  const streamingAssistant = useRef<StoredChatMessage | null>(null);

  const loadConversation = async (id: string, version = ++conversationLoadVersion.current) => {
    try {
      const stored = await getChatConversation(id);
      if (selectedConversationId.current !== id || conversationLoadVersion.current !== version) {
        return null;
      }
      let next = stored;
      if (streamingConversationId.current === id && streamingAssistant.current) {
        const streamingIndex = stored.messages.findIndex(
          (message) => message.role === "assistant" && message.status === "streaming",
        );
        if (streamingIndex >= 0) {
          const messages = [...stored.messages];
          messages[streamingIndex] = streamingAssistant.current;
          next = { ...stored, messages };
        }
      }
      setConversation(next);
      setSystemPrompt(next.system_prompt);
      const params = parseParams(next.params_json);
      setTemperature(params.temperature);
      setMaxTokens(params.max_tokens);
      setConversationLoading(false);
      return next;
    } catch (reason) {
      if (selectedConversationId.current === id && conversationLoadVersion.current === version) {
        setConversationLoading(false);
      }
      throw reason;
    }
  };

  const selectConversation = (id: string) => {
    if (selectedConversationId.current !== id) {
      systemDialogVersion.current += 1;
      setSystemOpen(false);
      setSettingsError(null);
      setRetryTarget(null);
    }
    selectedConversationId.current = id;
    const version = ++conversationLoadVersion.current;
    setConversation(null);
    setConversationLoading(true);
    return loadConversation(id, version).catch((reason) => {
      setError(errorText(reason));
      return null;
    });
  };

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void getRuntimeStatus()
      .then((status) => active && setRuntime(status))
      .catch((reason) => active && setError(errorText(reason)));
    void listenRuntimeState((status) => active && setRuntime(status))
      .then((stopListening) => {
        if (!active) stopListening();
        else unlisten = stopListening;
      })
      .catch((reason) => active && setError(errorText(reason)));
    const initialConversationVersion = conversationLoadVersion.current;
    void listChatConversations()
      .then(async (items) => {
        if (!active || conversationLoadVersion.current !== initialConversationVersion) return;
        setConversations(items);
        if (items[0]) {
          selectedConversationId.current = items[0].id;
          setConversationLoading(true);
          await loadConversation(items[0].id, ++conversationLoadVersion.current);
        } else {
          setConversationLoading(false);
        }
      })
      .catch((reason) => {
        if (active) {
          setConversationLoading(false);
          setError(errorText(reason));
        }
      });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    const version = ++tokenizationVersion.current;
    const applyCount = (count: number, approximate: boolean) => {
      if (
        tokenizationVersion.current === version
        && draft.trim().length > 0
        && runtime.state.kind === "ready"
      ) {
        setDraftTokens(count);
        setDraftApproximate(approximate);
      }
    };
    if (!draft.trim()) {
      setDraftTokens(0);
      setDraftApproximate(false);
      return () => {
        tokenizationVersion.current += 1;
      };
    }
    if (runtime.state.kind !== "ready") {
      setDraftTokens(Math.ceil(draft.length / 4));
      setDraftApproximate(true);
      return () => {
        tokenizationVersion.current += 1;
      };
    }
    if (draftTimer.current) clearTimeout(draftTimer.current);
    draftTimer.current = setTimeout(() => {
      void tokenizeChatText(draft)
        .then((count) => applyCount(count, false))
        .catch(() => applyCount(Math.ceil(draft.length / 4), true));
    }, 400);
    return () => {
      if (draftTimer.current) clearTimeout(draftTimer.current);
      tokenizationVersion.current += 1;
    };
  }, [draft, runtime.state.kind, runtime.port, runtime.sessionId, runtime.ctx]);

  useEffect(() => {
    if (!active) {
      previouslyActive.current = false;
      systemDialogVersion.current += 1;
      setSystemOpen(false);
      setRenameTarget(null);
      setDeleteTarget(null);
      setRetryTarget(null);
      setLinkTarget(null);
      return;
    }
    if (previouslyActive.current) return;
    previouslyActive.current = true;
    let cancelled = false;
    const selectionVersion = conversationLoadVersion.current;
    void (async () => {
      const items = await listChatConversations();
      if (cancelled || conversationLoadVersion.current !== selectionVersion) return;
      setConversations(items);
      const currentId = selectedConversationId.current;
      const nextId = items.some((item) => item.id === currentId)
        ? currentId
        : items[0]?.id ?? null;
      if (!nextId) {
        selectedConversationId.current = null;
        ++conversationLoadVersion.current;
        setConversation(null);
        setConversationLoading(false);
        setSystemPrompt("");
        setTemperature(null);
        setMaxTokens(null);
        return;
      }
      const changed = nextId !== currentId;
      selectedConversationId.current = nextId;
      const version = ++conversationLoadVersion.current;
      if (changed) {
        setConversation(null);
        setConversationLoading(true);
      }
      await loadConversation(nextId, version);
    })().catch((reason) => {
      if (!cancelled) setError(errorText(reason));
    });
    return () => {
      cancelled = true;
    };
  }, [active]);

  useEffect(() => {
    if (typeof messageEnd.current?.scrollIntoView === "function") {
      messageEnd.current.scrollIntoView({ block: "end" });
    }
  }, [conversation?.messages, generating]);

  const total = runtime.ctx ?? 0;
  const historyUsage = useMemo(() => {
    return estimateHistoryUsage(conversation?.messages ?? EMPTY_MESSAGES);
  }, [conversation?.messages]);
  const used = historyUsage.tokens + draftTokens;
  const approximateContext = historyUsage.approximate || draftApproximate;
  const meterPercent = total > 0 ? Math.min(100, (used / total) * 100) : 0;
  const contextFull = total > 0 && used + CONTEXT_RESERVE > total;
  const meterTone = meterPercent > 90
    ? "bg-destructive"
    : meterPercent >= 75
      ? "bg-fit-slow"
      : "bg-muted-foreground";

  const refreshConversations = async () => {
    try {
      setConversations(await listChatConversations());
    } catch (reason) {
      setError(errorText(reason));
    }
  };

  const restoreDraftIfEmpty = (text: string) => {
    setDraft((current) => current.trim() ? current : text);
  };

  const newChat = async (keepSystemPrompt = false) => {
    try {
      const summary = await createChatConversation(runtime.modelId ?? null);
      if (keepSystemPrompt && systemPrompt.trim()) {
        await setChatSystemPrompt(summary.id, systemPrompt);
      }
      await refreshConversations();
      const selected = await selectConversation(summary.id);
      if (!selected) return;
      setDraft("");
      setError(null);
      if (window.innerWidth < 1001) setSidebarOpen(false);
    } catch (reason) {
      setError(errorText(reason));
    }
  };

  const send = async (retry?: { userMessageId: number; text: string }) => {
    if (inFlightRequest.current) return;
    if (conversationLoading) return;
    const text = retry?.text ?? draft.trim();
    if (!text) return;
    if (runtime.state.kind !== "ready") return;
    if (!retry && contextFull) {
      setError("Context is full. Start a new chat.");
      return;
    }
    if (retry) {
      const retryIndex = conversation?.messages.findIndex((message) =>
        message.id === retry.userMessageId && message.role === "user") ?? -1;
      if (retryIndex < 0 || !conversation) {
        setError("The message selected for retry is no longer available.");
        return;
      }
      const retryHistory = conversation.messages.slice(0, retryIndex + 1);
      if (total > 0 && estimateHistoryUsage(retryHistory).tokens + CONTEXT_RESERVE > total) {
        setError("Context is full. Start a new chat.");
        return;
      }
    }

    const requestToken = Symbol("chat-request");
    let terminalReceived = false;
    const releaseRequest = () => {
      if (inFlightRequest.current !== requestToken) return;
      inFlightRequest.current = null;
      stopWhenStarted.current = false;
      streamingConversationId.current = null;
      streamingAssistant.current = null;
      setGenerating(false);
      setReconciling(false);
      setLiveTokensPerSecond(null);
      setRequestId(null);
    };
    inFlightRequest.current = requestToken;
    stopWhenStarted.current = false;
    setGenerating(true);
    setReconciling(false);
    setLiveTokensPerSecond(null);
    setRequestId(null);
    setError(null);
    let active = conversation;
    let initialMessageIds = new Set<number>();
    let shouldRestoreDraft = false;
    try {
      if (!active) {
        const summary = await createChatConversation(runtime.modelId ?? null);
        active = await getChatConversation(summary.id);
        selectedConversationId.current = summary.id;
        ++conversationLoadVersion.current;
        setConversation(active);
        await refreshConversations();
      }

      if (!active) throw new Error("Could not load the active conversation.");
      const activeConversation = active;
      initialMessageIds = new Set(activeConversation.messages.map((message) => message.id));
      const retryIndex = retry
        ? activeConversation.messages.findIndex((message) =>
            message.id === retry.userMessageId && message.role === "user")
        : -1;
      if (retry && retryIndex < 0) {
        throw new Error("The message selected for retry is no longer available.");
      }
      const historyMessages = retry
        ? activeConversation.messages.slice(0, retryIndex + 1)
        : activeConversation.messages;
      const history = historyMessages
        .filter((message) => message.role === "user" || message.role === "assistant")
        .map((message) => ({ role: message.role, content: message.content }));
      const requestMessages = [
        ...(systemPrompt.trim() ? [{ role: "system" as const, content: systemPrompt.trim() }] : []),
        ...history,
        ...(!retry ? [{ role: "user" as const, content: text }] : []),
      ];
      const request: ChatRequest = {
        messages: requestMessages,
        temperature,
        max_tokens: maxTokens,
        conversation_id: activeConversation.id,
        retry_message_id: retry?.userMessageId ?? null,
      };
      const assistantMessage: StoredChatMessage = {
        id: TEMP_ASSISTANT_ID,
        conversation_id: activeConversation.id,
        role: "assistant",
        content: "",
        status: "streaming",
        prompt_tokens: null,
        completion_tokens: null,
        gen_tok_s: null,
        created_at: Math.floor(Date.now() / 1000),
      };
      streamingConversationId.current = activeConversation.id;
      streamingAssistant.current = assistantMessage;
      setConversation((current) => {
        if (!current || current.id !== activeConversation.id) return current;
        if (retry) {
          return {
            ...current,
            messages: [...current.messages.slice(0, retryIndex + 1), assistantMessage],
          };
        }
        return {
          ...current,
          messages: [
            ...current.messages,
            {
              id: 0,
              conversation_id: current.id,
              role: "user",
              content: text,
              status: "complete",
              prompt_tokens: null,
              completion_tokens: null,
              gen_tok_s: null,
              created_at: assistantMessage.created_at,
            },
            assistantMessage,
          ],
        };
      });
      setDraft("");
      if (draftInput.current) draftInput.current.style.height = "auto";

      await sendChat(request, (event: ChatEvent) => {
        if (inFlightRequest.current !== requestToken || terminalReceived) return;
        if (event.type === "started") {
          setRequestId(event.request_id);
          if (stopWhenStarted.current) void stopChat(event.request_id).catch((reason) => setError(errorText(reason)));
        }
        if (event.type === "delta") {
          if (streamingAssistant.current) {
            streamingAssistant.current = {
              ...streamingAssistant.current,
              content: streamingAssistant.current.content + event.text,
            };
          }
          setConversation((current) => current?.id === activeConversation.id ? {
            ...current,
            messages: current.messages.map((message) =>
              message.id === TEMP_ASSISTANT_ID && message.conversation_id === activeConversation.id
                ? { ...message, content: message.content + event.text }
                : message),
          } : current);
        }
        if (event.type === "timings") setLiveTokensPerSecond(event.gen_tok_s);
        if (event.type === "usage") {
          if (streamingAssistant.current) {
            streamingAssistant.current = {
              ...streamingAssistant.current,
              prompt_tokens: event.prompt_tokens,
              completion_tokens: event.completion_tokens,
            };
          }
          setConversation((current) => current?.id === activeConversation.id ? {
            ...current,
            messages: current.messages.map((message) =>
              message.id === TEMP_ASSISTANT_ID && message.conversation_id === activeConversation.id
                ? {
                    ...message,
                    prompt_tokens: event.prompt_tokens,
                    completion_tokens: event.completion_tokens,
                  }
                : message),
          } : current);
        }
        if (event.type === "finished" || event.type === "stopped" || event.type === "error") {
          terminalReceived = true;
          stopWhenStarted.current = false;
          setGenerating(false);
          setReconciling(true);
          setLiveTokensPerSecond(null);
          setRequestId(null);
          if (event.type === "error") setError(event.message);
          void refreshConversations();
          const selectionVersion = selectedConversationId.current === activeConversation.id
            ? ++conversationLoadVersion.current
            : conversationLoadVersion.current;
          void getChatConversation(activeConversation.id)
            .then((persisted) => {
              const accepted = persisted.messages.some((message) => !initialMessageIds.has(message.id));
              if (
                selectedConversationId.current === activeConversation.id
                && conversationLoadVersion.current === selectionVersion
              ) {
                setConversation(persisted);
                setConversationLoading(false);
                if (event.type === "error" && !accepted && !retry) {
                  restoreDraftIfEmpty(text);
                }
              }
            })
            .catch((reason) => setError(`Couldn't reload the conversation: ${errorText(reason)}`))
            .finally(releaseRequest);
        }
      });
    } catch (reason) {
      if (inFlightRequest.current !== requestToken || terminalReceived) return;
      terminalReceived = true;
      setError(errorText(reason));
      setGenerating(false);
      setReconciling(true);
      setLiveTokensPerSecond(null);
      setRequestId(null);
      stopWhenStarted.current = false;
      if (active) {
        const selected = selectedConversationId.current === active.id;
        const selectionVersion = selected
          ? ++conversationLoadVersion.current
          : conversationLoadVersion.current;
        try {
          const persisted = await getChatConversation(active.id);
          const accepted = persisted.messages.some((message) => !initialMessageIds.has(message.id));
          if (
            selected
            && selectedConversationId.current === active.id
            && conversationLoadVersion.current === selectionVersion
          ) {
            setConversation(persisted);
            setConversationLoading(false);
            shouldRestoreDraft = !accepted && !retry;
          }
          await refreshConversations();
        } catch (loadError) {
          setError(`${errorText(reason)}; couldn't reload the conversation: ${errorText(loadError)}`);
          shouldRestoreDraft = !retry
            && selected
            && selectedConversationId.current === active.id
            && conversationLoadVersion.current === selectionVersion;
        }
      } else {
        shouldRestoreDraft = !retry;
      }
      if (shouldRestoreDraft && (!active || selectedConversationId.current === active.id)) {
        restoreDraftIfEmpty(text);
      }
      releaseRequest();
    }
  };

  const stop = async () => {
    if (!requestId) {
      if (inFlightRequest.current) stopWhenStarted.current = true;
      return;
    }
    await stopChat(requestId).catch((reason) => setError(errorText(reason)));
  };

  useEffect(() => {
    if (!generating || !active) return undefined;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (
        event.key === "Escape"
        && !event.defaultPrevented
        && !document.querySelector('[role="dialog"][data-state="open"]')
      ) {
        event.preventDefault();
        if (requestId) {
          void stopChat(requestId).catch((reason) => setError(errorText(reason)));
        } else {
          stopWhenStarted.current = true;
        }
      }
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, [active, generating, requestId]);

  const openSystemSettings = () => {
    systemDialogVersion.current += 1;
    setSettingsError(null);
    setSettingsDraft({ systemPrompt, temperature, maxTokens });
    setSystemOpen(true);
  };

  const dismissSystemSettings = (open: boolean) => {
    if (!open) {
      systemDialogVersion.current += 1;
      setSettingsDraft({ systemPrompt, temperature, maxTokens });
      setSettingsError(null);
    }
    setSystemOpen(open);
  };

  const saveSystemPrompt = async () => {
    if (!conversation) return;
    const conversationId = conversation.id;
    const dialogVersion = systemDialogVersion.current;
    const savedSettings = { ...settingsDraft };
    try {
      await setChatSystemPrompt(conversationId, savedSettings.systemPrompt);
      await setChatParams(conversationId, savedSettings.temperature, savedSettings.maxTokens);
      if (selectedConversationId.current === conversationId) {
        setSystemPrompt(savedSettings.systemPrompt);
        setTemperature(savedSettings.temperature);
        setMaxTokens(savedSettings.maxTokens);
      }
      if (
        systemDialogVersion.current === dialogVersion
        && selectedConversationId.current === conversationId
      ) {
        setSettingsError(null);
        setSystemOpen(false);
      }
    } catch (reason) {
      if (systemDialogVersion.current === dialogVersion) {
        setSettingsError(`Couldn't save chat settings: ${errorText(reason)}`);
      }
      try {
        const persisted = await getChatConversation(conversationId);
        if (selectedConversationId.current === conversationId) {
          setSystemPrompt(persisted.system_prompt);
          const params = parseParams(persisted.params_json);
          setTemperature(params.temperature);
          setMaxTokens(params.max_tokens);
        }
      } catch (loadError) {
        if (systemDialogVersion.current === dialogVersion) {
          setSettingsError(`Couldn't save chat settings: ${errorText(reason)}. Couldn't reload saved settings: ${errorText(loadError)}`);
        }
      }
    }
  };

  const copyText = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
    } catch (reason) {
      setError(`Couldn't copy the message: ${errorText(reason)}`);
    }
  };

  const exportConversation = async (
    item: ChatConversationSummary,
    format: "markdown" | "json",
  ) => {
    try {
      await exportChat(item.id, item.title, format);
    } catch (reason) {
      setError(`Couldn't export the conversation: ${errorText(reason)}`);
    }
  };

  const retry = (userMessageId: number, text: string) => {
    const messages = conversation?.messages ?? EMPTY_MESSAGES;
    const index = messages.findIndex((message) => message.id === userMessageId && message.role === "user");
    if (index < 0) {
      setError("The message selected for retry is no longer available.");
      return;
    }
    const laterExchanges = messages
      .slice(index + 1)
      .filter((message) => message.role === "user")
      .length;
    if (laterExchanges > 0) {
      setRetryTarget({ userMessageId, text, laterExchanges });
      return;
    }
    void send({ userMessageId, text });
  };

  const rename = async () => {
    if (!renameTarget) return;
    try {
      await renameChatConversation(renameTarget.id, renameTitle.trim() || renameTarget.title);
      await refreshConversations();
      if (conversation?.id === renameTarget.id) {
        await loadConversation(renameTarget.id);
      }
      setRenameTarget(null);
    } catch (reason) {
      setError(`Couldn't rename the conversation: ${errorText(reason)}`);
    }
  };

  const remove = async () => {
    if (!deleteTarget) return;
    try {
      await deleteChatConversation(deleteTarget.id);
      setDeleteTarget(null);
      setMenuFor(null);
      await refreshConversations();
      if (selectedConversationId.current === deleteTarget.id) {
        selectedConversationId.current = null;
        ++conversationLoadVersion.current;
        setConversation(null);
        setConversationLoading(false);
      }
    } catch (reason) {
      setError(`Couldn't delete the conversation: ${errorText(reason)}`);
    }
  };

  const statusKind = runtime.state.kind;
  const statusLabel =
    statusKind === "ready" ? "Ready"
      : statusKind === "starting" ? "Starting"
        : statusKind === "stopping" ? "Stopping"
          : statusKind === "failed" ? "Stopped"
            : "Stopped";

  return (
    <div className={cn(
      "relative flex min-h-0 min-w-0 flex-1 overflow-hidden rounded-lg border border-border bg-card",
      !active && "hidden",
    )}>
      {sidebarOpen && (
        <button
          type="button"
          aria-label="Close conversation list"
          className="absolute inset-0 z-20 hidden bg-foreground/20 max-[1000px]:block"
          onClick={() => setSidebarOpen(false)}
        />
      )}
      {sidebarOpen && (
        <aside className="absolute inset-y-0 left-0 z-30 flex w-[min(80vw,280px)] shrink-0 flex-col border-r border-border bg-muted/30 shadow-lg min-[1001px]:static min-[1001px]:w-[240px] min-[1001px]:max-w-[32vw] min-[1001px]:shadow-none">
          <div className="flex items-center gap-2 p-3">
            <Button className="flex-1" onClick={() => void newChat(false)}>
              <MessageSquarePlus className="h-4 w-4" />
              New chat
            </Button>
            <Button size="icon" variant="ghost" aria-label="Hide conversations" onClick={() => setSidebarOpen(false)}>
              <Menu className="h-4 w-4" />
            </Button>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto p-2">
            {conversations.length === 0 && (
              <p className="px-3 py-4 text-sm text-muted-foreground">Say hello.</p>
            )}
            {conversations.map((item) => (
              <div key={item.id} className="relative">
                <button
                  type="button"
                  onClick={() => {
                    void selectConversation(item.id);
                    if (window.innerWidth < 1001) setSidebarOpen(false);
                  }}
                  className={cn(
                    "flex w-full min-w-0 flex-col rounded-md px-3 py-2 text-left hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                    conversation?.id === item.id && "bg-accent",
                  )}
                >
                  <span className="truncate text-sm font-medium">{item.title}</span>
                  <span className="text-xs text-muted-foreground">{relativeTime(item.updated_at)}</span>
                </button>
                <button
                  type="button"
                  aria-label={`Actions for ${item.title}`}
                  className="absolute right-1 top-2 rounded p-1 text-muted-foreground hover:bg-muted"
                  onClick={() => setMenuFor(menuFor === item.id ? null : item.id)}
                >
                  <MoreHorizontal className="h-4 w-4" />
                </button>
                {menuFor === item.id && (
                  <div className="absolute right-2 top-9 z-20 w-40 rounded-md border border-border bg-popover p-1 shadow-lg">
                    <button className="w-full rounded px-2 py-1.5 text-left text-sm hover:bg-accent" onClick={() => { setRenameTarget(item); setRenameTitle(item.title); setMenuFor(null); }}>
                      <Pencil className="mr-2 inline h-4 w-4" />Rename
                    </button>
                    <button className="w-full rounded px-2 py-1.5 text-left text-sm hover:bg-accent" onClick={() => void exportConversation(item, "markdown")}>
                      <Download className="mr-2 inline h-4 w-4" />Export Markdown
                    </button>
                    <button className="w-full rounded px-2 py-1.5 text-left text-sm hover:bg-accent" onClick={() => void exportConversation(item, "json")}>
                      <Download className="mr-2 inline h-4 w-4" />Export JSON
                    </button>
                    <button className="w-full rounded px-2 py-1.5 text-left text-sm text-destructive hover:bg-danger-soft" onClick={() => { setDeleteTarget(item); setMenuFor(null); }}>
                      <Trash2 className="mr-2 inline h-4 w-4" />Delete
                    </button>
                  </div>
                )}
              </div>
            ))}
          </div>
        </aside>
      )}

      <section className="flex min-h-0 min-w-0 flex-1 flex-col">
        <header className="flex min-h-14 shrink-0 flex-wrap items-center gap-2 border-b border-border px-3 py-2">
          <Button
            size="icon"
            variant="ghost"
            aria-label={sidebarOpen ? "Hide conversations" : "Show conversations"}
            aria-expanded={sidebarOpen}
            onClick={() => setSidebarOpen(!sidebarOpen)}
          >
            <Menu className="h-4 w-4" />
          </Button>
          <div className="flex min-w-0 items-center gap-2">
            <span className="max-w-48 truncate rounded-full border border-border px-2 py-1 text-xs font-medium">
              {runtime.modelId ?? "Local model"}
            </span>
            <span className="flex items-center gap-1 text-xs text-muted-foreground">
              <span className={cn("h-2 w-2 rounded-full", statusKind === "ready" ? "bg-fit-good" : "bg-muted-foreground")} />
              {statusLabel}
            </span>
          </div>
          {runtime.state.kind !== "stopped" && runtime.sessionId != null && (
            <Button size="sm" variant="outline" onClick={() => void stopRuntime(runtime.sessionId ?? undefined).catch((reason) => setError(errorText(reason)))}>
              Stop model
            </Button>
          )}
          <Button size="sm" variant="outline" disabled={!conversation} onClick={openSystemSettings}>
            <Settings2 className="h-4 w-4" />System
          </Button>
          <div className="ml-auto min-w-32 max-w-64 flex-1" title="Your conversation so far plus your draft. When it is full, start a new chat.">
            <div className="mb-1 flex justify-between gap-2 text-xs">
              <span className="text-muted-foreground">Context</span>
              <span className="whitespace-nowrap">
                {approximateContext ? "about " : ""}{used.toLocaleString()} / {total.toLocaleString()} tokens
              </span>
            </div>
            <div className="h-2 overflow-hidden rounded-full bg-muted">
              <div className={cn("h-full rounded-full", meterTone)} style={{ width: `${meterPercent}%` }} />
            </div>
          </div>
        </header>

        {(statusKind === "stopped" || statusKind === "failed") && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-muted px-3 py-2 text-sm">
            <span>No model running. Start a model to chat.</span>
            <div className="flex gap-2">
              <Button size="sm" variant="secondary" title="Coming soon" disabled>Quick start</Button>
              <Button size="sm" variant="outline" onClick={onGoToModels}>Go to Models</Button>
            </div>
          </div>
        )}
        {statusKind === "failed" && (
          <div className="flex items-center gap-2 border-b border-destructive bg-danger-soft px-3 py-2 text-sm">
            <AlertTriangle className="h-4 w-4" />
            The model stopped unexpectedly. Restart
            <Button size="sm" variant="outline" onClick={onGoToModels}>Restart</Button>
          </div>
        )}
        {contextFull && (
          <div className="flex items-center justify-between gap-2 border-b border-destructive bg-danger-soft px-3 py-2 text-sm">
            <span>Context is full. Start a new chat</span>
            <Button size="sm" onClick={() => void newChat(true)}>New chat</Button>
          </div>
        )}
        {error && (
          <div role="alert" className="border-b border-destructive bg-danger-soft px-3 py-2 text-sm text-destructive">{error}</div>
        )}

        <div role="log" aria-busy={generating} className="min-h-0 flex-1 overflow-y-auto px-3 py-4 sm:px-6">
          {!conversation && (
            <div className="flex h-full items-center justify-center">
              <div className="text-center">
                <p className="text-lg font-semibold">Say hello</p>
                <p className="mt-1 text-sm text-muted-foreground">Start a local conversation.</p>
              </div>
            </div>
          )}
          {conversation?.messages.map((message, messageIndex) => {
            const previousUser = message.role === "assistant"
              ? [...conversation.messages.slice(0, messageIndex)]
                .reverse()
                .find((candidate) => candidate.role === "user")
              : undefined;
            return (
            <div key={message.id} className={cn("mb-4 flex min-w-0", message.role === "user" ? "justify-end" : "justify-start")}>
              <article className={cn(
                "min-w-0 max-w-[88%] rounded-lg border px-3 py-2",
                message.role === "user" ? "border-primary/30 bg-primary-soft" : "border-border bg-background",
              )}>
                {message.role === "assistant" ? (
                  <div className="break-words text-sm [&_pre]:overflow-x-auto [&_pre]:rounded-md [&_pre]:border [&_pre]:border-border [&_pre]:p-3 [&_table]:block [&_table]:overflow-x-auto [&_code]:font-mono [&_code]:text-xs">
                    <ReactMarkdown
                      remarkPlugins={[remarkGfm]}
                      components={{
                        img: () => <span>[image blocked: Aangan is offline]</span>,
                        a: ({ href, children }) => (
                          <button
                            type="button"
                            className="break-all underline"
                            onClick={() => {
                              setLinkError(null);
                              setLinkTarget(href ?? String(children));
                            }}
                          >
                            {children} ({href})
                          </button>
                        ),
                      }}
                    >
                      {message.content}
                    </ReactMarkdown>
                  </div>
                ) : (
                  <p className="whitespace-pre-wrap break-words text-sm">{message.content}</p>
                )}
                {message.role === "assistant" && (
                  <div className="mt-2 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                    <span>
                      {chatFooter(message)}
                      {(message.status === "stopped" || message.status === "error" || message.status === "interrupted") && previousUser && (
                        <button
                          type="button"
                          className="ml-2 inline-flex items-center gap-1 underline"
                          onClick={() => retry(previousUser.id, previousUser.content)}
                        >
                          <RotateCcw className="h-3 w-3" />Retry
                        </button>
                      )}
                    </span>
                    <button type="button" aria-label="Copy assistant message" onClick={() => void copyText(message.content)}>
                      <Copy className="h-3.5 w-3.5" />
                    </button>
                  </div>
                )}
              </article>
            </div>
            );
          })}
          <div ref={messageEnd} />
        </div>

        <form
          className="shrink-0 border-t border-border p-3"
          onSubmit={(event) => {
            event.preventDefault();
            void send();
          }}
        >
          <div className="flex items-end gap-2">
            <textarea
              ref={draftInput}
              aria-label="Chat message"
              className="max-h-32 min-h-10 min-w-0 flex-1 resize-none overflow-y-auto rounded-md border border-input bg-background px-3 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              rows={1}
              value={draft}
              disabled={runtime.state.kind !== "ready" || generating || reconciling || conversationLoading}
              onChange={(event) => {
                setDraft(event.target.value);
                event.target.style.height = "auto";
                event.target.style.height = `${Math.min(event.target.scrollHeight, 128)}px`;
              }}
              onKeyDown={(event) => {
                if (event.key === "Escape" && generating) {
                  event.preventDefault();
                  void stop();
                }
                if (event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault();
                  void send();
                }
              }}
              placeholder={
                reconciling
                  ? "Saving conversation..."
                  : conversationLoading
                  ? "Loading conversation..."
                  : runtime.state.kind === "ready"
                    ? "Message..."
                    : "Start a model to chat"
              }
            />
            {generating ? (
              <Button type="button" variant="destructive" onClick={() => void stop()}>
                <Square className="h-4 w-4" />
                Stop
              </Button>
            ) : (
              <Button type="submit" disabled={runtime.state.kind !== "ready" || !draft.trim() || contextFull || reconciling || conversationLoading}>
                <Send className="h-4 w-4" />{reconciling ? "Saving..." : "Send"}
              </Button>
            )}
          </div>
          <div className="mt-1 flex justify-between gap-2 text-xs text-muted-foreground">
            <span>Enter to send, Shift+Enter for a new line, Esc to stop</span>
            {generating && liveTokensPerSecond != null && (
              <span>{liveTokensPerSecond.toFixed(1)} tokens/s</span>
            )}
          </div>
        </form>
      </section>

      <Dialog open={systemOpen} onOpenChange={dismissSystemSettings}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>System prompt</DialogTitle>
            <DialogDescription>Saved with this conversation.</DialogDescription>
          </DialogHeader>
          <textarea
            aria-label="System prompt"
            className="min-h-24 resize-y rounded-md border border-input bg-background p-3 text-sm"
            value={settingsDraft.systemPrompt}
            onChange={(event) => setSettingsDraft((draftSettings) => ({
              ...draftSettings,
              systemPrompt: event.target.value,
            }))}
          />
          <label className="text-sm">Temperature
            <input className="mt-1 w-full" type="number" min="0" max="2" step="0.1" value={settingsDraft.temperature ?? ""} onChange={(event) => setSettingsDraft((draftSettings) => ({
              ...draftSettings,
              temperature: event.target.value === "" ? null : Number(event.target.value),
            }))} />
          </label>
          <label className="text-sm">Max reply length
            <input className="mt-1 w-full" type="number" min="1" value={settingsDraft.maxTokens ?? ""} onChange={(event) => setSettingsDraft((draftSettings) => ({
              ...draftSettings,
              maxTokens: event.target.value === "" ? null : Number(event.target.value),
            }))} />
          </label>
          {settingsError && <p role="alert" className="text-sm text-destructive">{settingsError}</p>}
          <DialogFooter>
            <Button variant="outline" onClick={() => dismissSystemSettings(false)}>Cancel</Button>
            <Button onClick={() => void saveSystemPrompt()}>Save</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={retryTarget != null} onOpenChange={(open) => !open && setRetryTarget(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Retry an earlier exchange?</DialogTitle>
            <DialogDescription>
              Retrying will permanently discard {retryTarget?.laterExchanges} later{" "}
              {retryTarget?.laterExchanges === 1 ? "exchange" : "exchanges"} from this conversation.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setRetryTarget(null)}>Cancel</Button>
            <Button
              variant="destructive"
              onClick={() => {
                if (!retryTarget) return;
                const target = retryTarget;
                setRetryTarget(null);
                void send(target);
              }}
            >
              Retry and discard later messages
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={renameTarget != null} onOpenChange={(open) => !open && setRenameTarget(null)}>
        <DialogContent>
          <DialogHeader><DialogTitle>Rename conversation</DialogTitle></DialogHeader>
          <input aria-label="Conversation title" className="rounded-md border border-input bg-background px-3 py-2 text-sm" value={renameTitle} onChange={(event) => setRenameTitle(event.target.value)} />
          <DialogFooter><Button variant="outline" onClick={() => setRenameTarget(null)}>Cancel</Button><Button onClick={() => void rename()}>Rename</Button></DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={deleteTarget != null} onOpenChange={(open) => !open && setDeleteTarget(null)}>
        <DialogContent>
          <DialogHeader><DialogTitle>Delete conversation?</DialogTitle><DialogDescription>This permanently deletes the conversation from this PC.</DialogDescription></DialogHeader>
          <DialogFooter><Button variant="outline" onClick={() => setDeleteTarget(null)}>Cancel</Button><Button variant="destructive" onClick={() => void remove()}>Delete</Button></DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={linkTarget != null} onOpenChange={(open) => !open && setLinkTarget(null)}>
        <DialogContent>
          <DialogHeader><DialogTitle>Open link?</DialogTitle><DialogDescription className="break-all">{linkTarget}</DialogDescription></DialogHeader>
          {linkError && <p role="alert" className="text-sm text-destructive">{linkError}</p>}
          <DialogFooter>
            <Button variant="outline" onClick={() => setLinkTarget(null)}>Cancel</Button>
            <Button onClick={() => {
              const target = linkTarget;
              if (!target) return;
              let parsed: URL;
              try {
                parsed = new URL(target);
              } catch {
                setLinkError("This link is not a valid URL.");
                return;
              }
              if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
                setLinkError("Only HTTP and HTTPS links can be opened.");
                return;
              }
              void openUrl(parsed.href)
                .then(() => setLinkTarget(null))
                .catch((reason: unknown) => setLinkError(`Couldn't open the link: ${errorText(reason)}`));
            }}>Open link</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
