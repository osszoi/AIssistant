import { createContext, useContext, useEffect, useMemo, useState } from "react";
import { ThemeProvider } from "@mui/material/styles";
import CssBaseline from "@mui/material/CssBaseline";
import Box from "@mui/material/Box";
import List from "@mui/material/List";
import ListItemButton from "@mui/material/ListItemButton";
import ListItemIcon from "@mui/material/ListItemIcon";
import ListItemText from "@mui/material/ListItemText";
import Typography from "@mui/material/Typography";
import Alert from "@mui/material/Alert";
import IconButton from "@mui/material/IconButton";
import Tooltip from "@mui/material/Tooltip";

import AutoAwesomeRounded from "@mui/icons-material/AutoAwesomeRounded";
import ChatBubbleOutlineRounded from "@mui/icons-material/ChatBubbleOutlineRounded";
import AssignmentTurnedInOutlined from "@mui/icons-material/AssignmentTurnedInOutlined";
import HubOutlined from "@mui/icons-material/HubOutlined";
import TuneRounded from "@mui/icons-material/TuneRounded";
import SyncRounded from "@mui/icons-material/SyncRounded";
import CloudOutlined from "@mui/icons-material/CloudOutlined";
import AddRounded from "@mui/icons-material/AddRounded";

import { getCurrentWebview } from "@tauri-apps/api/webview";

import { api, inTauri, type Palette } from "./api";
import { buildMuiTheme, FALLBACK_PALETTE } from "./theme";
import { ChatProvider, useChat } from "./chat";
import AskPage from "./pages/AskPage";
import TasksPage from "./pages/TasksPage";
import GraphPage from "./pages/GraphPage";
import SettingsPage from "./pages/SettingsPage";
import SourcesPage from "./pages/SourcesPage";
import SyncPage from "./pages/SyncPage";

interface PaletteCtx {
  palette: Palette;
  palettes: Palette[];
  reload: () => void;
}

const Ctx = createContext<PaletteCtx>({
  palette: FALLBACK_PALETTE,
  palettes: [FALLBACK_PALETTE],
  reload: () => {},
});

export function usePalette(): PaletteCtx {
  return useContext(Ctx);
}

const PAGES = ["Ask", "Tasks", "Graph", "Sources", "Settings", "Sync"] as const;
type Page = (typeof PAGES)[number];

const NAV_ICONS: Record<Page, React.ReactNode> = {
  Ask: <ChatBubbleOutlineRounded fontSize="small" />,
  Tasks: <AssignmentTurnedInOutlined fontSize="small" />,
  Graph: <HubOutlined fontSize="small" />,
  Sources: <CloudOutlined fontSize="small" />,
  Settings: <TuneRounded fontSize="small" />,
  Sync: <SyncRounded fontSize="small" />,
};

function convWhen(ts: string): string {
  const d = new Date(ts.replace(" ", "T") + "Z");
  if (isNaN(d.getTime())) return ts;
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay
    ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString([], { month: "short", day: "numeric" });
}

function Sidebar({ page, setPage }: { page: Page; setPage: (p: Page) => void }) {
  const { conversations, activeId, busy, startNew, openConversation } = useChat();
  const [lastSynced, setLastSynced] = useState<string | null | undefined>(undefined);

  useEffect(() => {
    if (!inTauri()) return;
    api.lastSynced().then(setLastSynced).catch(() => setLastSynced(null));
  }, [page]);

  const lastSyncedLabel =
    lastSynced === undefined
      ? "…"
      : lastSynced === null
        ? "never"
        : (() => {
            const d = new Date(lastSynced);
            return isNaN(d.getTime()) ? lastSynced : d.toLocaleString();
          })();

  const openConv = (id: number) => {
    setPage("Ask");
    void openConversation(id);
  };

  return (
    <Box
      sx={{
        width: 260,
        flexShrink: 0,
        borderRight: 1,
        borderColor: "divider",
        display: "flex",
        flexDirection: "column",
        minHeight: 0,
      }}
    >
      <Box sx={{ display: "flex", alignItems: "center", gap: 1.25, p: 2 }}>
        <Box
          sx={{
            width: 32,
            height: 32,
            borderRadius: 2,
            display: "grid",
            placeItems: "center",
            bgcolor: (t) => t.palette.primary.main + "22",
            color: "primary.main",
          }}
        >
          <AutoAwesomeRounded fontSize="small" />
        </Box>
        <Typography sx={{ fontWeight: 700, fontSize: "1.1rem" }}>aissistant</Typography>
      </Box>

      <List sx={{ px: 1, py: 0 }}>
        {PAGES.map((p) => (
          <ListItemButton
            key={p}
            selected={page === p}
            onClick={() => setPage(p)}
            sx={{
              borderRadius: 2,
              mb: 0.25,
              "&.Mui-selected": {
                bgcolor: (t) => t.palette.primary.main + "1f",
                color: "primary.main",
                "& .MuiListItemIcon-root": { color: "primary.main" },
                "&:hover": { bgcolor: (t) => t.palette.primary.main + "29" },
              },
            }}
          >
            <ListItemIcon sx={{ minWidth: 34, color: "text.secondary" }}>
              {NAV_ICONS[p]}
            </ListItemIcon>
            <ListItemText primary={p} slotProps={{ primary: { sx: { fontWeight: 600 } } }} />
          </ListItemButton>
        ))}
      </List>

      <Box
        sx={{
          mt: 1.5,
          mx: 2,
          pt: 1.5,
          borderTop: 1,
          borderColor: "divider",
          display: "flex",
          alignItems: "center",
        }}
      >
        <Typography
          variant="caption"
          sx={{ flex: 1, color: "text.secondary", letterSpacing: "0.08em", fontWeight: 700 }}
        >
          CONVERSATIONS
        </Typography>
        <Tooltip title="New conversation">
          <span>
            <IconButton size="small" disabled={busy} onClick={() => void startNew()} sx={{ color: "primary.main" }}>
              <AddRounded fontSize="small" />
            </IconButton>
          </span>
        </Tooltip>
      </Box>

      <Box sx={{ flex: 1, overflow: "auto", minHeight: 0, px: 1, mt: 0.5 }}>
        {conversations.length === 0 ? (
          <Typography variant="caption" sx={{ display: "block", color: "text.secondary", px: 1.5, py: 1 }}>
            No conversations yet.
          </Typography>
        ) : (
          <List dense sx={{ py: 0 }}>
            {conversations.map((c) => (
              <ListItemButton
                key={c.id}
                selected={c.id === activeId && page === "Ask"}
                disabled={busy}
                onClick={() => openConv(c.id)}
                sx={{ borderRadius: 2, mb: 0.25, alignItems: "flex-start" }}
              >
                <ListItemText
                  primary={c.title}
                  secondary={convWhen(c.updated_at)}
                  slotProps={{
                    primary: { noWrap: true, sx: { fontSize: "0.85rem" } },
                    secondary: { sx: { fontSize: "0.7rem" } },
                  }}
                />
              </ListItemButton>
            ))}
          </List>
        )}
      </Box>

      <Box sx={{ px: 2, py: 1.25, borderTop: 1, borderColor: "divider" }}>
        <Typography variant="caption" sx={{ color: "text.secondary" }}>
          Last synced: {lastSyncedLabel}
        </Typography>
      </Box>
    </Box>
  );
}

export default function App() {
  const [page, setPage] = useState<Page>("Ask");
  const [palettes, setPalettes] = useState<Palette[]>([FALLBACK_PALETTE]);
  const [paletteKey, setPaletteKey] = useState("ayu");
  const [bump, setBump] = useState(0);

  useEffect(() => {
    if (!inTauri()) return;
    (async () => {
      const [all, current] = await Promise.all([api.themes(), api.configGet("theme")]);
      setPalettes(all);
      if (current) setPaletteKey(current);
    })().catch(console.error);
  }, [bump]);

  useEffect(() => {
    if (!inTauri()) return;
    let zoom = 1;
    const apply = () => getCurrentWebview().setZoom(zoom).catch(console.error);
    const onKey = (e: KeyboardEvent) => {
      if (!e.ctrlKey && !e.metaKey) return;
      if (e.key === "+" || e.key === "=") zoom = Math.min(zoom + 0.1, 3);
      else if (e.key === "-") zoom = Math.max(zoom - 0.1, 0.5);
      else if (e.key === "0") zoom = 1;
      else return;
      e.preventDefault();
      void apply();
    };
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey) return;
      e.preventDefault();
      zoom = Math.min(Math.max(zoom + (e.deltaY < 0 ? 0.1 : -0.1), 0.5), 3);
      void apply();
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("wheel", onWheel);
    };
  }, []);

  const palette =
    palettes.find((p) => p.key === paletteKey) ?? palettes[0] ?? FALLBACK_PALETTE;
  const muiTheme = useMemo(() => buildMuiTheme(palette), [palette]);
  const ctx = useMemo<PaletteCtx>(
    () => ({ palette, palettes, reload: () => setBump((b) => b + 1) }),
    [palette, palettes],
  );

  return (
    <ThemeProvider theme={muiTheme}>
      <CssBaseline />
      <Ctx.Provider value={ctx}>
        <ChatProvider>
          <Box sx={{ display: "flex", height: "100vh" }}>
            <Sidebar page={page} setPage={setPage} />
            <Box sx={{ flex: 1, minWidth: 0, display: "flex", flexDirection: "column" }}>
              {!inTauri() && (
                <Alert severity="warning" sx={{ m: 1 }}>
                  Not running inside Tauri — backend calls are unavailable. Launch with{" "}
                  <code>npm run app:dev</code> from the repo root.
                </Alert>
              )}
              {/* pages stay mounted so switching sections doesn't lose chat history or graph layout */}
              {PAGES.map((p) => (
                <Box
                  key={p}
                  sx={{
                    flex: 1,
                    minHeight: 0,
                    overflow: "auto",
                    flexDirection: "column",
                    display: page === p ? "flex" : "none",
                  }}
                >
                  {p === "Ask" && <AskPage />}
                  {p === "Tasks" && <TasksPage />}
                  {p === "Graph" && <GraphPage active={page === "Graph"} />}
                  {p === "Sources" && <SourcesPage />}
                  {p === "Settings" && <SettingsPage />}
                  {p === "Sync" && <SyncPage />}
                </Box>
              ))}
            </Box>
          </Box>
        </ChatProvider>
      </Ctx.Provider>
    </ThemeProvider>
  );
}
