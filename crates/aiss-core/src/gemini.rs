use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

const BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

// something that can run a tool the model asked for and hand back its output.
// implemented by the CLI layer; kept here so gemini doesn't depend on it.
#[async_trait]
pub trait ToolRunner: Sync {
    async fn run(&self, name: &str, args: &[String]) -> String;
}

pub struct ToolOutcome {
    pub text: String,
    pub trace: Vec<String>,
}

// live progress from the agentic loop. the final ToolOutcome.text is always
// authoritative — Token events are a preview, and TurnReset means the streamed
// turn ended up calling tools, so any preview shown for it should be cleared.
pub enum AskEvent {
    Token(String),
    TurnReset,
    Tool(String),
}

pub trait EventSink: Send + Sync {
    fn emit(&self, ev: AskEvent);
}

pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _ev: AskEvent) {}
}

// asked when the model wants to call tools beyond its budget. lets a UI put a
// human in the loop; the CLI just denies. kept here so gemini stays UI-agnostic.
pub enum Approval {
    Allow,
    Deny(Option<String>), // optional reason, fed back to the model as the call result
}

#[async_trait]
pub trait ApprovalGate: Send {
    async fn approve(&mut self, pending: &[String]) -> Approval;
}

// non-interactive default: stop once the budget is spent (old behaviour)
pub struct AutoDeny;

#[async_trait]
impl ApprovalGate for AutoDeny {
    async fn approve(&mut self, _pending: &[String]) -> Approval {
        Approval::Deny(None)
    }
}

pub struct Gemini {
    api_key: String,
    model: String,
    http: reqwest::Client,
}

#[derive(Debug, Deserialize)]
pub struct Entity {
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Deserialize)]
pub struct Relation {
    pub source: String,
    pub target: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub quote: String,
    #[serde(default)]
    pub is_decision: bool,
}

#[derive(Debug, Deserialize)]
pub struct Extraction {
    #[serde(default)]
    pub entities: Vec<Entity>,
    #[serde(default)]
    pub relations: Vec<Relation>,
}

#[derive(Debug, Deserialize)]
pub struct TodoCreate {
    pub title: String,
    #[serde(default)]
    pub details: String,
    #[serde(default = "default_pending")]
    pub status: String,
}

fn default_pending() -> String {
    "pending".into()
}

#[derive(Debug, Deserialize)]
pub struct TodoUpdate {
    pub id: i64,
    pub status: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub quote: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct TodoActions {
    #[serde(default)]
    pub create: Vec<TodoCreate>,
    #[serde(default)]
    pub updates: Vec<TodoUpdate>,
}

#[derive(Debug, Deserialize)]
pub struct Segment {
    #[serde(default)]
    pub message_ids: Vec<String>,
    #[serde(default)]
    pub is_noise: bool,
}

impl Gemini {
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: model.into(),
            http: reqwest::Client::new(),
        }
    }

    async fn generate_json(&self, prompt: &str, schema: Value) -> Result<Value> {
        let body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
            "generationConfig": {
                "responseMimeType": "application/json",
                "responseSchema": schema,
                "temperature": 0.2
            }
        });

        let resp = self
            .http
            .post(format!("{BASE}/{}:generateContent", self.model))
            .query(&[("key", self.api_key.as_str())])
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        let v: Value = resp.json().await?;
        if !status.is_success() {
            let msg = v
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(anyhow!("gemini {status}: {msg}"));
        }

        let text = v
            .pointer("/candidates/0/content/parts/0/text")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("gemini returned no text: {v}"))?;

        serde_json::from_str(text).context("parsing gemini JSON output")
    }

    // stage 1: drop chatter and group the new messages into coherent segments,
    // returning the message ids in each. the context block is read-only background.
    pub async fn segment(&self, context: &str, new_messages: &str) -> Result<Vec<Segment>> {
        let schema = json!({
            "type": "object",
            "properties": {
                "segments": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "message_ids": { "type": "array", "items": { "type": "string" } },
                            "is_noise": { "type": "boolean" }
                        },
                        "required": ["message_ids", "is_noise"]
                    }
                }
            },
            "required": ["segments"]
        });

        let context_block = if context.trim().is_empty() {
            "(no earlier messages)".to_string()
        } else {
            context.to_string()
        };

        let prompt = format!(
            "You clean and segment a chat transcript for a personal memory system.\n\
             There are two blocks below:\n\
             - CONTEXT: the previous ~30 minutes of messages, for understanding only. \
             Do NOT segment or return these; they are background to make sense of the new messages.\n\
             - NEW MESSAGES: each line starts with a message id in parentheses, e.g. (1700000000.0001) alice: hello.\n\n\
             Group the NEW MESSAGES into coherent conversation segments — a segment is a run of messages about the same thing. \
             Each new message belongs to exactly one segment.\n\
             For each segment return the list of its message ids, copied EXACTLY as given (do not invent ids, only use ids from NEW MESSAGES).\n\
             Set is_noise=true when a segment is pure chatter with nothing worth remembering \
             (greetings, 'ok'/'thanks', emoji, idle small talk). \
             Set is_noise=false when it has anything substantive: topics, decisions, tasks, questions, status updates, \
             or a '[reactions on this message: ...]' line where someone reacts meaningfully (e.g. a checkmark agreeing \
             to a proposal).\n\n\
             CONTEXT:\n{context_block}\n\n\
             NEW MESSAGES:\n{new_messages}"
        );

        let v = self.generate_json(&prompt, schema).await?;
        let parsed: serde_json::Map<String, Value> = serde_json::from_value(v)?;
        let segs = parsed
            .get("segments")
            .cloned()
            .unwrap_or(Value::Array(vec![]));
        Ok(serde_json::from_value(segs)?)
    }

    // agentic loop: the model may call tools before producing its final text.
    // the first `max_tool_calls` run freely; beyond that, `gate` decides each
    // further round (a human can approve, or deny with a reason fed to the model).
    // a denial ends tool use so the model must answer with what it has.
    pub async fn generate_with_tools(
        &self,
        history: &[(String, String)],
        prompt: &str,
        tool_decls: &[Value],
        runner: &dyn ToolRunner,
        max_tool_calls: usize,
        gate: &mut dyn ApprovalGate,
        sink: &dyn EventSink,
    ) -> Result<ToolOutcome> {
        const HARD_CAP: usize = 64; // runaway backstop; real bound is the user/budget
        // prior turns go in as bare Q/A so the model can resolve "we"/"it"/"still";
        // only the current turn carries the heavy FACTS block.
        let mut contents: Vec<Value> = history
            .iter()
            .map(|(role, text)| json!({ "role": role, "parts": [{ "text": text }] }))
            .collect();
        contents.push(json!({ "role": "user", "parts": [{ "text": prompt }] }));
        let mut used = 0usize;
        let mut trace = Vec::new();
        let mut tools_off = false;

        for _ in 0..HARD_CAP {
            let mut body = json!({
                "contents": contents,
                "generationConfig": { "temperature": 0.3 }
            });
            if !tools_off {
                body["tools"] = json!([{ "functionDeclarations": tool_decls }]);
                body["toolConfig"] = json!({ "functionCallingConfig": { "mode": "AUTO" } });
            }

            let parts = self.stream_turn(&body, sink).await?;

            let calls: Vec<Value> = parts
                .iter()
                .filter(|p| p.get("functionCall").is_some())
                .cloned()
                .collect();

            if calls.is_empty() || tools_off {
                // Gemini sometimes returns no text (a stray call or truncated turn),
                // which surfaced as a blank answer. retry tool-free, then fall back.
                let mut text = join_text(&parts);
                let mut tries = 0;
                while text.trim().is_empty() && tries < 2 {
                    tries += 1;
                    text = self.answer_no_tools(&contents).await.unwrap_or_default();
                    if !text.trim().is_empty() {
                        sink.emit(AskEvent::Token(text.clone()));
                    }
                }
                if text.trim().is_empty() {
                    text = "I couldn't get a response that time — please ask again.".into();
                }
                return Ok(ToolOutcome { text, trace });
            }

            sink.emit(AskEvent::TurnReset);
            contents.push(json!({ "role": "model", "parts": parts.clone() }));
            let mut response_parts = Vec::new();
            let mut denied = false;
            for call in &calls {
                let fc = call.get("functionCall").unwrap();
                let name = fc.get("name").and_then(Value::as_str).unwrap_or_default();
                let id = fc.get("id").and_then(Value::as_str);
                let args = fc
                    .get("args")
                    .and_then(|a| a.get("args"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();

                // each call past the budget needs explicit approval
                if used >= max_tool_calls {
                    if let Approval::Deny(reason) = gate.approve(&[describe_call(call)]).await {
                        let denial = match reason {
                            Some(r) if !r.trim().is_empty() => {
                                format!("Tool call denied by the user. Reason: {r}")
                            }
                            _ => "Tool call denied by the user.".to_string(),
                        };
                        trace.push(format!("{name} (denied)"));
                        let mut fr = json!({ "name": name, "response": { "result": denial } });
                        if let Some(id) = id {
                            fr["id"] = json!(id);
                        }
                        response_parts.push(json!({ "functionResponse": fr }));
                        denied = true;
                        continue;
                    }
                }

                trace.push(format!("{name} {}", args.join(" ")));
                sink.emit(AskEvent::Tool(format!("{name} {}", args.join(" "))));
                let output = runner.run(name, &args).await;
                used += 1;

                let mut fr = json!({ "name": name, "response": { "result": output } });
                if let Some(id) = id {
                    fr["id"] = json!(id);
                }
                response_parts.push(json!({ "functionResponse": fr }));
            }
            contents.push(json!({ "role": "user", "parts": response_parts }));
            if denied {
                tools_off = true; // a denial ends tool use; next turn must answer
            }
        }

        let text = self
            .answer_no_tools(&contents)
            .await
            .unwrap_or_default()
            .trim()
            .to_string();
        let text = if text.is_empty() {
            "I couldn't get a response that time — please ask again.".into()
        } else {
            text
        };
        Ok(ToolOutcome { text, trace })
    }

    // one SSE turn: stream chunks, emit text deltas live, and merge everything
    // back into a parts array shaped exactly like the non-streaming response so
    // the tool loop doesn't care which transport produced it.
    async fn stream_turn(&self, body: &Value, sink: &dyn EventSink) -> Result<Vec<Value>> {
        use futures_util::StreamExt;

        let resp = self
            .http
            .post(format!("{BASE}/{}:streamGenerateContent", self.model))
            .query(&[("key", self.api_key.as_str()), ("alt", "sse")])
            .json(body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let v: Value = resp.json().await.unwrap_or_default();
            let msg = v
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(anyhow!("gemini {status}: {msg}"));
        }

        let mut parts: Vec<Value> = Vec::new();
        let mut buf = String::new();
        let mut stream = resp.bytes_stream();

        while let Some(chunk) = stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(nl) = buf.find('\n') {
                let line = buf[..nl].trim_end_matches('\r').to_string();
                buf.drain(..=nl);
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
                let Some(new_parts) = v
                    .pointer("/candidates/0/content/parts")
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for p in new_parts {
                    if let Some(t) = p.get("text").and_then(Value::as_str) {
                        sink.emit(AskEvent::Token(t.to_string()));
                        match parts.last_mut().and_then(|lp| lp.get_mut("text")) {
                            Some(Value::String(prev)) => prev.push_str(t),
                            _ => parts.push(json!({ "text": t })),
                        }
                    } else {
                        parts.push(p.clone());
                    }
                }
            }
        }
        Ok(parts)
    }

    // one tool-free generation over the running conversation, returning its text.
    // used to coax a final answer when the agentic loop ends with no usable text.
    async fn answer_no_tools(&self, contents: &[Value]) -> Result<String> {
        let body = json!({
            "contents": contents,
            "generationConfig": { "temperature": 0.3 }
        });
        let v: Value = self
            .http
            .post(format!("{BASE}/{}:generateContent", self.model))
            .query(&[("key", self.api_key.as_str())])
            .json(&body)
            .send()
            .await?
            .json()
            .await?;
        let parts = v
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(join_text(&parts))
    }

    pub async fn extract(&self, transcript: &str) -> Result<Extraction> {
        let schema = json!({
            "type": "object",
            "properties": {
                "entities": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "ref": { "type": "string" },
                            "type": { "type": "string", "enum": ["Topic", "Person", "Decision", "Task"] },
                            "name": { "type": "string" },
                            "description": { "type": "string" }
                        },
                        "required": ["ref", "type", "name"]
                    }
                },
                "relations": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "source": { "type": "string" },
                            "target": { "type": "string" },
                            "type": { "type": "string" },
                            "context": { "type": "string" },
                            "quote": { "type": "string" },
                            "is_decision": { "type": "boolean" }
                        },
                        "required": ["source", "target", "type"]
                    }
                }
            },
            "required": ["entities", "relations"]
        });

        let prompt = format!(
            "You extract a knowledge graph from a chat transcript for a personal memory system.\n\
             Identify meaningful entities (Topic, Person, Decision, Task) and the relations between them.\n\
             IGNORE trivial chatter: greetings, 'lol', 'ok', 'thanks', emoji-only messages.\n\
             Only capture things worth remembering: topics discussed, decisions made, tasks assigned, who is involved.\n\
             Give each entity a short stable 'ref' (e1, e2, …) used by relations.\n\
             Relation 'type' is an UPPER_SNAKE verb phrase (e.g. AGREED_ON, TALKED_ABOUT, ASSIGNED_TO, RESPONSIBLE_FOR).\n\
             Set is_decision=true on a relation only when it records a concrete decision.\n\
             'context' is a concise one-line SUMMARY of what supports this relation.\n\
             'quote' is the VERBATIM text from the message that supports it (copy the words exactly, no paraphrasing).\n\n\
             REACTIONS: a line like '[reactions on this message: :white_check_mark: from Ana, Bob]' means Ana and Bob \
             reacted to THAT message. Treat a meaningful reaction as that person's stance on the message's subject — \
             e.g. :white_check_mark:/:heavy_check_mark:/:+1:/:thumbsup: on a proposal = that person AGREED/APPROVED it, \
             so emit a relation from that person to the relevant topic/decision. Capture the MEANING, never the emoji: \
             set 'context' to what it means ('Ana agreed to the proposal') and set 'quote' to the verbatim text of the \
             message they reacted to (what they are responding to), NOT the reaction line. Ignore reactions with no clear \
             stance (:joy:, :laughing:, :eyes:, etc.).\n\
             If nothing is worth remembering, return empty arrays.\n\n\
             TRANSCRIPT:\n{transcript}"
        );

        let v = self.generate_json(&prompt, schema).await?;
        Ok(serde_json::from_value(v)?)
    }

    // are these two extracted entities the same real-world thing?
    pub async fn same_entity(&self, kind: &str, a: &str, b: &str) -> Result<bool> {
        let schema = json!({
            "type": "object",
            "properties": { "same": { "type": "boolean" } },
            "required": ["same"]
        });
        let prompt = format!(
            "Two {kind} entities were extracted from chats. Are they the SAME real-world {kind}?\n\
             A: {a}\nB: {b}\n\
             Answer same=true only if they clearly refer to the same thing."
        );
        let v = self.generate_json(&prompt, schema).await?;
        Ok(v.get("same").and_then(Value::as_bool).unwrap_or(false))
    }

    // turn a context-dependent follow-up ("did we offer a solution?") into a
    // standalone search query using the conversation so far, so the memory
    // retrieval embeds the real topic instead of the bare pronouns.
    pub async fn condense_query(
        &self,
        history: &[(String, String)],
        question: &str,
    ) -> Result<String> {
        let schema = json!({
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        });
        let mut convo = String::new();
        for (role, text) in history {
            let who = if role == "model" { "Assistant" } else { "User" };
            convo.push_str(&format!("{who}: {text}\n"));
        }
        let prompt = format!(
            "Given the conversation so far and the user's latest message, rewrite the latest \
             message as a standalone search query that captures what they're actually asking about. \
             Resolve pronouns and references (we, it, that, still, the issue) into concrete nouns \
             using the conversation. Keep it short — just the search query, no explanation. If the \
             latest message is already self-contained, return it unchanged.\n\n\
             CONVERSATION:\n{convo}\n\
             LATEST MESSAGE: {question}"
        );
        let v = self.generate_json(&prompt, schema).await?;
        let q = v
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(question);
        Ok(q.to_string())
    }

    // look at one conversation segment and decide what TODOs it implies: brand-new
    // tasks to create, and/or status changes to existing open todos (someone picked
    // it up, it got blocked, it got resolved). open_todos is (id, status, title+details)
    // so the model resolves/advances real ones instead of duplicating them.
    pub async fn reconcile_todos(
        &self,
        channel: &str,
        segment: &str,
        open_todos: &[(i64, String, String)],
    ) -> Result<TodoActions> {
        let schema = json!({
            "type": "object",
            "properties": {
                "create": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "details": { "type": "string" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "blocked"] }
                        },
                        "required": ["title", "status"]
                    }
                },
                "updates": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "integer" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "blocked", "done", "dismissed"] },
                            "reason": { "type": "string" },
                            "quote": { "type": "string" }
                        },
                        "required": ["id", "status", "reason"]
                    }
                }
            },
            "required": ["create", "updates"]
        });

        let open_block = if open_todos.is_empty() {
            "(none open)".to_string()
        } else {
            open_todos
                .iter()
                .map(|(id, status, desc)| format!("- [#{id}] ({status}) {desc}"))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let prompt = format!(
            "You maintain a TODO board from a team's chat. Read the SEGMENT (a coherent run of \
             messages from #{channel}) and decide what actionable tasks it implies.\n\n\
             CREATE a todo only for a concrete commitment or action item — someone agreeing to do \
             something, a problem that needs fixing, a follow-up that was requested. Phrase the title \
             as who-does-what, e.g. \"Tom to check the API docs, requested by Grace\". \
             Do NOT create todos for idle chatter, questions already answered, or vague intentions. \
             New todos start as 'pending', or 'in_progress' if someone is already on it, or 'blocked' \
             if it's explicitly waiting on something.\n\n\
             UPDATE an existing OPEN TODO when the segment shows it moved: someone started it \
             (in_progress), it got stuck (blocked), it's finished/resolved (done), or it turned out \
             irrelevant (dismissed). Reference the todo by its #id. Prefer updating an existing todo \
             over creating a near-duplicate. Give a short 'reason' and, when possible, a verbatim \
             'quote' from the segment that justifies the change.\n\n\
             If nothing applies, return empty arrays.\n\n\
             OPEN TODOS:\n{open_block}\n\n\
             SEGMENT:\n{segment}"
        );

        let v = self.generate_json(&prompt, schema).await?;
        Ok(serde_json::from_value(v).unwrap_or_default())
    }
}

fn call_name(call: &Value) -> &str {
    call.pointer("/functionCall/name")
        .and_then(Value::as_str)
        .unwrap_or("tool")
}

// "name arg1 arg2" for showing a pending tool call in the approval prompt
fn describe_call(call: &Value) -> String {
    let name = call_name(call);
    let args = call
        .pointer("/functionCall/args/args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    if args.is_empty() {
        name.to_string()
    } else {
        format!("{name} {args}")
    }
}

// concatenate the text parts of a Gemini response (ignores functionCall/thought parts)
fn join_text(parts: &[Value]) -> String {
    parts
        .iter()
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("")
}
