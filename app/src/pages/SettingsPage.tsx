import { useEffect, useState } from "react";
import Box from "@mui/material/Box";
import Typography from "@mui/material/Typography";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableRow from "@mui/material/TableRow";
import TextField from "@mui/material/TextField";
import IconButton from "@mui/material/IconButton";
import Select from "@mui/material/Select";
import MenuItem from "@mui/material/MenuItem";
import Snackbar from "@mui/material/Snackbar";

import { api, inTauri } from "../api";
import { usePalette } from "../App";

export default function SettingsPage() {
  const { palettes, reload } = usePalette();
  const [entries, setEntries] = useState<[string, string][]>([]);
  const [editing, setEditing] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [toast, setToast] = useState<string | null>(null);

  const refresh = () => {
    if (!inTauri()) return;
    api.configList().then(setEntries).catch(console.error);
  };
  useEffect(refresh, []);

  const save = async (key: string, value: string) => {
    try {
      await api.configSet(key, value);
      setToast(`${key} updated`);
      setEditing(null);
      refresh();
      if (key === "theme") reload();
    } catch (e) {
      setToast(String(e));
    }
  };

  return (
    <Box sx={{ p: 3, maxWidth: 760 }}>
      <Typography variant="h6" sx={{ mb: 2 }}>
        Settings
      </Typography>
      <Table size="small">
        <TableBody>
          {entries.map(([key, value]) => (
            <TableRow key={key} hover>
              <TableCell sx={{ width: 260, color: "text.secondary", fontFamily: "monospace" }}>
                {key}
              </TableCell>
              <TableCell>
                {key === "theme" ? (
                  <Select
                    size="small"
                    value={value}
                    onChange={(e) => void save(key, e.target.value)}
                    sx={{ minWidth: 200 }}
                  >
                    {palettes.map((p) => (
                      <MenuItem key={p.key} value={p.key}>
                        {p.name}
                      </MenuItem>
                    ))}
                  </Select>
                ) : editing === key ? (
                  <TextField
                    size="small"
                    fullWidth
                    autoFocus
                    value={draft}
                    onChange={(e) => setDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void save(key, draft);
                      if (e.key === "Escape") setEditing(null);
                    }}
                    onBlur={() => setEditing(null)}
                    placeholder={value}
                    helperText="Enter to save · Esc to cancel"
                  />
                ) : (
                  <Typography
                    variant="body2"
                    sx={{ cursor: "pointer", fontFamily: "monospace" }}
                    onClick={() => {
                      setEditing(key);
                      setDraft(value.includes("•") ? "" : value);
                    }}
                  >
                    {value || <em style={{ opacity: 0.5 }}>(empty — click to set)</em>}
                  </Typography>
                )}
              </TableCell>
              <TableCell sx={{ width: 40 }}>
                {editing !== key && key !== "theme" && (
                  <IconButton
                    size="small"
                    onClick={() => {
                      setEditing(key);
                      setDraft(value.includes("•") ? "" : value);
                    }}
                  >
                    ✎
                  </IconButton>
                )}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      <Snackbar
        open={toast !== null}
        autoHideDuration={2500}
        onClose={() => setToast(null)}
        message={toast ?? ""}
      />
    </Box>
  );
}
