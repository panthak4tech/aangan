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

export function ChatView({ onGoToModels }: { onGoToModels: () => void }) {
  const [conversations, setConversations] = useState<ChatConversationSummary[]>([]);
  const [conversation, setConversation] = useState<ChatConversation | null>(null);
  const [runtime, setRuntime] = useState<RuntimeStatus>({
    state: { kind: "stopped" },
    port: null,
    apiKeyVisible: false,
  });
  const [draft, setDraft] = useState("");
  const [draftTokens, setDraftTokens] = useState(0);
  const [draftApproximate, setDraftApproximate] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [liveTokensPerSecond, setLiveTokensPerSecond] = useState<number | null>(null);
  const [requestId, setRequestId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [systemOpen, setSystemOpen] = useState(false);
  const [systemPrompt, setSystemPrompt] = useState("");
  const [temperature, setTemperature] = useState<number | null>(null);
  const [maxTokens, setMaxTokens] = useState<number | null>(null);
  const [menuFor, setMenuFor] = useState<string | null>(null);
  const [renameTarget, setRenameTarget] = useState<ChatConversationSummary | null>(null);
  const [renameTitle, setRenameTitle] = useState("");
  const [deleteTarget, setDeleteTarget] = useState<ChatConversationSummary | null>(null);
  const [linkTarget, setLinkTarget] = useState<string | null>(null);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const draftTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const messageEnd = useRef<HTMLDivElement | null>(null);
  const draftInput = useRef<HTMLTextAreaElement | null>(null);

  const loadConversation = async (id: string) => {
    const next = await getChatConversation(id);
    setConversation(next);
    setSystemPrompt(next.system_prompt);
    try {
      const params = JSON.parse(next.params_json) as { temperature?: number | null; max_tokens?: number | null };
      setTemperature(params.temperature ?? null);
      setMaxTokens(params.max_tokens ?? null);
    } catch {
      setTemperature(null);
      setMaxTokens(null);
    }
  };

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void getRuntimeStatus().then((status) => active && setRuntime(status)).catch(() => undefined);
    void listenRuntimeState((status) => active && setRuntime(status))
      .then((stopListening) => {
        if (!active) stopListening();
        else unlisten = stopListening;
      })
      .catch(() => undefined);
    void listChatConversations()
      .then(async (items) => {
        if (!active) return;
        setConversations(items);
        if (items[0]) await loadConversation(items[0].id);
      })
      .catch((reason) => active && setError(errorText(reason)));
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!draft.trim()) {
      setDraftTokens(0);
      setDraftApproximate(false);
      return;
    }
    if (runtime.state.kind !== "ready") {
      setDraftTokens(Math.ceil(draft.length / 4));
      setDraftApproximate(true);
      return;
    }
    if (draftTimer.current) clearTimeout(draftTimer.current);
    draftTimer.current = setTimeout(() => {
      void tokenizeChatText(draft)
        .then((count) => {
          setDraftTokens(count);
          setDraftApproximate(false);
        })
        .catch(() => {
          setDraftTokens(Math.ceil(draft.length / 4));
          setDraftApproximate(true);
        });
    }, 400);
    return () => {
      if (draftTimer.current) clearTimeout(draftTimer.current);
    };
  }, [draft, runtime.state.kind]);

  useEffect(() => {
    if (typeof messageEnd.current?.scrollIntoView === "function") {
      messageEnd.current.scrollIntoView({ block: "end" });
    }
  }, [conversation?.messages, generating]);

  const total = runtime.ctx ?? 0;
  const lastUsage = useMemo(() => {
    const finishedMessages = conversation?.messages.filter(
      (message) => message.role === "assistant" && message.status === "complete",
    ) ?? [];
    const finished = finishedMessages[finishedMessages.length - 1];
    if (!finished) return 0;
    return (finished.prompt_tokens ?? 0) + (finished.completion_tokens ?? 0);
  }, [conversation]);
  const used = lastUsage + draftTokens;
  const meterPercent = total > 0 ? Math.min(100, (used / total) * 100) : 0;
  const contextFull = total > 0 && used + CONTEXT_RESERVE > total;
  const meterTone = meterPercent > 90
    ? "bg-destructive"
    : meterPercent >= 75
      ? "bg-fit-slow"
      : "bg-primary";

  const refreshConversations = async () => {
    const items = await listChatConversations();
    setConversations(items);
  };

  const newChat = async (keepSystemPrompt = false) => {
    const summary = await createChatConversation(runtime.modelId ?? null);
    if (keepSystemPrompt && systemPrompt.trim()) {
      await setChatSystemPrompt(summary.id, systemPrompt);
    }
    await refreshConversations();
    await loadConversation(summary.id);
    setDraft("");
    setError(null);
  };

  const send = async (retryText?: string) => {
    if (generating) return;
    const text = retryText ?? draft.trim();
    if (!text) return;
    if (runtime.state.kind !== "ready") return;
    if (contextFull) {
      setError("Context is full. Start a new chat.");
      return;
    }
    let active = conversation;
    if (!active) {
      const summary = await createChatConversation(runtime.modelId ?? null);
      active = await getChatConversation(summary.id);
      setConversation(active);
      await refreshConversations();
    }
    setDraft("");
    if (draftInput.current) draftInput.current.style.height = "auto";
    setError(null);
    setGenerating(true);
    setLiveTokensPerSecond(null);
    setConversation((current) => current ? {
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
          created_at: Math.floor(Date.now() / 1000),
        },
        {
          id: TEMP_ASSISTANT_ID,
          conversation_id: current.id,
          role: "assistant",
          content: "",
          status: "streaming",
          prompt_tokens: null,
          completion_tokens: null,
          gen_tok_s: null,
          created_at: Math.floor(Date.now() / 1000),
        },
      ],
    } : current);

    const history = active.messages
      .filter((message) => message.role === "user" || message.role === "assistant")
      .map((message) => ({
        role: message.role,
        content: message.content,
      }));
    const messages = [
      ...(systemPrompt.trim() ? [{ role: "system" as const, content: systemPrompt.trim() }] : []),
      ...history,
      { role: "user" as const, content: text },
    ];
    const request: ChatRequest = {
      messages,
      temperature,
      max_tokens: maxTokens,
      conversation_id: active.id,
    };

    try {
      await sendChat(request, (event: ChatEvent) => {
        if (event.type === "started") setRequestId(event.request_id);
        if (event.type === "conversation") {
          void loadConversation(event.conversationId).catch((reason) => setError(errorText(reason)));
        }
        if (event.type === "delta") {
          setConversation((current) => current ? {
            ...current,
            messages: current.messages.map((message) =>
              message.id === TEMP_ASSISTANT_ID
                ? { ...message, content: message.content + event.text }
                : message),
          } : current);
        }
        if (event.type === "timings") setLiveTokensPerSecond(event.gen_tok_s);
        if (event.type === "usage") {
          setConversation((current) => current ? {
            ...current,
            messages: current.messages.map((message) =>
              message.id === TEMP_ASSISTANT_ID
                ? {
                    ...message,
                    prompt_tokens: event.prompt_tokens,
                    completion_tokens: event.completion_tokens,
                  }
                : message),
          } : current);
        }
        if (event.type === "finished" || event.type === "stopped" || event.type === "error") {
          setGenerating(false);
          setLiveTokensPerSecond(null);
          setRequestId(null);
          if (event.type === "error") setError(event.message);
          void refreshConversations();
          if (active) void loadConversation(active.id);
        }
      });
    } catch (reason) {
      setError(errorText(reason));
      setGenerating(false);
      setRequestId(null);
    }
  };

  const stop = async () => {
    if (!requestId) return;
    await stopChat(requestId).catch((reason) => setError(errorText(reason)));
  };

  const saveSystemPrompt = async () => {
    if (!conversation) return;
    await setChatSystemPrompt(conversation.id, systemPrompt);
    await setChatParams(conversation.id, temperature, maxTokens);
  };

  const copyText = async (text: string) => {
    await navigator.clipboard.writeText(text);
  };

  const retry = () => {
    const users = conversation?.messages.filter((message) => message.role === "user") ?? [];
    const lastUser = users[users.length - 1];
    if (lastUser) void send(lastUser.content);
  };

  const rename = async () => {
    if (!renameTarget) return;
    await renameChatConversation(renameTarget.id, renameTitle.trim() || renameTarget.title);
    await refreshConversations();
    if (conversation?.id === renameTarget.id) {
      await loadConversation(renameTarget.id);
    }
    setRenameTarget(null);
  };

  const remove = async () => {
    if (!deleteTarget) return;
    await deleteChatConversation(deleteTarget.id);
    setDeleteTarget(null);
    setMenuFor(null);
    await refreshConversations();
    if (conversation?.id === deleteTarget.id) setConversation(null);
  };

  const statusKind = runtime.state.kind;
  const statusLabel =
    statusKind === "ready" ? "Ready"
      : statusKind === "starting" ? "Starting"
        : statusKind === "stopping" ? "Stopping"
          : statusKind === "failed" ? "Stopped"
            : "Stopped";

  return (
    <div className="flex min-h-0 min-w-0 flex-1 overflow-hidden rounded-lg border border-border bg-card">
      {sidebarOpen && (
        <aside className="flex w-[240px] max-w-[32vw] shrink-0 flex-col border-r border-border bg-muted/30 max-[1000px]:hidden">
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
                  onClick={() => void loadConversation(item.id)}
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
                    <button className="w-full rounded px-2 py-1.5 text-left text-sm hover:bg-accent" onClick={() => void exportChat(item.id, item.title, "markdown")}>
                      <Download className="mr-2 inline h-4 w-4" />Export Markdown
                    </button>
                    <button className="w-full rounded px-2 py-1.5 text-left text-sm hover:bg-accent" onClick={() => void exportChat(item.id, item.title, "json")}>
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
          {!sidebarOpen && (
            <Button size="icon" variant="ghost" aria-label="Show conversations" onClick={() => setSidebarOpen(true)}>
              <Menu className="h-4 w-4" />
            </Button>
          )}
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
            <Button size="sm" variant="outline" onClick={() => void stopRuntime(runtime.sessionId ?? undefined)}>
              Stop model
            </Button>
          )}
          <Button size="sm" variant="outline" onClick={() => setSystemOpen(true)}>
            <Settings2 className="h-4 w-4" />System
          </Button>
          <div className="ml-auto min-w-32 max-w-64 flex-1" title="Your conversation so far plus your draft. When it is full, start a new chat.">
            <div className="mb-1 flex justify-between gap-2 text-xs">
              <span className="text-muted-foreground">Context</span>
              <span className="whitespace-nowrap">
                {draftApproximate ? "about " : ""}{used.toLocaleString()} / {total.toLocaleString()} tokens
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
          <div className="border-b border-destructive bg-danger-soft px-3 py-2 text-sm text-destructive">{error}</div>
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
          {conversation?.messages.map((message) => (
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
                            onClick={() => setLinkTarget(href ?? String(children))}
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
                      {(message.status === "stopped" || message.status === "error") && (
                        <button type="button" className="ml-2 inline-flex items-center gap-1 underline" onClick={retry}>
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
          ))}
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
              disabled={runtime.state.kind !== "ready" || generating}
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
              placeholder={runtime.state.kind === "ready" ? "Message..." : "Start a model to chat"}
            />
            {generating ? (
              <Button type="button" variant="destructive" onClick={() => void stop()}>
                <Square className="h-4 w-4" />
                Stop
              </Button>
            ) : (
              <Button type="submit" disabled={runtime.state.kind !== "ready" || !draft.trim() || contextFull}>
                <Send className="h-4 w-4" />Send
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

      <Dialog open={systemOpen} onOpenChange={setSystemOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>System prompt</DialogTitle>
            <DialogDescription>Saved with this conversation.</DialogDescription>
          </DialogHeader>
          <textarea
            aria-label="System prompt"
            className="min-h-24 resize-y rounded-md border border-input bg-background p-3 text-sm"
            value={systemPrompt}
            onChange={(event) => setSystemPrompt(event.target.value)}
          />
          <label className="text-sm">Temperature
            <input className="mt-1 w-full" type="number" min="0" max="2" step="0.1" value={temperature ?? ""} onChange={(event) => setTemperature(event.target.value === "" ? null : Number(event.target.value))} />
          </label>
          <label className="text-sm">Max reply length
            <input className="mt-1 w-full" type="number" min="1" value={maxTokens ?? ""} onChange={(event) => setMaxTokens(event.target.value === "" ? null : Number(event.target.value))} />
          </label>
          <DialogFooter>
            <Button variant="outline" onClick={() => setSystemOpen(false)}>Cancel</Button>
            <Button onClick={() => void saveSystemPrompt().finally(() => setSystemOpen(false))}>Save</Button>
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
          <DialogFooter>
            <Button variant="outline" onClick={() => setLinkTarget(null)}>Cancel</Button>
            <Button onClick={() => void openUrl(linkTarget ?? "").finally(() => setLinkTarget(null))}>Open link</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
