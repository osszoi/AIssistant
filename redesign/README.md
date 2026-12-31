# aissistant — redesign reference

Static HTML mockups of every section of the app, with mock data and the main UI
states for each. Built to hand to **Claude Design** as a redesign starting point.

Open `index.html` in a browser to navigate. All pages share `styles.css`, which
encodes the current **Ayu Dark** palette (from `app/src/theme.ts` / `theme.rs`)
and the MUI-flavoured components the live app uses.

## Files

| File | Section | States shown |
|------|---------|--------------|
| `index.html` | Landing | Section links + palette swatches |
| `ask.html` | Ask (chat) | Q&A, citation marks, tooltip open, sources expanded, tools expanded, streaming + status, tool-approval prompt, conversation rail |
| `tasks.html` | Tasks (kanban) | 5 columns with cards, history expanded, channel/auto chips, mid-drag (ghost + preview + drop highlight), add-task dialog |
| `graph.html` | Graph | Focused node with lit/labelled edges, node tooltip, legend, empty state |
| `settings.html` | Settings | Config table, masked secret, theme select, empty value, row mid-edit, save toast |
| `sync.html` | Sync | Action buttons, running spinner, completed log, error, Slack token, schedule, reset confirm dialog |

## Notes for the redesign

- The app is a **Tauri desktop app** (React + MUI). Left nav is fixed; each
  section fills the rest.
- Dashed `STATE ·` labels inside pages are **annotations** marking which state a
  block demonstrates — they are not part of the product.
- The app supports **multiple themes**; Ayu Dark is the default shown here. Keep
  styling driven by the palette tokens in `:root` so theme-switching still works.
- Citations (`F1`, `F2`…), the conversation rail, and the auto-detected todo
  history are the distinctive bits — worth preserving their meaning in any redesign.
