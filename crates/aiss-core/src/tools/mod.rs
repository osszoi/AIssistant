use async_trait::async_trait;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::time::Duration;

use crate::db;
use crate::gemini::ToolRunner;

const MAX_OUTPUT: usize = 8 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

struct Tool {
    name: &'static str,
    cli: &'static str,
    description: &'static str,
}

fn registry() -> &'static [Tool] {
    &[
        Tool {
            name: "kubectl",
            cli: "kubectl",
            description: "Run a READ-ONLY kubectl command against the user's current cluster. \
                Pass args as a list, e.g. [\"get\",\"pods\",\"-n\",\"prod\"]. \
                Allowed verbs only: get, describe, logs, top, explain, api-resources, api-versions, cluster-info, version.",
        },
        Tool {
            name: "gh",
            cli: "gh",
            description: "Run a READ-ONLY GitHub CLI command. e.g. [\"pr\",\"list\",\"--state\",\"open\"]. \
                Allowed: issue list/view/status, pr list/view/diff/checks/status, repo view/list, run list/view, release list/view, search, api (GET only).",
        },
        Tool {
            name: "gcloud",
            cli: "gcloud",
            description: "Run a READ-ONLY gcloud command. e.g. [\"run\",\"services\",\"list\"]. \
                Only list/describe/get-*/read/tail verbs are allowed; never create/delete/update/set/deploy/etc.",
        },
        Tool {
            name: "jira",
            cli: "jira",
            description: "Run a READ-ONLY Jira CLI command. \
                e.g. [\"issue\",\"list\",\"--jql\",\"reporter = \\\"Grace\\\" ORDER BY created DESC\",\"--plain\"]. \
                Allowed: issue list/view, sprint list, epic list, board list, project list. Use --plain for parseable output.",
        },
        Tool {
            name: "confluence",
            cli: "confluence",
            description: "Read Confluence. Subcommands as args: \
                [\"search\",\"<CQL>\"] to find pages (e.g. text ~ \\\"onboarding\\\"), \
                [\"get_page\",\"<numeric id>\"] to read a page's body, \
                [\"list_spaces\"] to list spaces. Read-only.",
        },
    ]
}

fn describe(tool: &Tool, org: &str) -> String {
    if org.is_empty() || !matches!(tool.cli, "jira" | "confluence") {
        return tool.description.to_string();
    }
    format!("{} It holds {org}'s data.", tool.description)
}

// function declarations handed to gemini; every tool takes a single string[] of args
pub fn declarations(conn: &Connection) -> Vec<Value> {
    let org = db::get_config(conn, "org_name").ok().flatten().unwrap_or_default();
    registry()
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": describe(t, org.trim()),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "args": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "The command arguments, each as a separate list element."
                        }
                    },
                    "required": ["args"]
                }
            })
        })
        .collect()
}

// holds resolved creds (not the Connection — it isn't Sync/Send)
pub struct CliRunner {
    jira_config_file: Option<String>,
    jira_api_token: Option<String>,
    confluence_site: Option<String>,
    confluence_email: Option<String>,
    confluence_token: Option<String>,
    http: reqwest::Client,
}

impl CliRunner {
    pub fn new(conn: &Connection) -> Self {
        let get = |k: &str| db::get_config(conn, k).ok().flatten();
        Self {
            jira_config_file: get("jira_config_file"),
            jira_api_token: get("jira_api_token"),
            confluence_site: get("confluence_site"),
            confluence_email: get("confluence_email"),
            confluence_token: get("confluence_api_token"),
            http: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl ToolRunner for CliRunner {
    async fn run(&self, name: &str, args: &[String]) -> String {
        let Some(tool) = registry().iter().find(|t| t.name == name) else {
            return format!("refused: unknown tool '{name}'");
        };
        if let Err(e) = validate(tool.cli, args) {
            return format!("refused: {e}");
        }
        if tool.cli == "confluence" {
            self.confluence(args).await
        } else {
            self.execute(tool.cli, args).await
        }
    }
}

impl CliRunner {
    async fn execute(&self, cli: &str, args: &[String]) -> String {
        let mut cmd = tokio::process::Command::new(cli);
        cmd.args(args);
        cmd.kill_on_drop(true);
        // jira's auth lives in a shell alias we can't see; inject the stored config
        if cli == "jira" {
            if let Some(cfg) = &self.jira_config_file {
                cmd.env("JIRA_CONFIG_FILE", cfg);
            }
            if let Some(tok) = &self.jira_api_token {
                cmd.env("JIRA_API_TOKEN", tok);
            }
        }

    let out = match tokio::time::timeout(TIMEOUT, cmd.output()).await {
        Err(_) => return format!("error: `{cli}` timed out after {}s", TIMEOUT.as_secs()),
        Ok(Err(e)) => return format!("error running `{cli}`: {e}"),
        Ok(Ok(o)) => o,
    };

    let mut body = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        body = format!("(exit {})\n{body}\n{err}", out.status.code().unwrap_or(-1));
    }
        truncate(&body)
    }

    // confluence has no CLI binary — we hit its read-only REST API directly,
    // building the GET ourselves so the model never controls the URL or method
    async fn confluence(&self, args: &[String]) -> String {
        let (Some(site), Some(email), Some(token)) =
            (&self.confluence_site, &self.confluence_email, &self.confluence_token)
        else {
            return "refused: confluence is not configured (set confluence_site, confluence_email, confluence_api_token)".into();
        };
        let site = site.trim_end_matches('/');

        let req = match args[0].as_str() {
            "list_spaces" => self
                .http
                .get(format!("{site}/wiki/api/v2/spaces"))
                .query(&[("limit", "25")]),
            "get_page" => self
                .http
                .get(format!("{site}/wiki/api/v2/pages/{}", args[1]))
                .query(&[("body-format", "storage")]),
            "search" => self
                .http
                .get(format!("{site}/wiki/rest/api/content/search"))
                .query(&[("cql", args[1].as_str()), ("limit", "10")]),
            other => return format!("refused: unknown confluence subcommand '{other}'"),
        };

        let resp = match tokio::time::timeout(TIMEOUT, req.basic_auth(email, Some(token)).send()).await
        {
            Err(_) => return "error: confluence request timed out".into(),
            Ok(Err(e)) => return format!("error calling confluence: {e}"),
            Ok(Ok(r)) => r,
        };
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let body = if status.is_success() {
            body
        } else {
            format!("(http {status})\n{body}")
        };
        truncate(&body)
    }
}

fn truncate(s: &str) -> String {
    if s.len() <= MAX_OUTPUT {
        return s.to_string();
    }
    let cut = s
        .char_indices()
        .take_while(|(i, _)| *i < MAX_OUTPUT)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    format!("{}\n…[truncated]", &s[..cut])
}

// the safety gate: only read/list/fetch verbs ever reach the shell-free argv.
fn validate(cli: &str, args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err(format!("`{cli}` needs at least one argument"));
    }
    let a0 = args[0].as_str();
    let a1 = args.get(1).map(String::as_str);
    match cli {
        "kubectl" => {
            const READ: &[&str] = &[
                "get", "describe", "logs", "top", "explain", "api-resources", "api-versions",
                "cluster-info", "version",
            ];
            if READ.contains(&a0) {
                Ok(())
            } else {
                Err(format!("kubectl '{a0}' is not a read-only verb"))
            }
        }
        "gh" => {
            const READ: &[(&str, &[&str])] = &[
                ("issue", &["list", "view", "status"]),
                ("pr", &["list", "view", "diff", "checks", "status"]),
                ("repo", &["view", "list"]),
                ("run", &["list", "view"]),
                ("release", &["list", "view"]),
                ("search", &["issues", "prs", "repos", "code", "commits"]),
                ("api", &[]),
            ];
            let Some((_, subs)) = READ.iter().find(|(g, _)| *g == a0) else {
                return Err(format!("gh '{a0}' is not an allowed read command"));
            };
            if a0 == "api" {
                const WRITES: &[&str] = &["-X", "--method", "-f", "--field", "-F", "--raw-field", "--input"];
                if args.iter().any(|a| WRITES.contains(&a.as_str())) {
                    return Err("gh api is restricted to plain GET requests".into());
                }
                return Ok(());
            }
            match a1 {
                Some(sub) if subs.contains(&sub) => Ok(()),
                _ => Err(format!("gh {a0} '{}' is not a read-only subcommand", a1.unwrap_or(""))),
            }
        }
        "gcloud" => {
            const MUTATE: &[&str] = &[
                "create", "delete", "update", "set", "add", "remove", "deploy", "import",
                "restart", "reset", "disable", "enable", "attach", "detach", "clear", "patch",
                "apply", "migrate", "rollback", "promote", "cancel", "abandon", "drain", "resume",
                "suspend", "start", "stop", "run", "call", "ssh", "scp",
            ];
            const READ: &[&str] = &["list", "describe", "read", "get", "tail", "search"];
            let has_mutation = args.iter().any(|a| {
                let t = a.as_str();
                MUTATE.iter().any(|m| t == *m || t.starts_with(&format!("{m}-")))
            });
            if has_mutation {
                return Err("gcloud command contains a non-read verb".into());
            }
            let has_read = args.iter().any(|a| {
                let t = a.as_str();
                READ.iter().any(|r| t == *r || t.starts_with(&format!("{r}-")))
            });
            if has_read {
                Ok(())
            } else {
                Err("gcloud command has no read verb (list/describe/get/read/tail)".into())
            }
        }
        "jira" => {
            const READ: &[(&str, &[&str])] = &[
                ("issue", &["list", "view"]),
                ("sprint", &["list"]),
                ("epic", &["list"]),
                ("board", &["list"]),
                ("project", &["list"]),
                ("me", &[]),
            ];
            let Some((_, subs)) = READ.iter().find(|(g, _)| *g == a0) else {
                return Err(format!("jira '{a0}' is not an allowed read command"));
            };
            if subs.is_empty() {
                return Ok(());
            }
            match a1 {
                Some(sub) if subs.contains(&sub) => Ok(()),
                _ => Err(format!("jira {a0} '{}' is not a read-only subcommand", a1.unwrap_or(""))),
            }
        }
        "confluence" => match a0 {
            "list_spaces" => Ok(()),
            "get_page" => match a1 {
                Some(id) if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Ok(()),
                _ => Err("confluence get_page needs a numeric page id".into()),
            },
            "search" => {
                if args.len() >= 2 && !args[1].trim().is_empty() {
                    Ok(())
                } else {
                    Err("confluence search needs a CQL query".into())
                }
            }
            other => Err(format!("confluence '{other}' is not a valid subcommand")),
        },
        other => Err(format!("unknown cli '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_name_only_reaches_jira_and_confluence() {
        let jira = registry().iter().find(|t| t.name == "jira").unwrap();
        let gh = registry().iter().find(|t| t.name == "gh").unwrap();
        assert!(describe(jira, "Acme").contains("Acme"));
        assert_eq!(describe(jira, ""), jira.description);
        assert_eq!(describe(gh, "Acme"), gh.description);
    }
}
