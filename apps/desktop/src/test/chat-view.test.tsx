import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ChatView } from "@/app/views/ChatView";
import {
  getRuntimeStatus,
  listChatConversations,
  getChatConversation,
  listenRuntimeState,
  tokenizeChatText,
} from "@/api/api";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(),
}));

vi.mock("@/api/api", () => ({
  getRuntimeStatus: vi.fn(),
  listChatConversations: vi.fn(),
  getChatConversation: vi.fn(),
  listenRuntimeState: vi.fn(),
  tokenizeChatText: vi.fn(),
  createChatConversation: vi.fn(),
  sendChat: vi.fn(),
  stopChat: vi.fn(),
  stopRuntime: vi.fn(),
  renameChatConversation: vi.fn(),
  deleteChatConversation: vi.fn(),
  exportChat: vi.fn(),
  setChatSystemPrompt: vi.fn(),
  setChatParams: vi.fn(),
}));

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
    vi.mocked(tokenizeChatText).mockResolvedValue(3900);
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

  it("blocks Markdown images and confirms links before opening", async () => {
    vi.mocked(listChatConversations).mockResolvedValue([{
      id: "conversation-a",
      title: "Hello",
      model_id: "model-a",
      updated_at: 1,
    }]);
    vi.mocked(getChatConversation).mockResolvedValue({
      id: "conversation-a",
      title: "Hello",
      model_id: "model-a",
      system_prompt: "",
      params_json: "{}",
      created_at: 1,
      updated_at: 1,
      messages: [{
        id: 1,
        conversation_id: "conversation-a",
        role: "assistant",
        content: "![x](https://example.com/x.png)\n\n[Example](https://example.com)",
        status: "complete",
        prompt_tokens: 100,
        completion_tokens: 20,
        gen_tok_s: 12,
        created_at: 1,
      }],
    });

    render(<ChatView onGoToModels={() => undefined} />);

    await screen.findByText("[image blocked: Aangan is offline]");
    fireEvent.click(screen.getByRole("button", { name: /Example \(https:\/\/example\.com\)/i }));
    expect(await screen.findByRole("dialog")).toBeTruthy();
  });
});
