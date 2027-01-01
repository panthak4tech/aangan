import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ChatView } from "@/app/views/ChatView";
import {
  createChatConversation,
  deleteChatConversation,
  exportChat,
  getChatConversation,
  getRuntimeStatus,
  listenRuntimeState,
  listChatConversations,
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
  ChatRequest,
  ChatConversation,
  ChatConversationSummary,
  StoredChatMessage,
} from "@/api/types";
import { openUrl } from "@tauri-apps/plugin-opener";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(),
}));

vi.mock("@/api/api", () => ({
  createChatConversation: vi.fn(),
  deleteChatConversation: vi.fn(),
  exportChat: vi.fn(),
  getChatConversation: vi.fn(),
  getRuntimeStatus: vi.fn(),
  listenRuntimeState: vi.fn(),
  listChatConversations: vi.fn(),
  renameChatConversation: vi.fn(),
  sendChat: vi.fn(),
  setChatParams: vi.fn(),
  setChatSystemPrompt: vi.fn(),
  stopChat: vi.fn(),
  stopRuntime: vi.fn(),
  tokenizeChatText: vi.fn(),
}));

const summary = (id: string, title: string): ChatConversationSummary => ({
  id,
  title,
  model_id: "model-a",
  updated_at: 1,
});

const message = (
  id: number,
  role: "user" | "assistant",
  content: string,
  status: StoredChatMessage["status"] = "complete",
): StoredChatMessage => ({
  id,
  conversation_id: "conversation-a",
  role,
  content,
  status,
  prompt_tokens: null,
  completion_tokens: null,
  gen_tok_s: null,
  created_at: id,
});

const conversation = (
  id: string,
  title: string,
  messages: StoredChatMessage[] = [],
): ChatConversation => ({
  ...summary(id, title),
  system_prompt: "",
  params_json: "{}",
  created_at: 1,
  messages: messages.map((item) => ({ ...item, conversation_id: id })),
});

const initialWindowWidth = window.innerWidth;

describe("ChatView", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(getRuntimeStatus).mockResolvedValue({
      state: { kind: "ready" },
      port: 4242,
      apiKeyVisible: true,
      modelId: "model-a",
      ctx: 4096,
    });
    vi.mocked(listenRuntimeState).mockResolvedValue(() => undefined);
    vi.mocked(listChatConversations).mockResolvedValue([]);
    vi.mocked(getChatConversation).mockImplementation(async (id) => conversation(id, id));
    vi.mocked(createChatConversation).mockResolvedValue(summary("conversation-a", "A"));
    vi.mocked(tokenizeChatText).mockResolvedValue(3900);
    vi.mocked(sendChat).mockResolvedValue("request-1");
    vi.mocked(stopChat).mockResolvedValue();
    vi.mocked(stopRuntime).mockResolvedValue({
      state: { kind: "stopped" },
      port: null,
      apiKeyVisible: false,
    });
    vi.mocked(setChatSystemPrompt).mockResolvedValue();
    vi.mocked(setChatParams).mockResolvedValue();
    vi.mocked(renameChatConversation).mockResolvedValue();
    vi.mocked(deleteChatConversation).mockResolvedValue();
    vi.mocked(exportChat).mockResolvedValue(null);
    vi.mocked(openUrl).mockResolvedValue();
  });

  afterEach(() => {
    vi.useRealTimers();
    Object.defineProperty(window, "innerWidth", {
      configurable: true,
      value: initialWindowWidth,
    });
  });

  it("blocks sending with the context reserve and shows the context banner", async () => {
    render(<ChatView onGoToModels={() => undefined} />);

    await screen.findByText("Ready");
    const draft = await screen.findByRole("textbox", { name: "Chat message" });
    fireEvent.change(draft, { target: { value: "A draft that consumes nearly the whole context" } });

    await waitFor(() => expect(screen.getByText(/3,900 \/ 4,096 tokens/i)).toBeTruthy());
    expect(screen.getByText(/Context is full\. Start a new chat/i)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
  });

  it("counts stopped exchanges not covered by the latest usage record", async () => {
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "A")]);
    vi.mocked(getChatConversation).mockResolvedValue(conversation("conversation-a", "A", [
      message(1, "user", "12345"),
      message(2, "assistant", "abcdefghij", "stopped"),
    ]));
    render(<ChatView onGoToModels={() => undefined} />);

    expect(await screen.findByText("about 5 / 4,096 tokens")).toBeTruthy();
    expect(screen.getByText("Stopped")).toBeTruthy();
  });

  it("keeps a streaming exchange controllable through navigation and preserves selection", async () => {
    const aSummary = summary("conversation-a", "A");
    const bSummary = summary("conversation-b", "B");
    let storedA = conversation("conversation-a", "A");
    let emit: ((event: ChatEvent) => void) | undefined;
    vi.mocked(listChatConversations).mockResolvedValue([aSummary, bSummary]);
    vi.mocked(getChatConversation).mockImplementation(async (id) => (
      id === "conversation-a"
        ? storedA
        : conversation("conversation-b", "B", [message(20, "user", "B stays selected")])
    ));
    vi.mocked(sendChat).mockImplementation(async (_request, onEvent) => {
      emit = onEvent;
      return "request-stream";
    });

    const { rerender } = render(<ChatView active onGoToModels={() => undefined} />);
    await screen.findByText("A");
    fireEvent.change(screen.getByRole("textbox", { name: "Chat message" }), {
      target: { value: "Question for A" },
    });
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Chat message" }), { key: "Enter" });
    await waitFor(() => expect(sendChat).toHaveBeenCalledOnce());

    storedA = conversation("conversation-a", "A", [
      message(10, "user", "Question for A"),
      message(11, "assistant", "", "streaming"),
    ]);
    expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy();

    rerender(<ChatView active={false} onGoToModels={() => undefined} />);
    rerender(<ChatView active onGoToModels={() => undefined} />);
    expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy();
    fireEvent.keyDown(document, { key: "Escape" });
    emit?.({ type: "started", request_id: "request-stream" });
    await waitFor(() => expect(stopChat).toHaveBeenCalledWith("request-stream"));
    emit?.({ type: "conversation", conversationId: "conversation-a" });
    emit?.({ type: "delta", text: "first " });
    emit?.({ type: "delta", text: "reply" });
    expect(await screen.findByText("first reply")).toBeTruthy();

    fireEvent.click(screen.getByText("B", { selector: "span.truncate" }));
    expect(await screen.findByText("B stays selected")).toBeTruthy();
    emit?.({ type: "delta", text: " continues" });
    expect(screen.getByRole("button", { name: "Stop" })).toBeTruthy();

    fireEvent.click(screen.getByText("A", { selector: "span.truncate" }));
    expect(await screen.findByText("first reply continues")).toBeTruthy();

    fireEvent.click(screen.getByText("B", { selector: "span.truncate" }));
    expect(await screen.findByText("B stays selected")).toBeTruthy();
    storedA = conversation("conversation-a", "A", [
      message(10, "user", "Question for A"),
      {
        ...message(11, "assistant", "first reply continues"),
        prompt_tokens: 14,
        completion_tokens: 3,
        gen_tok_s: 12,
      },
    ]);
    emit?.({ type: "finished", reason: "stop" });
    expect(await screen.findByText("B stays selected")).toBeTruthy();
    fireEvent.click(screen.getByText("A", { selector: "span.truncate" }));
    expect(await screen.findByText("12.0 tokens/s · 3 tokens")).toBeTruthy();

    const sentRequest = vi.mocked(sendChat).mock.calls[0][0] as ChatRequest;
    expect(sentRequest.messages.filter((item) => item.role === "user")).toHaveLength(1);
    expect(sentRequest.conversation_id).toBe("conversation-a");
  });

  it("retries the selected exchange without appending its user message", async () => {
    const aSummary = summary("conversation-a", "A");
    const messages = [
      message(5, "user", "Retry this exchange"),
      message(6, "assistant", "partial", "stopped"),
      message(7, "user", "Later exchange"),
      message(8, "assistant", "later reply"),
    ];
    vi.mocked(listChatConversations).mockResolvedValue([aSummary]);
    vi.mocked(getChatConversation).mockResolvedValue(
      conversation("conversation-a", "A", messages),
    );

    render(<ChatView onGoToModels={() => undefined} />);
    await screen.findByText("partial");
    fireEvent.click(screen.getAllByRole("button", { name: "Retry" })[0]);
    expect(await screen.findByRole("dialog")).toHaveTextContent("permanently discard 1 later exchange");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(sendChat).not.toHaveBeenCalled();

    fireEvent.click(screen.getAllByRole("button", { name: "Retry" })[0]);
    fireEvent.click(await screen.findByRole("button", { name: "Retry and discard later messages" }));
    await waitFor(() => expect(sendChat).toHaveBeenCalledOnce());

    const request = vi.mocked(sendChat).mock.calls[0][0] as ChatRequest;
    expect(request.retry_message_id).toBe(5);
    expect(request.messages.filter((item) => item.role === "user")).toEqual([
      { role: "user", content: "Retry this exchange" },
    ]);
  });

  it("checks retry context against the retry prefix, not later history or the draft", async () => {
    const messages = [
      message(5, "user", "Retry this exchange"),
      message(6, "assistant", "stopped reply", "stopped"),
      message(7, "user", "Later exchange"),
      {
        ...message(8, "assistant", "later reply"),
        prompt_tokens: 3900,
        completion_tokens: 100,
      },
    ];
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "A")]);
    vi.mocked(getChatConversation).mockResolvedValue(conversation("conversation-a", "A", messages));
    vi.mocked(tokenizeChatText).mockResolvedValue(3900);
    render(<ChatView onGoToModels={() => undefined} />);
    await screen.findByText("stopped reply");

    fireEvent.change(screen.getByRole("textbox", { name: "Chat message" }), {
      target: { value: "Unrelated unsent draft" },
    });
    await waitFor(() => expect(screen.getByText(/7,900 \/ 4,096 tokens/i)).toBeTruthy());
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();

    fireEvent.click(screen.getAllByRole("button", { name: "Retry" })[0]);
    fireEvent.click(await screen.findByRole("button", { name: "Retry and discard later messages" }));
    await waitFor(() => expect(sendChat).toHaveBeenCalledOnce());

    const request = vi.mocked(sendChat).mock.calls[0][0] as ChatRequest;
    expect(request.retry_message_id).toBe(5);
    expect(request.messages).toEqual([{ role: "user", content: "Retry this exchange" }]);
  });

  it("discards obsolete conversation loads and their settings", async () => {
    let resolveA: ((value: ChatConversation) => void) | undefined;
    vi.mocked(listChatConversations).mockResolvedValue([
      summary("conversation-a", "A"),
      summary("conversation-b", "B"),
    ]);
    vi.mocked(getChatConversation).mockImplementation((id) => {
      if (id === "conversation-a") {
        return new Promise((resolve) => {
          resolveA = resolve;
        });
      }
      return Promise.resolve({
        ...conversation("conversation-b", "B", [message(20, "user", "B selected")]),
        system_prompt: "B system",
        params_json: JSON.stringify({ temperature: 0.4, max_tokens: 80 }),
      });
    });

    render(<ChatView onGoToModels={() => undefined} />);
    await waitFor(() => expect(resolveA).toBeDefined());
    fireEvent.click(screen.getByText("B", { selector: "span.truncate" }));
    expect(await screen.findByText("B selected")).toBeTruthy();

    await act(async () => {
      resolveA?.({
        ...conversation("conversation-a", "A", [message(10, "user", "Stale A")]),
        system_prompt: "A stale system",
        params_json: JSON.stringify({ temperature: 1.2, max_tokens: 10 }),
      });
    });
    fireEvent.click(screen.getByRole("button", { name: "System" }));
    expect(screen.getByRole("textbox", { name: "System prompt" })).toHaveValue("B system");
    expect(screen.getByLabelText("Temperature")).toHaveValue(0.4);
    expect(screen.getByLabelText("Max reply length")).toHaveValue(80);
  });

  it("preserves the draft and load error when creating a conversation fails to load", async () => {
    vi.mocked(createChatConversation).mockResolvedValue(summary("conversation-a", "A"));
    vi.mocked(getChatConversation).mockRejectedValue(new Error("conversation load failed"));
    render(<ChatView onGoToModels={() => undefined} />);
    const draft = await screen.findByRole("textbox", { name: "Chat message" });
    await screen.findByText("Say hello");
    fireEvent.change(draft, { target: { value: "Keep my unsent message" } });
    fireEvent.click(screen.getByRole("button", { name: "New chat" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("conversation load failed");
    expect(draft).toHaveValue("Keep my unsent message");
  });

  it("refreshes stored conversations when returning to Chat", async () => {
    vi.mocked(listChatConversations)
      .mockResolvedValueOnce([summary("conversation-a", "A")])
      .mockResolvedValueOnce([]);
    vi.mocked(getChatConversation).mockResolvedValue(conversation("conversation-a", "A", [
      message(1, "user", "Deleted while in Settings"),
    ]));
    const { rerender } = render(<ChatView active onGoToModels={() => undefined} />);
    expect(await screen.findByText("Deleted while in Settings")).toBeTruthy();

    rerender(<ChatView active={false} onGoToModels={() => undefined} />);
    rerender(<ChatView active onGoToModels={() => undefined} />);
    await waitFor(() => expect(listChatConversations).toHaveBeenCalledTimes(2));
    expect(screen.getByText("Say hello")).toBeTruthy();
    expect(screen.queryByText("Deleted while in Settings")).toBeNull();
  });

  it("discards cancelled setting drafts and keeps the dialog open when saving fails", async () => {
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "A")]);
    vi.mocked(getChatConversation).mockResolvedValue({
      ...conversation("conversation-a", "A"),
      system_prompt: "Original prompt",
      params_json: JSON.stringify({ temperature: 0.3, max_tokens: 64 }),
    });
    vi.mocked(setChatParams).mockRejectedValueOnce(new Error("storage unavailable"));

    render(<ChatView onGoToModels={() => undefined} />);
    await screen.findByText("Ready");
    fireEvent.click(await screen.findByRole("button", { name: "System" }));
    const prompt = screen.getByRole("textbox", { name: "System prompt" });
    fireEvent.change(prompt, { target: { value: "Cancelled prompt" } });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    fireEvent.click(screen.getByRole("button", { name: "System" }));
    expect(screen.getByRole("textbox", { name: "System prompt" })).toHaveValue("Original prompt");
    expect(screen.getByLabelText("Temperature")).toHaveValue(0.3);
    expect(screen.getByLabelText("Max reply length")).toHaveValue(64);
    fireEvent.change(screen.getByRole("textbox", { name: "System prompt" }), {
      target: { value: "Saved prompt" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("storage unavailable");
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(setChatSystemPrompt).toHaveBeenLastCalledWith("conversation-a", "Saved prompt");

    vi.mocked(setChatParams).mockResolvedValue();
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("does not apply an old settings save to a newly selected conversation", async () => {
    let resolvePrompt: (() => void) | undefined;
    const pendingPrompt = new Promise<void>((resolve) => {
      resolvePrompt = resolve;
    });
    vi.mocked(listChatConversations).mockResolvedValue([
      summary("conversation-a", "A"),
      summary("conversation-b", "B"),
    ]);
    vi.mocked(getChatConversation).mockImplementation(async (id) => ({
      ...conversation(id, id),
      system_prompt: id === "conversation-a" ? "A prompt" : "B prompt",
      params_json: JSON.stringify(
        id === "conversation-a"
          ? { temperature: 0.2, max_tokens: 32 }
          : { temperature: 0.8, max_tokens: 160 },
      ),
    }));
    vi.mocked(setChatSystemPrompt).mockReturnValueOnce(pendingPrompt);
    render(<ChatView onGoToModels={() => undefined} />);
    await screen.findByText("Ready");
    fireEvent.click(screen.getByRole("button", { name: "System" }));
    expect(screen.getByRole("textbox", { name: "System prompt" })).toHaveValue("A prompt");
    fireEvent.change(screen.getByRole("textbox", { name: "System prompt" }), {
      target: { value: "Changed A" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(setChatSystemPrompt).toHaveBeenCalledWith("conversation-a", "Changed A"));

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getByText("B", { selector: "span.truncate" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "System" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "System" }));
    expect(screen.getByRole("textbox", { name: "System prompt" })).toHaveValue("B prompt");

    await act(async () => {
      resolvePrompt?.();
    });
    await waitFor(() => expect(setChatParams).toHaveBeenCalledWith("conversation-a", 0.2, 32));
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByRole("textbox", { name: "System prompt" })).toHaveValue("B prompt");
    expect(screen.getByLabelText("Temperature")).toHaveValue(0.8);
    expect(screen.getByLabelText("Max reply length")).toHaveValue(160);
  });

  it("restores the draft and removes optimistic rows when chat_send rejects", async () => {
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "A")]);
    let resolveReload: ((value: ChatConversation) => void) | undefined;
    let reloadPending = false;
    vi.mocked(getChatConversation).mockImplementation((id) => {
      if (reloadPending) {
        return new Promise((resolve) => {
          resolveReload = resolve;
        });
      }
      return Promise.resolve(conversation(id, "A"));
    });
    vi.mocked(sendChat).mockImplementation(async () => {
      reloadPending = true;
      throw new Error("storage unavailable");
    });
    vi.mocked(tokenizeChatText).mockResolvedValue(1);
    render(<ChatView onGoToModels={() => undefined} />);

    const draft = await screen.findByRole("textbox", { name: "Chat message" });
    fireEvent.change(draft, { target: { value: "Keep this draft" } });
    fireEvent.keyDown(draft, { key: "Enter" });

    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("storage unavailable"));
    expect(await screen.findByRole("button", { name: "Saving..." })).toBeDisabled();
    expect(resolveReload).toBeDefined();
    await act(async () => {
      resolveReload?.(conversation("conversation-a", "A"));
    });
    await waitFor(() => expect(draft).toHaveValue("Keep this draft"));
    expect(screen.getByRole("log")).toHaveAttribute("aria-busy", "false");
    expect(screen.queryByRole("article")).toBeNull();
  });

  it("keeps the send guard until a terminal conversation reload completes", async () => {
    let emit: ((event: ChatEvent) => void) | undefined;
    let resolveReload: ((value: ChatConversation) => void) | undefined;
    let reloadPending = false;
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "A")]);
    vi.mocked(getChatConversation).mockImplementation((id) => {
      if (reloadPending) {
        return new Promise((resolve) => {
          resolveReload = resolve;
        });
      }
      return Promise.resolve(conversation(id, "A"));
    });
    vi.mocked(sendChat).mockImplementation(async (_request, onEvent) => {
      emit = onEvent;
      return "request-1";
    });
    vi.mocked(tokenizeChatText).mockResolvedValue(1);
    render(<ChatView onGoToModels={() => undefined} />);

    const draft = await screen.findByRole("textbox", { name: "Chat message" });
    fireEvent.change(draft, { target: { value: "First request" } });
    fireEvent.keyDown(draft, { key: "Enter" });
    await waitFor(() => expect(sendChat).toHaveBeenCalledOnce());
    reloadPending = true;
    act(() => emit?.({ type: "finished", reason: "stop" }));
    expect(await screen.findByRole("button", { name: "Saving..." })).toBeDisabled();
    expect(sendChat).toHaveBeenCalledOnce();

    await act(async () => {
      resolveReload?.(conversation("conversation-a", "A", [
        message(10, "user", "First request"),
        message(11, "assistant", "First answer"),
      ]));
    });
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeDisabled());
    fireEvent.change(draft, { target: { value: "Second request" } });
    fireEvent.keyDown(draft, { key: "Enter" });
    await waitFor(() => expect(sendChat).toHaveBeenCalledTimes(2));
  });

  it("guards concurrent first sends and releases the guard after setup failure", async () => {
    vi.mocked(createChatConversation)
      .mockRejectedValueOnce(new Error("could not create"))
      .mockResolvedValueOnce(summary("conversation-a", "A"));
    vi.mocked(tokenizeChatText).mockResolvedValue(1);
    render(<ChatView onGoToModels={() => undefined} />);
    const draft = await screen.findByRole("textbox", { name: "Chat message" });
    fireEvent.change(draft, { target: { value: "First message" } });
    const form = draft.closest("form");
    if (!form) throw new Error("Chat composer form was not rendered.");

    fireEvent.submit(form);
    fireEvent.submit(form);
    await waitFor(() => expect(createChatConversation).toHaveBeenCalledOnce());
    expect(await screen.findByRole("alert")).toHaveTextContent("could not create");

    vi.mocked(getChatConversation).mockResolvedValue(conversation("conversation-a", "A"));
    vi.mocked(listChatConversations).mockResolvedValue([]);
    fireEvent.submit(form);
    await waitFor(() => expect(createChatConversation).toHaveBeenCalledTimes(2));
    expect(sendChat).toHaveBeenCalledOnce();
  });

  it("ignores an in-flight token count after the draft is cleared", async () => {
    vi.useFakeTimers();
    let resolveTokens: ((count: number) => void) | undefined;
    vi.mocked(tokenizeChatText).mockImplementation(() => new Promise((resolve) => {
      resolveTokens = resolve;
    }));
    render(<ChatView onGoToModels={() => undefined} />);
    await act(async () => {
      await Promise.resolve();
    });
    const draft = screen.getByRole("textbox", { name: "Chat message" });
    fireEvent.change(draft, { target: { value: "Old draft" } });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(400);
    });
    expect(tokenizeChatText).toHaveBeenCalledWith("Old draft");

    fireEvent.change(draft, { target: { value: "" } });
    await act(async () => {
      resolveTokens?.(3900);
    });
    expect(screen.getByText("0 / 4,096 tokens")).toBeTruthy();
  });

  it("keeps the conversation drawer accessible at the minimum window width", async () => {
    const oldWidth = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 880 });
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "Hello")]);
    vi.mocked(getChatConversation).mockResolvedValue(conversation("conversation-a", "Hello"));
    render(<ChatView onGoToModels={() => undefined} />);

    const show = await screen.findByRole("button", { name: "Show conversations" });
    fireEvent.click(show);
    expect(await screen.findByRole("complementary")).toBeTruthy();
    expect(screen.getByRole("button", { name: "New chat" })).toBeTruthy();
    fireEvent.click(screen.getAllByRole("button", { name: "Hide conversations" })[0]);
    expect(screen.queryByRole("complementary")).toBeNull();
    Object.defineProperty(window, "innerWidth", { configurable: true, value: oldWidth });
  });

  it("shows opener failures without dismissing link confirmation", async () => {
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "Hello")]);
    vi.mocked(getChatConversation).mockResolvedValue(conversation("conversation-a", "Hello", [
      message(1, "assistant", "[Example](https://example.com)"),
    ]));
    vi.mocked(openUrl).mockRejectedValueOnce(new Error("browser unavailable"));
    render(<ChatView onGoToModels={() => undefined} />);
    fireEvent.click(await screen.findByRole("button", { name: /Example \(https:\/\/example\.com\)/i }));
    fireEvent.click(await screen.findByRole("button", { name: "Open link" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("browser unavailable");
    expect(screen.getByRole("dialog")).toBeTruthy();
  });

  it("blocks Markdown images and opens links only after confirmation", async () => {
    vi.mocked(listChatConversations).mockResolvedValue([summary("conversation-a", "Hello")]);
    vi.mocked(getChatConversation).mockResolvedValue(conversation("conversation-a", "Hello", [
      message(
        1,
        "assistant",
        "![x](https://example.com/x.png)\n\n[Example](https://example.com)",
      ),
    ]));

    render(<ChatView onGoToModels={() => undefined} />);

    await screen.findByText("[image blocked: Aangan is offline]");
    expect(document.querySelector("img")).toBeNull();
    expect(openUrl).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: /Example \(https:\/\/example\.com\)/i }));
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(openUrl).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(openUrl).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: /Example \(https:\/\/example\.com\)/i }));
    fireEvent.click(await screen.findByRole("button", { name: "Open link" }));
    await waitFor(() => expect(openUrl).toHaveBeenCalledExactlyOnceWith("https://example.com/"));
  });
});
