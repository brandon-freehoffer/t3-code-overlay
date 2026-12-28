//! What the overlay knows about T3 Code, read leniently from its JSON so that new server
//! fields don't break an older overlay.
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    NeedsApproval,
    NeedsAnswer,
    Failed,
    Working,
    /// Finished, and not opened since.
    Finished,
    Idle,
}

impl Phase {
    pub fn needs_you(self) -> bool {
        matches!(self, Phase::NeedsApproval | Phase::NeedsAnswer)
    }
    pub fn label(self) -> &'static str {
        match self {
            Phase::NeedsApproval => "Needs approval",
            Phase::NeedsAnswer => "Has a question",
            Phase::Failed => "Failed",
            Phase::Working => "Working",
            Phase::Finished => "Finished",
            Phase::Idle => "Idle",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub id: String,
    pub title: String,
    pub project: String,
    pub model: String,
    pub phase: Phase,
    pub subagent: bool,
    pub request_id: Option<String>,
    pub error: Option<String>,
    pub updated_at: i64,
    pub working_since: Option<i64>,
}

pub fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub(crate) fn millis(v: &Value, key: &str) -> Option<i64> {
    text(v, key)?.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond())
}

pub(crate) fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

pub(crate) fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Mirrors the order T3 Code's own status uses: a waiting request outranks the run's status.
fn phase(t: &Value) -> Phase {
    match t.get("pendingRuntimeRequest").and_then(|r| text(r, "kind")) {
        Some("user_input") => return Phase::NeedsAnswer,
        Some("auth_refresh") | None => {}
        Some(_) => return Phase::NeedsApproval,
    }
    let tasks = list(t, "pendingBackgroundTasks");
    if tasks.iter().any(|b| flag(b, "needsUserAction")) {
        return Phase::NeedsAnswer;
    }
    match text(t, "activityRunStatus").or_else(|| text(t, "status")).unwrap_or("idle") {
        "preparing" | "starting" | "running" | "waiting" | "queued" => Phase::Working,
        "failed" => Phase::Failed,
        "completed" => {
            let unread = match (millis(t, "latestRunCompletedAt"), millis(t, "lastVisitedAt")) {
                (Some(done), Some(seen)) => done > seen,
                (Some(_), None) => true,
                _ => false,
            };
            let quiet = flag(t, "latestRunQuiet") || flag(t, "latestRunStopRequested");
            if unread && !quiet { Phase::Finished } else { Phase::Idle }
        }
        _ => Phase::Idle,
    }
}

/// T3 Code's thread and project list, kept current from the `subscribeShell` stream.
#[derive(Default, Debug)]
pub struct Shell {
    loaded: bool,
    threads: HashMap<String, Value>,
    projects: HashMap<String, Value>,
}

impl Shell {
    pub fn apply(&mut self, item: &Value) {
        let by_id = |rows: &[Value]| {
            rows.iter()
                .filter_map(|r| Some((text(r, "id")?.to_string(), r.clone())))
                .collect::<HashMap<_, _>>()
        };
        match text(item, "kind") {
            Some("snapshot") => {
                let s = &item["snapshot"];
                // Later snapshots that name resolved roots only refresh project details; their
                // thread list is always empty and must not clear ours.
                let projects_only = self.loaded && item.get("resolvedRepositoryIdentityRoots").is_some();
                if !projects_only {
                    self.threads = by_id(list(s, "threads"));
                }
                self.loaded = true;
                self.projects = by_id(list(s, "projects"));
            }
            Some("thread.updated") => {
                let thread = &item["thread"];
                if let Some(id) = text(thread, "id") {
                    if text(item, "location") == Some("active") {
                        self.threads.insert(id.into(), thread.clone());
                    } else {
                        self.threads.remove(id);
                    }
                }
            }
            Some("thread.removed") if text(item, "location") == Some("active") => {
                self.threads.remove(text(item, "threadId").unwrap_or_default());
            }
            Some("project.updated") => {
                if let Some(id) = text(&item["project"], "id") {
                    self.projects.insert(id.into(), item["project"].clone());
                }
            }
            Some("project.removed") => {
                self.projects.remove(text(item, "projectId").unwrap_or_default());
            }
            _ => {}
        }
    }

    /// Threads worth showing, the ones that need the user first.
    pub fn agents(&self) -> Vec<Agent> {
        let mut out: Vec<Agent> = self.threads.values().filter_map(|t| self.agent(t)).collect();
        out.sort_by(|a, b| {
            (a.phase, -a.updated_at, &a.id).cmp(&(b.phase, -b.updated_at, &b.id))
        });
        out
    }

    fn agent(&self, t: &Value) -> Option<Agent> {
        if t.get("deletedAt").is_some_and(|d| !d.is_null()) {
            return None;
        }
        let phase = phase(t);
        let lineage = &t["lineage"];
        let subagent = text(lineage, "relationshipToParent") == Some("subagent")
            || flag(lineage, "sideChat")
            || flag(lineage, "workflowStep");
        // Children stay out of the list, as in T3 Code, unless one is waiting on the user.
        let settled = text(t, "settledOverride") == Some("settled");
        if (subagent && !phase.needs_you())
            || (settled && !phase.needs_you() && phase != Phase::Working)
        {
            return None;
        }
        let project = text(t, "projectId").and_then(|id| self.projects.get(id));
        Some(Agent {
            id: text(t, "id")?.into(),
            title: text(t, "title").filter(|s| !s.trim().is_empty()).unwrap_or("Untitled").into(),
            project: project.and_then(|p| text(p, "title")).unwrap_or("No project").into(),
            model: text(&t["modelSelection"], "model").unwrap_or_default().into(),
            phase,
            subagent,
            request_id: t.get("pendingRuntimeRequest").and_then(|r| text(r, "id")).map(Into::into),
            error: text(t, "lastError").map(Into::into),
            updated_at: millis(t, "updatedAt").unwrap_or(0),
            working_since: millis(t, "activityRunStartedAt")
                .or_else(|| millis(t, "latestRunStartedAt"))
                .filter(|_| phase == Phase::Working),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User(String),
    Agent(String),
    /// One line of tool activity.
    Tool(String),
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub label: String,
    pub description: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub question: String,
    pub choices: Vec<Choice>,
    pub multi: bool,
    pub min_selections: usize,
    pub custom: bool,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub decision: String,
    pub label: String,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Approval { id: String, kind: String, prompt: String, reason: Option<String>, options: Vec<Decision> },
    Questions { id: String, questions: Vec<Question> },
    /// Something only T3 Code itself can collect, such as a secret, or one that expired.
    Elsewhere { id: String, why: String },
}

impl Request {
    pub fn id(&self) -> &str {
        match self {
            Request::Approval { id, .. } | Request::Questions { id, .. } | Request::Elsewhere { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Detail {
    pub entries: Vec<Entry>,
    pub requests: Vec<Request>,
}

fn clip(s: &str, max: usize) -> String {
    let line = s.trim();
    match line.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.into(),
    }
}

fn one_line(s: &str) -> String {
    clip(&s.split_whitespace().collect::<Vec<_>>().join(" "), 160)
}

fn tool_line(kind: &str, item: &Value) -> Option<String> {
    let title = text(item, "title").filter(|t| !t.trim().is_empty());
    Some(one_line(&match kind {
        "command_execution" => format!("$ {}", text(item, "input").or(title)?),
        "file_change" => format!("Edited {}", text(item, "fileName").or(title)?),
        "dynamic_tool" => title.or_else(|| text(item, "toolName"))?.into(),
        "web_search" => format!("Searched {}", title.unwrap_or("the web")),
        "file_search" => format!("Looked for {}", text(item, "pattern").or(title).unwrap_or("files")),
        "subagent" => format!("Subagent: {}", title.unwrap_or("running")),
        "system_notice" => text(item, "message")?.into(),
        "run_interrupt_result" => "Stopped".into(),
        _ => return None,
    }))
}

fn approval(id: &str, item: &Value) -> Request {
    let listed: Vec<Decision> = list(item, "options")
        .iter()
        .filter_map(|o| {
            Some(Decision {
                decision: text(o, "decision")?.into(),
                label: text(o, "label")?.into(),
                warning: text(o, "warning").map(Into::into),
            })
        })
        .collect();
    let plain = |decision: &str, label: &str| Decision {
        decision: decision.into(),
        label: label.into(),
        warning: None,
    };
    let mut options = if listed.is_empty() {
        vec![plain("accept", "Allow once"), plain("acceptForSession", "Allow for session")]
    } else {
        listed
    };
    if !options.iter().any(|o| o.decision == "decline" || o.decision == "cancel") {
        options.push(plain("decline", "Deny"));
    }
    let mut prompt = text(item, "prompt").or_else(|| text(item, "title")).unwrap_or("").to_string();
    // Push-hook approvals list what would run; never hide that behind a one-line prompt.
    if let Some(hooks) = item.get("pushHooks") {
        for file in list(hooks, "files").iter().filter_map(Value::as_str) {
            prompt.push_str(&format!("\n{file}"));
        }
        for c in list(hooks, "commands") {
            prompt.push_str(&format!(
                "\n{}: {}",
                text(c, "name").unwrap_or(""),
                text(c, "command").unwrap_or("")
            ));
        }
    }
    Request::Approval {
        id: id.into(),
        kind: text(item, "requestKind").unwrap_or("permission").into(),
        prompt,
        reason: text(item, "reason").map(Into::into),
        options,
    }
}

fn questions(id: &str, item: &Value) -> Request {
    let parsed = list(item, "questions")
        .iter()
        .filter_map(|q| {
            Some(Question {
                id: text(q, "id")?.into(),
                question: text(q, "question").or_else(|| text(q, "header"))?.into(),
                choices: list(q, "options")
                    .iter()
                    .filter_map(|o| {
                        let label = text(o, "label")?;
                        let description = text(o, "description").unwrap_or("");
                        Some(Choice {
                            label: label.into(),
                            description: if description == label { "" } else { description }.into(),
                            value: text(o, "value").unwrap_or(label).into(),
                        })
                    })
                    .collect(),
                multi: flag(q, "multiSelect"),
                min_selections: q.get("minSelections").and_then(Value::as_u64).unwrap_or(1) as usize,
                custom: q.get("allowCustomAnswer").and_then(Value::as_bool).unwrap_or(true),
                required: q.get("required").and_then(Value::as_bool).unwrap_or(true),
            })
        })
        .collect();
    Request::Questions { id: id.into(), questions: parsed }
}

/// Reads a bounded thread snapshot into the last messages and whatever it is waiting on.
pub fn detail(snapshot: &Value) -> Detail {
    let projection = &snapshot["projection"];
    let items: Vec<&Value> = list(projection, "visibleTurnItems")
        .iter()
        .map(|row| row.get("item").unwrap_or(row))
        .collect();

    let mut entries = Vec::new();
    for item in &items {
        let kind = text(item, "type").unwrap_or_default();
        let entry = match kind {
            "user_message" => text(item, "text").map(|t| Entry::User(t.trim().into())),
            "assistant_message" => text(item, "text").map(|t| Entry::Agent(t.trim().into())),
            "error" => {
                let failure = item.get("failure").and_then(|f| text(f, "message"));
                failure.or_else(|| text(item, "message")).map(|t| Entry::Error(t.into()))
            }
            _ => tool_line(kind, item).map(Entry::Tool),
        };
        match entry {
            Some(Entry::User(t) | Entry::Agent(t)) if t.is_empty() => {}
            Some(entry) => entries.push(entry),
            None => {}
        }
    }
    const KEEP: usize = 60;
    entries.drain(..entries.len().saturating_sub(KEEP));

    let turn_items = list(projection, "turnItems");
    let requests = list(projection, "runtimeRequests")
        .iter()
        .filter(|r| text(r, "status") == Some("pending") && text(r, "kind") != Some("auth_refresh"))
        .filter_map(|r| {
            let id = text(r, "id")?;
            let elsewhere = |why: &str| Request::Elsewhere { id: id.into(), why: why.into() };
            if text(&r["responseCapability"], "type") == Some("not_resumable") {
                return Some(elsewhere("This request can't be answered any more. Send a message to continue."));
            }
            let item = items
                .iter()
                .copied()
                .chain(turn_items)
                .find(|i| text(i, "requestId") == Some(id));
            Some(match item.map(|i| (text(i, "type").unwrap_or_default(), i)) {
                Some(("approval_request", i)) => approval(id, i),
                Some(("user_input_request", i)) => match questions(id, i) {
                    Request::Questions { questions, .. } if questions.is_empty() => {
                        elsewhere("Open T3 Code to answer this one.")
                    }
                    request => request,
                },
                _ => elsewhere("Open T3 Code to answer this one."),
            })
        })
        .collect();
    Detail { entries, requests }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn thread(id: &str, extra: Value) -> Value {
        let mut t = json!({"id": id, "projectId": "p", "title": id, "status": "idle",
            "lineage": {"relationshipToParent": null}, "updatedAt": "2026-12-28T19:19:22.544Z"});
        t.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        t
    }

    fn shell(threads: Vec<Value>) -> Shell {
        let mut s = Shell::default();
        s.apply(&json!({"kind":"snapshot","snapshot":{"threads":threads,"projects":[{"id":"p","title":"Proj"}]}}));
        s
    }

    #[test]
    fn puts_threads_that_need_you_first_and_hides_the_rest() {
        let s = shell(vec![
            thread("idle", json!({})),
            thread("run", json!({"activityRunStatus":"running","status":"running"})),
            thread("ask", json!({"status":"waiting","pendingRuntimeRequest":{"id":"r1","kind":"user_input"}})),
            thread("ok", json!({"status":"waiting","pendingRuntimeRequest":{"id":"r2","kind":"command"}})),
            thread("settled", json!({"status":"completed","settledOverride":"settled"})),
            thread("child", json!({"status":"running","lineage":{"relationshipToParent":"subagent"}})),
            thread("child-waits", json!({"status":"waiting","lineage":{"relationshipToParent":"subagent"},
                "pendingRuntimeRequest":{"id":"r3","kind":"file-change"}, "updatedAt":"2026-12-28T19:19:21Z"})),
        ]);
        let got: Vec<_> = s.agents().into_iter().map(|a| a.id).collect();
        assert_eq!(got, ["ok", "child-waits", "ask", "run", "idle"]);
    }

    #[test]
    fn project_refreshes_keep_the_threads() {
        let mut s = shell(vec![thread("a", json!({}))]);
        s.apply(&json!({"kind":"snapshot","resolvedRepositoryIdentityRoots":["/p"],
            "snapshot":{"threads":[],"projects":[{"id":"p","title":"Renamed"}]}}));
        assert_eq!(s.agents()[0].project, "Renamed");
        s.apply(&json!({"kind":"snapshot","snapshot":{"threads":[],"projects":[]}}));
        assert!(s.agents().is_empty());
    }

    #[test]
    fn finished_means_unread() {
        let done = json!({"status":"completed","latestRunCompletedAt":"2026-12-28T19:19:22Z","lastVisitedAt":"2026-12-28T19:00:00Z"});
        let read = json!({"status":"completed","latestRunCompletedAt":"2026-12-28T19:19:22Z","lastVisitedAt":"2026-12-28T19:20:00Z"});
        assert_eq!(shell(vec![thread("a", done)]).agents()[0].phase, Phase::Finished);
        assert_eq!(shell(vec![thread("a", read)]).agents()[0].phase, Phase::Idle);
    }

    #[test]
    fn follows_the_stream() {
        let mut s = shell(vec![thread("a", json!({}))]);
        s.apply(&json!({"kind":"thread.updated","location":"active","thread":thread("b", json!({}))}));
        assert_eq!(s.agents().len(), 2);
        s.apply(&json!({"kind":"thread.updated","location":"archive","thread":thread("b", json!({}))}));
        s.apply(&json!({"kind":"thread.removed","location":"active","threadId":"a"}));
        assert!(s.agents().is_empty());
    }

    #[test]
    fn an_approval_can_always_be_denied_and_unknown_requests_go_elsewhere() {
        let d = detail(&json!({"projection":{
            "runtimeRequests":[
                {"id":"r1","kind":"command","status":"pending","responseCapability":{"type":"live"}},
                {"id":"r2","kind":"user_input","status":"pending","responseCapability":{"type":"live"}},
                {"id":"r3","kind":"command","status":"resolved"}],
            "visibleTurnItems":[{"item":{"type":"approval_request","requestId":"r1","requestKind":"command",
                "prompt":"rm -rf build","options":[{"decision":"accept","label":"Yes"}]}}]}}));
        assert_eq!(d.requests.len(), 2);
        let Request::Approval { options, prompt, .. } = &d.requests[0] else { panic!() };
        assert_eq!(prompt, "rm -rf build");
        assert_eq!(options.iter().map(|o| o.decision.as_str()).collect::<Vec<_>>(), ["accept", "decline"]);
        assert!(matches!(&d.requests[1], Request::Elsewhere { id, .. } if id == "r2"));
    }
}
