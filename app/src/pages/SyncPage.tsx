import { useEffect, useState } from "react";
import Box from "@mui/material/Box";
import Typography from "@mui/material/Typography";
import Button from "@mui/material/Button";
import Stack from "@mui/material/Stack";
import Paper from "@mui/material/Paper";
import Dialog from "@mui/material/Dialog";
import DialogTitle from "@mui/material/DialogTitle";
import DialogContent from "@mui/material/DialogContent";
import DialogActions from "@mui/material/DialogActions";
import CircularProgress from "@mui/material/CircularProgress";
import LinearProgress from "@mui/material/LinearProgress";
import Alert from "@mui/material/Alert";

import { api, inTauri, syncEvents, type ExtractionResult, type SyncProgress } from "../api";

function formatLastSynced(v: string | null | undefined): string {
  if (v === undefined) return "…";
  if (v === null) return "never";
  const d = new Date(v);
  return isNaN(d.getTime()) ? v : d.toLocaleString();
}

function describeExtraction(e: ExtractionResult): string {
  switch (e.status) {
    case "nothing":
      return "No new items to extract.";
    case "no_api_key":
      return "No chat API key configured — extraction skipped.";
    case "done": {
      const todos =
        e.todos_created || e.todos_updated
          ? ` ${e.todos_created ?? 0} todo(s) created, ${e.todos_updated ?? 0} updated.`
          : "";
      return `${e.items_processed} item(s) processed, ${e.nodes_created} node(s) created, ${e.nodes_merged} merged, ${e.edges} edge mention(s).${todos}`;
    }
  }
}

export default function SyncPage() {
  const [busy, setBusy] = useState<string | null>(null);
  const [log, setLog] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [confirmReset, setConfirmReset] = useState(false);
  const [schedule, setSchedule] = useState<string>("");
  const [lastSynced, setLastSynced] = useState<string | null | undefined>(undefined);
  const [progress, setProgress] = useState<SyncProgress | null>(null);

  const refreshLastSynced = () =>
    api.lastSynced().then(setLastSynced).catch(() => setLastSynced(null));

  useEffect(() => {
    if (!inTauri()) return;
    api.scheduleStatus().then(setSchedule).catch(() => setSchedule("(unavailable)"));
    void refreshLastSynced();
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

  return (
    <Box sx={{ p: 3, maxWidth: 760, display: "flex", flexDirection: "column", gap: 2 }}>
      <Typography variant="h6">Sync</Typography>

      <Typography variant="body2" sx={{ color: "text.secondary", mt: -1 }}>
        Last synced: {formatLastSynced(lastSynced)}
      </Typography>

      <Stack direction="row" spacing={1}>
        <Button
          variant="contained"
          disabled={busy !== null}
          onClick={() =>
            void run("sync", async () => {
              append("Syncing all sources…");
              const r = await api.syncNow();
              append(`Fetched: ${r.streams} stream(s) checked, ${r.new_items} new item(s).`);
              append(describeExtraction(r.extraction));
              await refreshLastSynced();
            })
          }
        >
          Sync now
        </Button>
        <Button
          disabled={busy !== null}
          onClick={() =>
            void run("reprocess", async () => {
              append("Marking all items for re-extraction…");
              const r = await api.reprocess();
              append(`Marked ${r.marked} item(s).`);
              append(describeExtraction(r.extraction));
            })
          }
        >
          Reprocess
        </Button>
        <Button color="error" disabled={busy !== null} onClick={() => setConfirmReset(true)}>
          Reset graph
        </Button>
      </Stack>

      {busy && (
        <Box>
          {(() => {
            const determinate = progress?.phase === "extract" && (progress.total ?? 0) > 0;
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

      {error && <Alert severity="error">{error}</Alert>}

      {log.length > 0 && (
        <Paper variant="outlined" sx={{ p: 1.5, fontFamily: "monospace", fontSize: 12 }}>
          {log.map((l, i) => (
            <div key={i}>{l}</div>
          ))}
        </Paper>
      )}

      <Typography variant="h6" sx={{ mt: 2 }}>
        Schedule
      </Typography>
      <Paper variant="outlined" sx={{ p: 1.5, fontFamily: "monospace", fontSize: 12, whiteSpace: "pre-wrap" }}>
        {schedule || "…"}
      </Paper>
      <Box>
        <Button
          disabled={busy !== null}
          onClick={() =>
            void run("schedule", async () => {
              const msg = await api.scheduleApply();
              append(msg);
              setSchedule(await api.scheduleStatus());
            })
          }
        >
          Apply configured cadence
        </Button>
      </Box>

      <Dialog open={confirmReset} onClose={() => setConfirmReset(false)}>
        <DialogTitle>Wipe the graph?</DialogTitle>
        <DialogContent>
          <Typography variant="body2">
            This deletes all extracted nodes, edges, and stored items. Sources, config, and sync
            cursors are kept. You can rebuild with a sync afterwards.
          </Typography>
        </DialogContent>
        <DialogActions>
          <Button onClick={() => setConfirmReset(false)}>Cancel</Button>
          <Button
            color="error"
            variant="contained"
            onClick={() => {
              setConfirmReset(false);
              void run("reset", async () => {
                await api.reset();
                append("✓ Graph + stored items wiped.");
              });
            }}
          >
            Wipe it
          </Button>
        </DialogActions>
      </Dialog>
    </Box>
  );
}
