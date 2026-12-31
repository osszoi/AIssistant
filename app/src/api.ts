import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface Citation {
  label: string;
  src_name: string;
  rel_type: string;
  tgt_name: string;
  channel: string;
  context: string;
  quote: string;
}

export interface Answer {
  text: string;
  citations: Citation[];
  tools_used: string[];
}

export interface Palette {
  key: string;
  name: string;
  base: string;
  surface: string;
  text: string;
  subtle: string;
  accent: string;
  accent2: string;
  green: string;
  yellow: string;
  red: string;
  person: string;
  topic: string;
  decision: string;
  task: string;
}

export interface GraphNode {
  id: string;
  label: string;
  group: string;
  title: string;
  x: number | null;
  y: number | null;
}

export interface GraphEdge {
  from: string;
  to: string;
  label: string;
  value: number;
}

export interface ExtractionResult {
  status: "nothing" | "no_api_key" | "done";
  items_processed?: number;
  nodes_created?: number;
  nodes_merged?: number;
  edges?: number;
  todos_created?: number;
  todos_updated?: number;
}

export interface SyncResult {
  streams: number;
  new_items: number;
  extraction: ExtractionResult;
}

export interface ApprovalRequest {
  id: number;
  calls: string[];
}

export interface ConversationMeta {
  id: number;
  title: string;
  created_at: string;
  updated_at: string;
}

export interface StoredTurn {
  role: "user" | "assistant";
  text: string;
  citations_json: string;
  tools_json: string;
}

export interface SourceRow {
  id: string;
  kind: string;
  label: string;
  enabled: boolean;
  last_synced: string | null;
}

export type TodoStatus = "pending" | "in_progress" | "blocked" | "done" | "dismissed";

export interface TodoEvent {
  kind: "created" | "auto" | "manual";
  from_status: string | null;
  to_status: TodoStatus;
  reason: string;
  quote: string;
  channel: string;
  created_at: string;
}

export interface Todo {
  id: number;
  title: string;
  details: string;
  status: TodoStatus;
  channel: string;
  auto_created: boolean;
  created_at: string;
  updated_at: string;
  events: TodoEvent[];
}

export const api = {
  ask: (question: string) => invoke<void>("ask", { question }),
  approvalRespond: (id: number, allow: boolean, reason?: string) =>
    invoke<void>("approval_respond", { id, allow, reason: reason ?? null }),
  configList: () => invoke<[string, string][]>("config_list"),
  configGet: (key: string) => invoke<string | null>("config_get", { key }),
  configSet: (key: string, value: string) => invoke<void>("config_set", { key, value }),
  themes: () => invoke<Palette[]>("themes"),
  graphData: () => invoke<{ nodes: GraphNode[]; edges: GraphEdge[] }>("graph_data"),
  hasSources: () => invoke<boolean>("has_sources"),
  lastSynced: () => invoke<string | null>("last_synced"),
  syncNow: () => invoke<SyncResult>("sync_now"),
  reprocess: () => invoke<{ marked: number; extraction: ExtractionResult }>("reprocess"),
  reset: () => invoke<void>("reset"),
  reauth: (token: string) => invoke<string>("reauth", { token }),
  listSources: () => invoke<SourceRow[]>("list_sources"),
  addSource: (kind: string) => invoke<string>("add_source", { kind }),
  setSourceEnabled: (id: string, enabled: boolean) =>
    invoke<void>("set_source_enabled", { id, enabled }),
  deleteSource: (id: string) => invoke<void>("delete_source", { id }),
  backfill: (sourceId: string, days: number) =>
    invoke<SyncResult>("backfill", { sourceId, days }),
  scheduleApply: () => invoke<string>("schedule_apply"),
  scheduleStatus: () => invoke<string>("schedule_status"),
  newConversation: () => invoke<void>("new_conversation"),
  listConversations: () => invoke<ConversationMeta[]>("list_conversations"),
  loadConversation: (id: number) => invoke<StoredTurn[]>("load_conversation", { id }),
  listTodos: () => invoke<Todo[]>("list_todos"),
  setTodoStatus: (id: number, status: TodoStatus) =>
    invoke<void>("set_todo_status", { id, status }),
  createTodo: (title: string, details: string) =>
    invoke<number>("create_todo", { title, details }),
  deleteTodo: (id: number) => invoke<void>("delete_todo", { id }),
};

export const askEvents = {
  onToken: (cb: (t: string) => void): Promise<UnlistenFn> =>
    listen<string>("ask://token", (e) => cb(e.payload)),
  onReset: (cb: () => void): Promise<UnlistenFn> => listen("ask://reset", () => cb()),
  onTool: (cb: (d: string) => void): Promise<UnlistenFn> =>
    listen<string>("ask://tool", (e) => cb(e.payload)),
  onStatus: (cb: (s: string) => void): Promise<UnlistenFn> =>
    listen<string>("ask://status", (e) => cb(e.payload)),
  onApproval: (cb: (r: ApprovalRequest) => void): Promise<UnlistenFn> =>
    listen<ApprovalRequest>("ask://approval", (e) => cb(e.payload)),
  onDone: (cb: (a: Answer) => void): Promise<UnlistenFn> =>
    listen<Answer>("ask://done", (e) => cb(e.payload)),
  onError: (cb: (m: string) => void): Promise<UnlistenFn> =>
    listen<string>("ask://error", (e) => cb(e.payload)),
};

export interface SyncProgress {
  phase: "fetch" | "extract" | "done";
  done?: number;
  total?: number;
  label?: string;
}

export const syncEvents = {
  onProgress: (cb: (p: SyncProgress) => void): Promise<UnlistenFn> =>
    listen<SyncProgress>("sync://progress", (e) => cb(e.payload)),
};

export function inTauri(): boolean {
  return "__TAURI_INTERNALS__" in window;
}

// channels display with a leading "#", except DMs. New DM streams are stored as
// "<name> (DM)"; older ones may still be the raw "dm:<userId>" until re-synced.
export function channelLabel(channel: string): string {
  if (!channel) return "";
  if (channel.endsWith(" (DM)")) return channel;
  if (channel.startsWith("dm:")) return "DM";
  return `#${channel}`;
}
