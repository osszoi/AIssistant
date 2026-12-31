import { useEffect, useRef, useState } from "react";
import Box from "@mui/material/Box";
import TextField from "@mui/material/TextField";
import Button from "@mui/material/Button";
import Typography from "@mui/material/Typography";
import Paper from "@mui/material/Paper";
import Chip from "@mui/material/Chip";
import Stack from "@mui/material/Stack";
import CircularProgress from "@mui/material/CircularProgress";
import Alert from "@mui/material/Alert";
import Tooltip from "@mui/material/Tooltip";
import IconButton from "@mui/material/IconButton";

import CodeRounded from "@mui/icons-material/CodeRounded";
import ArticleOutlined from "@mui/icons-material/ArticleOutlined";
import AddRounded from "@mui/icons-material/AddRounded";
import ArrowUpwardRounded from "@mui/icons-material/ArrowUpwardRounded";
import BoltRounded from "@mui/icons-material/BoltRounded";

import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";

import { api, askEvents, channelLabel, inTauri, type ApprovalRequest, type Citation } from "../api";
import { useChat, type ChatMsg } from "../chat";
import { usePalette } from "../App";

function CiteMark({ label, citations }: { label: string; citations: Citation[] }) {
  const { palette } = usePalette();
  const c = citations.find((x) => x.label === label);
  const mark = (
    <Box
      component="span"
      sx={{
        color: "primary.main",
        bgcolor: "background.paper",
        borderRadius: 1,
        px: 0.5,
        mx: 0.1,
        fontSize: "0.75em",
        fontWeight: 600,
        cursor: c ? "help" : "default",
        whiteSpace: "nowrap",
      }}
    >
      {label}
    </Box>
  );
  if (!c) return mark;
  return (
    <Tooltip
      arrow
      placement="top"
      title={
        <Box sx={{ p: 0.5, maxWidth: 380 }}>
          <Typography variant="body2">
            {c.src_name}{" "}
            <Box component="span" sx={{ color: palette.green, fontWeight: 600 }}>
              {c.rel_type}
            </Box>{" "}
            {c.tgt_name}
            <Box component="span" sx={{ opacity: 0.7 }}>
              {" "}
              · {channelLabel(c.channel)}
            </Box>
          </Typography>
          {(c.quote.trim() || c.context.trim()) && (
            <Typography variant="body2" sx={{ mt: 0.5, fontStyle: "italic", opacity: 0.85 }}>
              “{c.quote.trim() || c.context.trim()}”
            </Typography>
          )}
        </Box>
      }
    >
      {mark}
    </Tooltip>
  );
}

function Markdown({ text, citations }: { text: string; citations: Citation[] }) {
  const processed = text.replace(/\[([^\][]*\bF\d+\b[^\][]*)\]/g, (_m, group: string) => {
    const pure = /^F\d+(\s*,\s*F\d+)*$/.test(group.trim());
    const linked = group.replace(/\bF(\d+)\b/g, (t) => `[${t}](#cite-${t})`);
    return pure
      ? group
          .trim()
          .split(/\s*,\s*/)
          .map((l) => `[${l}](#cite-${l})`)
          .join(" ")
      : `\\[${linked}\\]`;
  });
  return (
    <Box
      sx={{
        lineHeight: 1.65,
        "& p": { my: 1 },
        "& p:first-of-type": { mt: 0 },
        "& p:last-of-type": { mb: 0 },
        "& ul, & ol": { my: 1, pl: 3 },
        "& li": { mb: 0.5 },
        "& code": {
          bgcolor: "background.default",
          px: 0.6,
          py: 0.2,
          borderRadius: 1,
          fontSize: "0.875em",
          fontFamily: "ui-monospace, monospace",
        },
        "& pre": { bgcolor: "background.default", p: 1.5, borderRadius: 2, overflow: "auto" },
        "& pre code": { bgcolor: "transparent", p: 0 },
        "& blockquote": {
          borderLeft: 3,
          borderColor: "primary.main",
          pl: 2,
          ml: 0,
          color: "text.secondary",
        },
        "& a": { color: "primary.main" },
      }}
    >
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        components={{
          a: ({ href, children }) => {
            if (href?.startsWith("#cite-")) {
              return <CiteMark label={href.slice(6)} citations={citations} />;
            }
            return (
              <a href={href} target="_blank" rel="noreferrer">
                {children}
              </a>
            );
          },
        }}
      >
        {processed}
      </ReactMarkdown>
    </Box>
  );
}

function MetaPill({
  icon,
  label,
  active,
  onClick,
}: {
  icon: React.ReactNode;
  label: string;
  active: boolean;
  onClick: () => void;
}) {
  return (
    <Chip
      icon={icon as React.ReactElement}
      label={label}
      onClick={onClick}
      size="small"
      variant="outlined"
      sx={{
        fontFamily: "ui-monospace, monospace",
        fontSize: "0.75rem",
        borderColor: active ? "primary.main" : "divider",
        color: active ? "primary.main" : "text.secondary",
        "& .MuiChip-icon": { color: "inherit", fontSize: "1rem" },
      }}
    />
  );
}

function ToolsPanel({ tools }: { tools: string[] }) {
  return (
    <Box
      component="pre"
      sx={{
        m: 0,
        mt: 1,
        p: 1.5,
        bgcolor: "background.default",
        borderRadius: 2,
        overflow: "auto",
        fontSize: "0.8rem",
        fontFamily: "ui-monospace, monospace",
      }}
    >
      {tools.map((t) => `$ ${t}`).join("\n")}
    </Box>
  );
}

function SourcesPanel({ citations }: { citations: Citation[] }) {
  const { palette } = usePalette();
  return (
    <Stack spacing={1} sx={{ mt: 1 }}>
      {citations.map((c) => (
        <Paper key={c.label} variant="outlined" sx={{ p: 1.5, borderRadius: 2 }}>
          <Stack direction="row" spacing={1} sx={{ alignItems: "center", flexWrap: "wrap" }}>
            <Chip label={c.label} size="small" color="primary" />
            <Typography variant="body2">{c.src_name}</Typography>
            <Typography variant="body2" sx={{ color: palette.green, fontWeight: 600 }}>
              {c.rel_type}
            </Typography>
            <Typography variant="body2">{c.tgt_name}</Typography>
            <Typography variant="caption" sx={{ color: "text.secondary" }}>
              {channelLabel(c.channel)}
            </Typography>
          </Stack>
          {(c.quote.trim() || c.context.trim()) && (
            <Typography variant="body2" sx={{ mt: 0.5, fontStyle: "italic", color: "text.secondary" }}>
              “{c.quote.trim() || c.context.trim()}”
            </Typography>
          )}
        </Paper>
      ))}
    </Stack>
  );
}

function AssistantMessage({ m }: { m: ChatMsg }) {
  const [showTools, setShowTools] = useState(false);
  const [showSources, setShowSources] = useState(false);
  const hasMeta = (m.tools.length > 0 || m.citations.length > 0) && !m.streaming;

  return (
    <Box sx={{ alignSelf: "stretch" }}>
      {m.text && <Markdown text={m.text} citations={m.citations} />}
      {m.streaming && (
        <Box component="span" sx={{ color: "primary.main" }}>
          ▌
        </Box>
      )}
      {m.error && <Alert severity="error" sx={{ mt: 1 }}>{m.error}</Alert>}
      {hasMeta && (
        <Stack direction="row" spacing={1} sx={{ mt: 1.5, flexWrap: "wrap" }}>
          {m.tools.length > 0 && (
            <MetaPill
              icon={<CodeRounded />}
              label={`${m.tools.length} tool call${m.tools.length > 1 ? "s" : ""}`}
              active={showTools}
              onClick={() => setShowTools((s) => !s)}
            />
          )}
          {m.citations.length > 0 && (
            <MetaPill
              icon={<ArticleOutlined />}
              label={`${m.citations.length} source${m.citations.length > 1 ? "s" : ""}`}
              active={showSources}
              onClick={() => setShowSources((s) => !s)}
            />
          )}
        </Stack>
      )}
      {showTools && <ToolsPanel tools={m.tools} />}
      {showSources && <SourcesPanel citations={m.citations} />}
    </Box>
  );
}

function headerStarted(ts: string | undefined): string {
  if (!ts) return "";
  const d = new Date(ts.replace(" ", "T") + "Z");
  if (isNaN(d.getTime())) return "";
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay
    ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : d.toLocaleDateString();
}

export default function AskPage() {
  const { messages, setMessages, conversations, activeId, busy, setBusy, refreshConversations, startNew } =
    useChat();
  const [question, setQuestion] = useState("");
  const [status, setStatus] = useState<string | null>(null);
  const [approval, setApproval] = useState<ApprovalRequest | null>(null);
  const [denyReason, setDenyReason] = useState("");
  const [model, setModel] = useState("");
  const bottomRef = useRef<HTMLDivElement>(null);

  const active = conversations.find((c) => c.id === activeId);

  const updateLast = (fn: (m: ChatMsg) => ChatMsg) =>
    setMessages((ms) => (ms.length > 0 ? [...ms.slice(0, -1), fn(ms[ms.length - 1])] : ms));

  useEffect(() => {
    if (!inTauri()) return;
    api.configGet("chat_model").then((m) => setModel(m ?? "")).catch(console.error);
  }, []);

  useEffect(() => {
    const unlisteners = [
      askEvents.onToken((t) => updateLast((m) => (m.streaming ? { ...m, text: m.text + t } : m))),
      askEvents.onReset(() => updateLast((m) => (m.streaming ? { ...m, text: "" } : m))),
      askEvents.onTool((d) =>
        updateLast((m) => (m.streaming ? { ...m, tools: [...m.tools, d] } : m)),
      ),
      askEvents.onStatus((s) => setStatus(s)),
      askEvents.onApproval((r) => setApproval(r)),
      askEvents.onDone((a) => {
        updateLast((m) => ({
          ...m,
          text: a.text,
          citations: a.citations,
          tools: a.tools_used,
          streaming: false,
        }));
        setStatus(null);
        setBusy(false);
        refreshConversations(true);
      }),
      askEvents.onError((e) => {
        updateLast((m) => ({ ...m, error: e, streaming: false }));
        setStatus(null);
        setBusy(false);
      }),
    ];
    return () => {
      unlisteners.forEach((p) => p.then((un) => un()));
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [messages, status]);

  const submit = async () => {
    const q = question.trim();
    if (!q || busy) return;
    setBusy(true);
    setQuestion("");
    setStatus("Searching your memory…");
    setMessages((ms) => [
      ...ms,
      { role: "user", text: q, tools: [], citations: [] },
      { role: "assistant", text: "", streaming: true, tools: [], citations: [] },
    ]);
    try {
      await api.ask(q);
    } catch (e) {
      updateLast((m) => ({ ...m, error: String(e), streaming: false }));
      setStatus(null);
      setBusy(false);
    }
  };

  const respond = async (allow: boolean) => {
    if (!approval) return;
    const reason = allow ? undefined : denyReason.trim() || undefined;
    setApproval(null);
    setDenyReason("");
    try {
      await api.approvalRespond(approval.id, allow, reason);
    } catch (e) {
      updateLast((m) => ({ ...m, error: String(e) }));
    }
  };

  const title = active ? active.title : "New conversation";
  const started = headerStarted(active?.created_at);

  return (
    <Box sx={{ display: "flex", flexDirection: "column", height: "100%", minHeight: 0 }}>
      {/* header */}
      <Stack
        direction="row"
        spacing={2}
        sx={{
          px: 3,
          py: 1.5,
          alignItems: "center",
          borderBottom: 1,
          borderColor: "divider",
        }}
      >
        <Box sx={{ flex: 1, minWidth: 0 }}>
          <Typography sx={{ fontWeight: 700 }} noWrap>
            {title}
          </Typography>
          <Typography
            variant="caption"
            sx={{ color: "text.secondary", fontFamily: "ui-monospace, monospace" }}
          >
            {messages.length} message{messages.length === 1 ? "" : "s"}
            {started && ` · started ${started}`}
          </Typography>
        </Box>
        {model && (
          <Chip
            size="small"
            variant="outlined"
            label={model}
            icon={
              <Box sx={{ width: 8, height: 8, borderRadius: "50%", bgcolor: "success.main" }} />
            }
            sx={{
              fontFamily: "ui-monospace, monospace",
              fontSize: "0.75rem",
              color: "text.secondary",
              height: 26,
              px: 0.75,
              "& .MuiChip-icon": { ml: 0.5, mr: 0 },
              "& .MuiChip-label": { px: 1 },
            }}
          />
        )}
      </Stack>

      {/* messages */}
      <Box sx={{ flex: 1, overflow: "auto", px: 3, py: 2 }}>
        <Box sx={{ maxWidth: 860, mx: "auto", display: "flex", flexDirection: "column", gap: 2 }}>
          {messages.length === 0 && (
            <Typography sx={{ color: "text.secondary", mt: 6, textAlign: "center" }}>
              Ask your memory anything.
            </Typography>
          )}
          {messages.map((m, i) =>
            m.role === "user" ? (
              <Paper
                key={i}
                sx={{ p: 1.5, px: 2, alignSelf: "flex-end", maxWidth: "75%", borderRadius: 3 }}
              >
                <Typography sx={{ whiteSpace: "pre-wrap" }}>{m.text}</Typography>
              </Paper>
            ) : (
              <AssistantMessage key={i} m={m} />
            ),
          )}
          {approval && (
            <Paper variant="outlined" sx={{ p: 2, borderColor: "warning.main", borderRadius: 3 }}>
              <Stack direction="row" spacing={1} sx={{ alignItems: "center", mb: 1 }}>
                <BoltRounded fontSize="small" sx={{ color: "warning.main" }} />
                <Typography variant="subtitle2" sx={{ flex: 1 }}>
                  Tool-use approval
                </Typography>
                <Typography
                  variant="caption"
                  sx={{ color: "text.secondary", fontFamily: "ui-monospace, monospace" }}
                >
                  budget spent
                </Typography>
              </Stack>
              <Typography variant="body2" sx={{ color: "text.secondary", mb: 1 }}>
                The tool-call budget is spent — the model wants to run:
              </Typography>
              <Box
                component="pre"
                sx={{
                  m: 0,
                  mb: 1.5,
                  p: 1.5,
                  bgcolor: "background.default",
                  borderRadius: 2,
                  overflow: "auto",
                  fontSize: "0.8rem",
                  fontFamily: "ui-monospace, monospace",
                }}
              >
                {approval.calls.map((c) => `$ ${c}`).join("\n")}
              </Box>
              <Stack direction="row" spacing={1} sx={{ alignItems: "center" }}>
                <TextField
                  size="small"
                  fullWidth
                  placeholder="Reason for denying (optional, fed back to the model)"
                  value={denyReason}
                  onChange={(e) => setDenyReason(e.target.value)}
                />
                <Button color="inherit" onClick={() => void respond(false)}>
                  Deny
                </Button>
                <Button variant="contained" onClick={() => void respond(true)}>
                  Allow
                </Button>
              </Stack>
            </Paper>
          )}
          {status && (
            <Stack direction="row" spacing={1} sx={{ alignItems: "center" }}>
              <CircularProgress size={14} />
              <Typography variant="body2" sx={{ color: "text.secondary" }}>
                {status}
              </Typography>
            </Stack>
          )}
          <div ref={bottomRef} />
        </Box>
      </Box>

      {/* input */}
      <Box sx={{ px: 3, pb: 2, pt: 1 }}>
        <Paper
          variant="outlined"
          sx={{
            maxWidth: 860,
            mx: "auto",
            display: "flex",
            alignItems: "flex-end",
            gap: 1,
            px: 1,
            py: 0.5,
            borderRadius: 6,
          }}
        >
          <Tooltip title="New conversation">
            <span>
              <IconButton size="small" disabled={busy} onClick={() => void startNew()}>
                <AddRounded />
              </IconButton>
            </span>
          </Tooltip>
          <TextField
            fullWidth
            variant="standard"
            multiline
            maxRows={6}
            placeholder="Ask your memory…"
            value={question}
            onChange={(e) => setQuestion(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void submit();
              }
            }}
            disabled={busy}
            slotProps={{ input: { disableUnderline: true } }}
            sx={{ "& .MuiInputBase-root": { py: 1 } }}
          />
          <IconButton
            onClick={() => void submit()}
            disabled={busy || !question.trim()}
            sx={{
              bgcolor: "primary.main",
              color: "background.default",
              "&:hover": { bgcolor: "secondary.main" },
              "&.Mui-disabled": { bgcolor: "action.disabledBackground" },
            }}
          >
            <ArrowUpwardRounded />
          </IconButton>
        </Paper>
        <Typography
          variant="caption"
          sx={{
            display: "block",
            textAlign: "center",
            mt: 1,
            color: "text.secondary",
            fontFamily: "ui-monospace, monospace",
          }}
        >
          ↵ send · ⇧↵ new line · searches your synced memory
        </Typography>
      </Box>
    </Box>
  );
}
