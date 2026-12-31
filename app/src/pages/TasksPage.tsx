import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import Box from "@mui/material/Box";
import Paper from "@mui/material/Paper";
import Typography from "@mui/material/Typography";
import Chip from "@mui/material/Chip";
import Button from "@mui/material/Button";
import IconButton from "@mui/material/IconButton";
import Stack from "@mui/material/Stack";
import Dialog from "@mui/material/Dialog";
import DialogTitle from "@mui/material/DialogTitle";
import DialogContent from "@mui/material/DialogContent";
import DialogActions from "@mui/material/DialogActions";
import TextField from "@mui/material/TextField";
import MenuItem from "@mui/material/MenuItem";
import InputAdornment from "@mui/material/InputAdornment";

import RefreshRounded from "@mui/icons-material/RefreshRounded";
import AddRounded from "@mui/icons-material/AddRounded";
import SearchRounded from "@mui/icons-material/SearchRounded";

import { api, channelLabel, inTauri, type Todo, type TodoStatus } from "../api";
import { usePalette } from "../App";

const COLUMNS: { key: TodoStatus; label: string }[] = [
  { key: "pending", label: "Pending" },
  { key: "in_progress", label: "In progress" },
  { key: "blocked", label: "Blocked" },
  { key: "done", label: "Done" },
  { key: "dismissed", label: "Dismissed" },
];

const DRAG_THRESHOLD = 5; // px before a press counts as a drag, so clicks still work

// only these get date-filtered; open work (pending/in_progress/blocked) always shows
const DATED_STATUSES: TodoStatus[] = ["done", "dismissed"];

const RANGES: { key: string; label: string; days: number | null }[] = [
  { key: "today", label: "Today", days: 0 },
  { key: "7", label: "Last 7 days", days: 7 },
  { key: "30", label: "Last 30 days", days: 30 },
  { key: "90", label: "Last 90 days", days: 90 },
  { key: "all", label: "All time", days: null },
];

// the lower bound for a range key — null means no bound ("all")
function rangeCutoff(key: string): number | null {
  const range = RANGES.find((r) => r.key === key);
  if (!range || range.days == null) return null;
  if (key === "today") {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    return d.getTime();
  }
  return Date.now() - range.days * 86_400_000;
}

function tsMs(ts: string): number {
  const d = new Date(ts.replace(" ", "T") + "Z");
  return isNaN(d.getTime()) ? 0 : d.getTime();
}

function matchesSearch(t: Todo, q: string): boolean {
  if (!q) return true;
  return `${t.title} ${t.details} ${t.channel}`.toLowerCase().includes(q);
}

function statusColor(palette: ReturnType<typeof usePalette>["palette"], s: TodoStatus): string {
  switch (s) {
    case "pending":
      return palette.subtle;
    case "in_progress":
      return palette.accent;
    case "blocked":
      return palette.yellow;
    case "done":
      return palette.green;
    case "dismissed":
      return palette.red;
  }
}

function when(ts: string): string {
  const d = new Date(ts.replace(" ", "T") + "Z");
  if (isNaN(d.getTime())) return ts;
  return d.toLocaleDateString([], { month: "short", day: "numeric" });
}

function fullDate(ts: string): string {
  const d = new Date(ts.replace(" ", "T") + "Z");
  if (isNaN(d.getTime())) return ts;
  return d.toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

interface DragInfo {
  id: number;
  from: TodoStatus;
  title: string;
}

// memoized so a drag (which only flips one card's `dragging` prop) doesn't
// re-render the other 29 cards every pointer frame
const TodoCard = memo(function TodoCard({
  todo,
  dragging,
  onPointerDown,
  onDelete,
}: {
  todo: Todo;
  dragging: boolean;
  onPointerDown: (todo: Todo, e: React.PointerEvent) => void;
  onDelete: (id: number) => void;
}) {
  const { palette } = usePalette();
  const [open, setOpen] = useState(false);
  const history = todo.events.filter(
    (e) => e.kind !== "created" || e.reason.trim() || e.quote.trim(),
  );

  // stop a press on interactive bits from starting a drag
  const noDrag = (e: React.PointerEvent) => e.stopPropagation();

  const modified = tsMs(todo.updated_at) > tsMs(todo.created_at);
  const dateLabel = `${modified ? "edited" : "created"} ${when(modified ? todo.updated_at : todo.created_at)}`;
  const dateTitle = `Created ${fullDate(todo.created_at)} · Updated ${fullDate(todo.updated_at)}`;

  return (
    <Paper
      elevation={0}
      onPointerDown={(e) => onPointerDown(todo, e)}
      sx={{
        p: 1.5,
        borderRadius: 2,
        cursor: "grab",
        touchAction: "none",
        userSelect: "none",
        opacity: dragging ? 0.4 : 1,
        border: 1,
        borderColor: "divider",
        borderLeft: 3,
        borderLeftColor: statusColor(palette, todo.status),
      }}
    >
      <Stack direction="row" spacing={1} sx={{ alignItems: "flex-start" }}>
        <Typography
          variant="body2"
          sx={{ fontWeight: 600, flex: 1, minWidth: 0, lineHeight: 1.35, overflowWrap: "anywhere" }}
        >
          {todo.title}
        </Typography>
        <IconButton
          size="small"
          title="Delete"
          onPointerDown={noDrag}
          onClick={() => onDelete(todo.id)}
          sx={{ mt: -0.5, mr: -0.5, color: "text.secondary" }}
        >
          ×
        </IconButton>
      </Stack>

      {todo.details.trim() && (
        <Typography
          variant="body2"
          sx={{ color: "text.primary", opacity: 0.82, mt: 0.5, overflowWrap: "anywhere" }}
        >
          {todo.details}
        </Typography>
      )}

      <Stack direction="row" spacing={0.5} sx={{ mt: 1, alignItems: "center", flexWrap: "wrap" }}>
        {todo.channel && <Chip size="small" variant="outlined" label={channelLabel(todo.channel)} />}
        <Chip
          size="small"
          variant="outlined"
          label={todo.auto_created ? "auto" : "manual"}
          sx={{ opacity: 0.7 }}
        />
        {history.length > 0 && (
          <Button
            size="small"
            onPointerDown={noDrag}
            onClick={() => setOpen((o) => !o)}
            sx={{ minWidth: 0, px: 0.5, color: "text.primary", opacity: 0.8 }}
          >
            {open ? "hide" : `history (${history.length})`}
          </Button>
        )}
      </Stack>

      <Typography
        variant="caption"
        title={dateTitle}
        sx={{ display: "block", mt: 0.75, color: "text.primary", opacity: 0.5, cursor: "help" }}
      >
        {dateLabel}
      </Typography>

      {open && (
        <Stack spacing={0.75} sx={{ mt: 1, pl: 1, borderLeft: 1, borderColor: "divider" }}>
          {history.map((e, i) => (
            <Box key={i}>
              <Typography variant="caption" sx={{ color: "text.primary", opacity: 0.65 }}>
                {e.from_status ? `${e.from_status} → ` : ""}
                <Box component="span" sx={{ color: statusColor(palette, e.to_status) }}>
                  {e.to_status}
                </Box>
                {e.kind === "auto" ? " · sync" : e.kind === "manual" ? " · you" : ""} ·{" "}
                {when(e.created_at)}
              </Typography>
              {e.reason.trim() && (
                <Typography
                  variant="caption"
                  sx={{ display: "block", color: "text.primary", opacity: 0.85, overflowWrap: "anywhere" }}
                >
                  {e.reason}
                </Typography>
              )}
              {e.quote.trim() && (
                <Typography
                  variant="caption"
                  sx={{
                    display: "block",
                    fontStyle: "italic",
                    color: "text.primary",
                    opacity: 0.8,
                    overflowWrap: "anywhere",
                  }}
                >
                  “{e.quote}”
                </Typography>
              )}
            </Box>
          ))}
        </Stack>
      )}
    </Paper>
  );
});

export default function TasksPage() {
  const { palette } = usePalette();
  const [todos, setTodos] = useState<Todo[]>([]);
  // only "which card" + "has it crossed the drag threshold" live in state — the
  // cursor position never does, so a drag doesn't re-render the board per frame
  const [dragId, setDragId] = useState<number | null>(null);
  const [dragMoved, setDragMoved] = useState(false);
  const [hover, setHover] = useState<TodoStatus | null>(null);
  const [addOpen, setAddOpen] = useState(false);
  const [newTitle, setNewTitle] = useState("");
  const [newDetails, setNewDetails] = useState("");
  const [search, setSearch] = useState("");
  const [rangeKey, setRangeKey] = useState("today");

  const dragInfoRef = useRef<DragInfo | null>(null);
  const startRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const posRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const movedRef = useRef(false);
  const previewRef = useRef<HTMLDivElement | null>(null);
  const rafRef = useRef<number | null>(null);
  const colRefs = useRef<Partial<Record<TodoStatus, HTMLElement | null>>>({});

  const refresh = useCallback(() => {
    if (!inTauri()) return;
    api.listTodos().then(setTodos).catch(console.error);
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  // which column sits under a screen point — pure geometry, no native DnD
  const columnAt = useCallback((x: number, y: number): TodoStatus | null => {
    for (const col of COLUMNS) {
      const el = colRefs.current[col.key];
      if (!el) continue;
      const r = el.getBoundingClientRect();
      if (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom) return col.key;
    }
    return null;
  }, []);

  const move = useCallback(
    async (id: number, status: TodoStatus) => {
      setTodos((ts) => ts.map((t) => (t.id === id ? { ...t, status } : t)));
      try {
        await api.setTodoStatus(id, status);
      } catch (err) {
        console.error(err);
      }
      refresh();
    },
    [refresh],
  );

  useEffect(() => {
    if (dragId == null) return;
    const onMove = (e: PointerEvent) => {
      posRef.current = { x: e.clientX, y: e.clientY };
      if (!movedRef.current) {
        if (Math.hypot(e.clientX - startRef.current.x, e.clientY - startRef.current.y) <= DRAG_THRESHOLD)
          return;
        movedRef.current = true;
        setDragMoved(true);
      }
      // move the floating preview by touching the DOM directly (rAF-throttled) so
      // we never re-render React on a per-pixel basis
      if (rafRef.current == null) {
        rafRef.current = requestAnimationFrame(() => {
          rafRef.current = null;
          const el = previewRef.current;
          if (el) el.style.transform = `translate3d(${posRef.current.x + 12}px, ${posRef.current.y + 12}px, 0)`;
        });
      }
      setHover(columnAt(e.clientX, e.clientY)); // no-op re-render unless the column changes
    };
    const onUp = (e: PointerEvent) => {
      if (rafRef.current != null) cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
      const info = dragInfoRef.current;
      const moved = movedRef.current;
      const target = columnAt(e.clientX, e.clientY);
      dragInfoRef.current = null;
      movedRef.current = false;
      setDragId(null);
      setDragMoved(false);
      setHover(null);
      if (moved && info && target && target !== info.from) void move(info.id, target);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
  }, [dragId, columnAt, move]);

  const beginDrag = useCallback((todo: Todo, e: React.PointerEvent) => {
    if (e.button !== 0) return;
    startRef.current = { x: e.clientX, y: e.clientY };
    posRef.current = { x: e.clientX, y: e.clientY };
    movedRef.current = false;
    dragInfoRef.current = { id: todo.id, from: todo.status, title: todo.title };
    setDragId(todo.id);
    setDragMoved(false);
  }, []);

  const remove = useCallback(async (id: number) => {
    setTodos((ts) => ts.filter((t) => t.id !== id));
    try {
      await api.deleteTodo(id);
    } catch (err) {
      console.error(err);
    }
  }, []);

  const add = async () => {
    const title = newTitle.trim();
    if (!title) return;
    try {
      await api.createTodo(title, newDetails.trim());
    } catch (err) {
      console.error(err);
    }
    setAddOpen(false);
    setNewTitle("");
    setNewDetails("");
    refresh();
  };

  // filtering is memoized so a drag (which doesn't touch todos/search/range)
  // never re-filters, and the card arrays keep identity so memoized cards skip
  const columnsData = useMemo(() => {
    const q = search.trim().toLowerCase();
    const cutoff = rangeCutoff(rangeKey);
    return COLUMNS.map((col) => {
      const dated = DATED_STATUSES.includes(col.key);
      const inColumn = todos.filter((t) => t.status === col.key);
      const inRange =
        dated && cutoff != null ? inColumn.filter((t) => tsMs(t.updated_at) >= cutoff) : inColumn;
      const cards = inRange.filter((t) => matchesSearch(t, q));
      return { col, cards, hiddenByRange: inColumn.length - inRange.length };
    });
  }, [todos, search, rangeKey]);

  return (
    <Box sx={{ display: "flex", flexDirection: "column", height: "100%", minHeight: 0 }}>
      <Stack
        direction="row"
        spacing={1.5}
        sx={{ px: 3, py: 2, alignItems: "center", borderBottom: 1, borderColor: "divider" }}
      >
        <Typography variant="h6">Tasks</Typography>
        <TextField
          size="small"
          placeholder="Search tasks…"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          slotProps={{
            input: {
              startAdornment: (
                <InputAdornment position="start">
                  <SearchRounded fontSize="small" sx={{ color: "text.secondary" }} />
                </InputAdornment>
              ),
            },
          }}
          sx={{ width: 360, "& .MuiOutlinedInput-root": { borderRadius: 3 } }}
        />
        <Box sx={{ flex: 1 }} />
        <Box sx={{ position: "relative", display: "flex" }}>
          <TextField
            select
            size="small"
            value={rangeKey}
            onChange={(e) => setRangeKey(e.target.value)}
            sx={{ width: 150, "& .MuiOutlinedInput-root": { borderRadius: 2 } }}
          >
            {RANGES.map((r) => (
              <MenuItem key={r.key} value={r.key}>
                {r.label}
              </MenuItem>
            ))}
          </TextField>
          <Typography
            variant="caption"
            sx={{
              position: "absolute",
              top: "calc(100% + 3px)",
              right: 0,
              whiteSpace: "nowrap",
              fontFamily: "ui-monospace, monospace",
              fontSize: "0.65rem",
              color: "text.secondary",
            }}
          >
            <Box component="span" sx={{ opacity: 0.6 }}>
              filters{" "}
            </Box>
            Done / Dismissed
          </Typography>
        </Box>
        <Button
          variant="outlined"
          startIcon={<RefreshRounded />}
          onClick={refresh}
          sx={{ textTransform: "none", borderRadius: 2, color: "text.primary", borderColor: "divider" }}
        >
          Refresh
        </Button>
        <Button
          variant="contained"
          startIcon={<AddRounded />}
          onClick={() => setAddOpen(true)}
          sx={{ textTransform: "none", borderRadius: 2 }}
        >
          Add task
        </Button>
      </Stack>

      <Box sx={{ flex: 1, overflow: "auto", p: 2, minHeight: 0 }}>
        <Stack direction="row" spacing={2} sx={{ height: "100%", minWidth: "min-content" }}>
          {columnsData.map(({ col, cards, hiddenByRange }) => {
            const dated = DATED_STATUSES.includes(col.key);
            const isHover = hover === col.key && dragInfoRef.current?.from !== col.key;
            return (
              <Box
                key={col.key}
                ref={(el: HTMLElement | null) => {
                  colRefs.current[col.key] = el;
                }}
                sx={{
                  width: 288,
                  flexShrink: 0,
                  display: "flex",
                  flexDirection: "column",
                  borderRadius: 3,
                  border: 1,
                  borderColor: isHover ? "primary.main" : "divider",
                  borderStyle: isHover ? "dashed" : "solid",
                  bgcolor: isHover ? "action.hover" : "rgba(255,255,255,0.015)",
                  transition: "background-color 120ms, border-color 120ms",
                }}
              >
                <Stack direction="row" spacing={1} sx={{ p: 1.5, alignItems: "center" }}>
                  <Box
                    sx={{
                      width: 9,
                      height: 9,
                      borderRadius: "50%",
                      bgcolor: statusColor(palette, col.key),
                    }}
                  />
                  <Typography variant="subtitle2" sx={{ flex: 1 }}>
                    {col.label}
                  </Typography>
                  <Chip size="small" label={cards.length} sx={{ height: 20 }} />
                </Stack>
                <Stack spacing={1} sx={{ px: 1.5, pb: 1.5, overflow: "auto" }}>
                  {cards.map((t) => (
                    <TodoCard
                      key={t.id}
                      todo={t}
                      dragging={dragId === t.id && dragMoved}
                      onPointerDown={beginDrag}
                      onDelete={remove}
                    />
                  ))}
                  {cards.length === 0 && (
                    <Typography variant="caption" sx={{ color: "text.secondary", px: 0.5 }}>
                      Nothing here.
                    </Typography>
                  )}
                  {dated && hiddenByRange > 0 && (
                    <Typography
                      variant="caption"
                      sx={{ color: "text.secondary", px: 0.5, fontStyle: "italic" }}
                    >
                      +{hiddenByRange} older hidden — widen the range to see
                    </Typography>
                  )}
                </Stack>
              </Box>
            );
          })}
        </Stack>
      </Box>

      {/* floating preview — its position is driven by previewRef in the rAF above,
          never through React state, so following the cursor costs zero re-renders */}
      {dragMoved && dragInfoRef.current && (
        <Paper
          ref={previewRef}
          elevation={6}
          style={{
            transform: `translate3d(${posRef.current.x + 12}px, ${posRef.current.y + 12}px, 0)`,
          }}
          sx={{
            position: "fixed",
            top: 0,
            left: 0,
            maxWidth: 260,
            p: 1,
            borderRadius: 2,
            pointerEvents: "none",
            zIndex: 1500,
            borderLeft: 3,
            borderLeftColor: statusColor(palette, dragInfoRef.current.from),
          }}
        >
          <Typography variant="body2" sx={{ fontWeight: 600 }} noWrap>
            {dragInfoRef.current.title}
          </Typography>
        </Paper>
      )}

      <Dialog open={addOpen} onClose={() => setAddOpen(false)} fullWidth maxWidth="sm">
        <DialogTitle>Add task</DialogTitle>
        <DialogContent>
          <Stack spacing={2.5} sx={{ mt: 1 }}>
            <Box>
              <Typography
                variant="caption"
                sx={{ color: "text.secondary", letterSpacing: "0.06em", fontWeight: 700 }}
              >
                TITLE
              </Typography>
              <TextField
                autoFocus
                fullWidth
                size="small"
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
                sx={{ mt: 0.5 }}
              />
            </Box>
            <Box>
              <Typography
                variant="caption"
                sx={{ color: "text.secondary", letterSpacing: "0.06em", fontWeight: 700 }}
              >
                DETAILS (OPTIONAL)
              </Typography>
              <TextField
                fullWidth
                size="small"
                multiline
                minRows={2}
                value={newDetails}
                onChange={(e) => setNewDetails(e.target.value)}
                sx={{ mt: 0.5 }}
              />
            </Box>
          </Stack>
        </DialogContent>
        <DialogActions>
          <Button onClick={() => setAddOpen(false)}>Cancel</Button>
          <Button variant="contained" onClick={() => void add()} disabled={!newTitle.trim()}>
            Add
          </Button>
        </DialogActions>
      </Dialog>
    </Box>
  );
}
