import {
  createContext,
  useContext,
  useEffect,
  useState,
  type Dispatch,
  type ReactNode,
  type SetStateAction,
} from "react";

import { api, inTauri, type Citation, type ConversationMeta } from "./api";

export interface ChatMsg {
  role: "user" | "assistant";
  text: string;
  streaming?: boolean;
  tools: string[];
  citations: Citation[];
  error?: string;
}

interface ChatCtx {
  messages: ChatMsg[];
  setMessages: Dispatch<SetStateAction<ChatMsg[]>>;
  conversations: ConversationMeta[];
  activeId: number | null;
  busy: boolean;
  setBusy: Dispatch<SetStateAction<boolean>>;
  refreshConversations: (adopt?: boolean) => void;
  startNew: () => Promise<void>;
  openConversation: (id: number) => Promise<void>;
}

const Ctx = createContext<ChatCtx | null>(null);

export function useChat(): ChatCtx {
  const v = useContext(Ctx);
  if (!v) throw new Error("useChat must be used within ChatProvider");
  return v;
}

function safeParse<T>(s: string, fallback: T): T {
  try {
    return JSON.parse(s) as T;
  } catch {
    return fallback;
  }
}

export function ChatProvider({ children }: { children: ReactNode }) {
  const [messages, setMessages] = useState<ChatMsg[]>([]);
  const [conversations, setConversations] = useState<ConversationMeta[]>([]);
  const [activeId, setActiveId] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);

  const refreshConversations = (adopt = false) => {
    if (!inTauri()) return;
    api
      .listConversations()
      .then((cs) => {
        setConversations(cs);
        if (adopt) setActiveId((cur) => (cur == null && cs.length > 0 ? cs[0].id : cur));
      })
      .catch(console.error);
  };

  const startNew = async () => {
    if (busy) return;
    try {
      await api.newConversation();
    } catch (e) {
      console.error(e);
    }
    setMessages([]);
    setActiveId(null);
    refreshConversations();
  };

  const openConversation = async (id: number) => {
    if (busy || id === activeId) return;
    try {
      const turns = await api.loadConversation(id);
      setMessages(
        turns.map((t) => ({
          role: t.role,
          text: t.text,
          tools: safeParse<string[]>(t.tools_json, []),
          citations: safeParse<Citation[]>(t.citations_json, []),
        })),
      );
      setActiveId(id);
    } catch (e) {
      console.error(e);
    }
  };

  useEffect(() => {
    refreshConversations();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <Ctx.Provider
      value={{
        messages,
        setMessages,
        conversations,
        activeId,
        busy,
        setBusy,
        refreshConversations,
        startNew,
        openConversation,
      }}
    >
      {children}
    </Ctx.Provider>
  );
}
