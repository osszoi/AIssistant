import { useEffect, useState } from "react";
import Box from "@mui/material/Box";
import Typography from "@mui/material/Typography";
import Button from "@mui/material/Button";
import Stack from "@mui/material/Stack";
import Paper from "@mui/material/Paper";
import TextField from "@mui/material/TextField";
import Select from "@mui/material/Select";
import MenuItem from "@mui/material/MenuItem";
import Switch from "@mui/material/Switch";
import Chip from "@mui/material/Chip";
import Divider from "@mui/material/Divider";
import Collapse from "@mui/material/Collapse";
import Link from "@mui/material/Link";
import CircularProgress from "@mui/material/CircularProgress";
import LinearProgress from "@mui/material/LinearProgress";
import Alert from "@mui/material/Alert";

import { api, inTauri, syncEvents, type SourceRow, type SyncProgress, type SyncResult } from "../api";

const BACKFILL_RANGES = [1, 7, 14, 30, 90];

interface CatalogEntry {
  kind: string;
  name: string;
  blurb: string;
  setup: React.ReactNode;
}

const CATALOG: CatalogEntry[] = [
  {
    kind: "slack",
    name: "Slack",
    blurb: "Channels, DMs, threads, reactions and canvas notes from your workspace.",
    setup: (
      <>
        <Typography variant="body2" sx={{ color: "text.secondary", mb: 1 }}>
          Create a Slack app and install it to your workspace, then paste its{" "}
          <b>User OAuth Token</b> (<code>xoxp-…</code>) below.
        </Typography>
        <Typography variant="body2" component="div" sx={{ color: "text.secondary" }}>
          <ol style={{ margin: 0, paddingLeft: 18 }}>
            <li>
              Go to{" "}
              <Link href="https://api.slack.com/apps" target="_blank" rel="noreferrer">
                api.slack.com/apps
              </Link>{" "}
              → Create New App → From scratch.
            </li>
            <li>
              Under <b>OAuth &amp; Permissions</b> → User Token Scopes, add:{" "}
              <code>
                channels:history, channels:read, groups:history, groups:read, im:history, im:read,
                mpim:history, mpim:read, users:read, reactions:read, files:read
              </code>
              .
            </li>
            <li>Install to workspace and copy the User OAuth Token.</li>
          </ol>
        </Typography>
      </>
    ),
  },
  {
    kind: "gdrive",
    name: "Google Drive",
    blurb:
      "Comments (and replies) on Google Docs you can access — treated just like chat messages.",
    setup: (
      <>
        <Typography variant="body2" sx={{ color: "text.secondary", mb: 1 }}>
          Auth uses your machine's <b>gcloud Application Default Credentials</b> — nothing is stored
          here. If you already use gcloud with Drive access (e.g. another project), just hit{" "}
          <b>Connect</b>. Otherwise, the one-time setup:
        </Typography>
        <Typography variant="body2" component="div" sx={{ color: "text.secondary" }}>
          <ol style={{ margin: 0, paddingLeft: 18 }}>
            <li>
              In{" "}
              <Link
                href="https://console.cloud.google.com/apis/credentials"
                target="_blank"
                rel="noreferrer"
              >
                Google Cloud Console → Credentials
              </Link>
              , create an OAuth client ID of type <b>Desktop app</b> and download its
              <code> client_secret.json</code>.
            </li>
            <li>Run this once in a terminal (the <code>!</code> prefix works in Claude too):</li>
          </ol>
        </Typography>
        <Paper
          variant="outlined"
          sx={{
            p: 1,
            my: 1,
            fontFamily: "monospace",
            fontSize: 11,
            whiteSpace: "pre-wrap",
            overflowWrap: "anywhere",
            wordBreak: "break-all",
          }}
        >
          {`gcloud auth application-default login \\
  --client-id-file=/path/to/client_secret.json \\
  --scopes=openid,https://www.googleapis.com/auth/userinfo.email,https://www.googleapis.com/auth/drive.readonly,https://www.googleapis.com/auth/cloud-platform`}
        </Paper>
        <Typography variant="caption" sx={{ color: "text.secondary" }}>
          Then click Connect. Only docs modified within the backfill window are scanned for comments.
        </Typography>
      </>
    ),
  },
];

function formatWhen(v: string | null): string {
  if (!v) return "never";
  const d = new Date(v);
  return isNaN(d.getTime()) ? v : d.toLocaleString();
}

export default function SourcesPage() {
  const [sources, setSources] = useState<SourceRow[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [log, setLog] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [token, setToken] = useState("");
  const [ranges, setRanges] = useState<Record<string, number>>({});
  const [progress, setProgress] = useState<SyncProgress | null>(null);

  const refresh = () => api.listSources().then(setSources).catch(() => setSources([]));

  useEffect(() => {
    if (!inTauri()) return;
    void refresh();
    const un = syncEvents.onProgress(setProgress);
    return () => {
      void un.then((f) => f());
    };
  }, []);

  const append = (line: string) => setLog((l) => [...l, line]);

  const run = async (label: string, fn: () => Promise<void>) => {
    setBusy(label);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
      setProgress(null);
    }
  };

  const describeResult = (r: SyncResult) =>
    `Fetched ${r.new_items} new item(s) across ${r.streams} stream(s).` +
    (r.extraction.status === "done"
      ? ` Extracted ${r.extraction.nodes_created ?? 0} node(s), ${r.extraction.todos_created ?? 0} new todo(s).`
      : r.extraction.status === "no_api_key"
        ? " (No chat API key — extraction skipped.)"
        : "");

  return (
    <Box sx={{ p: 3, maxWidth: 820, display: "flex", flexDirection: "column", gap: 2 }}>
      <Typography variant="h6">Sources</Typography>
      <Typography variant="body2" sx={{ color: "text.secondary", mt: -1 }}>
        Connect the places your discussions happen. New activity is picked up on each sync; use
        Backfill to pull in history.
      </Typography>

      {error && <Alert severity="error">{error}</Alert>}

      {busy && (
        <Box>
          {(() => {
            const determinate =
              progress?.phase === "extract" && (progress.total ?? 0) > 0;
            const pct = determinate
              ? Math.round(((progress!.done ?? 0) / progress!.total!) * 100)
              : 0;
            const line =
              progress?.phase === "fetch"
                ? `Fetching from ${progress.label ?? "sources"}…`
                : progress?.phase === "extract"
                  ? determinate
                    ? `Extracting ${progress.done}/${progress.total} — ${progress.label}`
                    : "Preparing extraction (loading model)…"
                  : `Running ${busy}…`;
            return (
              <>
                <Stack direction="row" spacing={1} sx={{ alignItems: "center", mb: 0.75 }}>
                  <CircularProgress size={14} />
                  <Typography variant="body2" sx={{ color: "text.secondary" }}>
                    {line}
                    {determinate ? ` (${pct}%)` : " (this can take a while)"}
                  </Typography>
                </Stack>
                <LinearProgress
                  variant={determinate ? "determinate" : "indeterminate"}
                  value={pct}
                  sx={{ borderRadius: 1 }}
                />
              </>
            );
          })()}
        </Box>
      )}

      {CATALOG.map((entry) => {
        const configured = sources.find((s) => s.kind === entry.kind);
        const range = ranges[entry.kind] ?? 7;
        return (
          <Paper key={entry.kind} variant="outlined" sx={{ p: 2 }}>
            <Stack direction="row" sx={{ alignItems: "center", gap: 1, mb: 0.5 }}>
              <Typography variant="subtitle1" sx={{ fontWeight: 700 }}>
                {entry.name}
              </Typography>
              {configured ? (
                <Chip
                  size="small"
                  color={configured.enabled ? "success" : "default"}
                  label={configured.enabled ? "Connected" : "Disabled"}
                />
              ) : (
                <Chip size="small" variant="outlined" label="Not connected" />
              )}
              <Box sx={{ flex: 1 }} />
              {configured && (
                <Typography variant="caption" sx={{ color: "text.secondary" }}>
                  Last synced: {formatWhen(configured.last_synced)}
                </Typography>
              )}
            </Stack>

            <Typography variant="body2" sx={{ color: "text.secondary", mb: 1.5 }}>
              {entry.blurb}
            </Typography>

            {/* setup instructions: always visible until connected, collapsible after */}
            <Collapse in={!configured} unmountOnExit>
              <Box sx={{ mb: 1.5 }}>{entry.setup}</Box>
            </Collapse>

            {/* connect / configure controls */}
            {entry.kind === "slack" && (
              <Stack direction="row" spacing={1} sx={{ mb: configured ? 1.5 : 0 }}>
                <TextField
                  size="small"
                  fullWidth
                  type="password"
                  placeholder={configured ? "Paste a new xoxp-… token to update" : "xoxp-…"}
                  value={token}
                  onChange={(e) => setToken(e.target.value)}
                />
                <Button
                  variant={configured ? "outlined" : "contained"}
                  disabled={busy !== null || !token.trim()}
                  onClick={() =>
                    void run("connect", async () => {
                      const who = await api.reauth(token.trim());
                      append(`✓ Slack connected: ${who}`);
                      setToken("");
                      await refresh();
                    })
                  }
                >
                  {configured ? "Update" : "Connect"}
                </Button>
              </Stack>
            )}

            {entry.kind === "gdrive" && !configured && (
              <Button
                variant="contained"
                disabled={busy !== null}
                onClick={() =>
                  void run("connect", async () => {
                    const who = await api.addSource("gdrive");
                    append(`✓ ${who}`);
                    await refresh();
                  })
                }
              >
                Connect
              </Button>
            )}

            {configured && (
              <>
                <Divider sx={{ my: 1.5 }} />
                <Stack
                  direction="row"
                  spacing={1.5}
                  sx={{ alignItems: "center", flexWrap: "wrap", rowGap: 1 }}
                >
                  <Stack direction="row" spacing={0.5} sx={{ alignItems: "center" }}>
                    <Switch
                      size="small"
                      checked={configured.enabled}
                      disabled={busy !== null}
                      onChange={(e) =>
                        void run("toggle", async () => {
                          await api.setSourceEnabled(configured.id, e.target.checked);
                          await refresh();
                        })
                      }
                    />
                    <Typography variant="body2" sx={{ color: "text.secondary" }}>
                      Enabled
                    </Typography>
                  </Stack>

                  <Box sx={{ flex: 1 }} />

                  <Typography variant="body2" sx={{ color: "text.secondary" }}>
                    Backfill last
                  </Typography>
                  <Select
                    size="small"
                    value={range}
                    disabled={busy !== null}
                    onChange={(e) =>
                      setRanges((r) => ({ ...r, [entry.kind]: Number(e.target.value) }))
                    }
                    sx={{ minWidth: 100 }}
                  >
                    {BACKFILL_RANGES.map((d) => (
                      <MenuItem key={d} value={d}>
                        {d} day{d > 1 ? "s" : ""}
                      </MenuItem>
                    ))}
                  </Select>
                  <Button
                    variant="outlined"
                    disabled={busy !== null || !configured.enabled}
                    onClick={() =>
                      void run("backfill", async () => {
                        append(`Backfilling ${entry.name} (last ${range} day(s))…`);
                        const r = await api.backfill(configured.id, range);
                        append(describeResult(r));
                        await refresh();
                      })
                    }
                  >
                    Backfill
                  </Button>
                  <Button
                    color="error"
                    disabled={busy !== null}
                    onClick={() =>
                      void run("remove", async () => {
                        await api.deleteSource(configured.id);
                        append(`✓ Removed ${entry.name}.`);
                        await refresh();
                      })
                    }
                  >
                    Remove
                  </Button>
                </Stack>
              </>
            )}
          </Paper>
        );
      })}

      {log.length > 0 && (
        <Paper variant="outlined" sx={{ p: 1.5, fontFamily: "monospace", fontSize: 12 }}>
          {log.map((l, i) => (
            <div key={i}>{l}</div>
          ))}
        </Paper>
      )}
    </Box>
  );
}
