import { createTheme, type Theme } from "@mui/material/styles";
import type { Palette } from "./api";

// bootstrap palette while the real ones load from Rust (mirrors theme.rs ayu)
export const FALLBACK_PALETTE: Palette = {
  key: "ayu",
  name: "Ayu Dark",
  base: "#0a0e14",
  surface: "#1f2430",
  text: "#bfbdb6",
  subtle: "#565b66",
  accent: "#ffb454",
  accent2: "#ff8f40",
  green: "#aad94c",
  yellow: "#ffb454",
  red: "#f07178",
  person: "#59c2ff",
  topic: "#aad94c",
  decision: "#ffb454",
  task: "#d2a6ff",
};

export function buildMuiTheme(p: Palette): Theme {
  return createTheme({
    palette: {
      mode: "dark",
      background: { default: p.base, paper: p.surface },
      primary: { main: p.accent },
      secondary: { main: p.accent2 },
      text: { primary: p.text, secondary: p.subtle },
      error: { main: p.red },
      success: { main: p.green },
      warning: { main: p.yellow },
      divider: p.subtle + "55",
    },
    typography: {
      fontFamily:
        'ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif',
    },
    shape: { borderRadius: 8 },
  });
}

export function typeColor(p: Palette, kind: string): string {
  switch (kind) {
    case "Person":
      return p.person;
    case "Topic":
      return p.topic;
    case "Decision":
      return p.decision;
    case "Task":
      return p.task;
    default:
      return p.subtle;
  }
}
