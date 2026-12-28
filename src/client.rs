//! Talks to a T3 Code server: pairs with a one-time code, keeps one WebSocket open for the
//! thread list and commands, and reads the open thread over HTTP.
use crate::{
    limits::{self, Limits},
    model::{self, Agent, Detail, Shell},
    pairing,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
};
use tokio_tungstenite::tungstenite::Message;

const PROTOCOL: &str = "2";
/// All the overlay may do: read threads, and message, answer or stop them.
const SCOPES: &str = "orchestration:read orchestration:operate";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// Opening the panel asks T3 Code to read the plan limits again, at most this often.
const LIMITS_AGE: Duration = Duration::from_secs(60);
const SILENCE_LIMIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Link {
    #[default]
    Unpaired,
    Pairing,
    Connecting,
    Connected,
    /// Retrying by itself; the text says what went wrong last.
    Offline(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Send {
    Sending,
    Sent,
    Failed(String),
}

#[derive(Default)]
pub struct State {
    pub link: Link,
    pub pair_error: Option<String>,
    /// False until the first thread list arrives on this connection.
    pub loaded: bool,
    pub agents: Vec<Agent>,
    pub open: Option<String>,
    pub detail: Option<Detail>,
    pub detail_error: Option<String>,
    /// Delivery of the latest reply, by thread.
    pub replies: HashMap<String, Send>,
    /// Requests answered but not yet cleared by the server.
    pub answering: HashSet<String>,
    pub stopping: HashSet<String>,
    pub notice: Option<String>,
    pub limits: Vec<limits::Account>,
}

#[derive(Debug, Clone)]
pub enum Cmd {
    Pair(String),
    Unpair,
    Open(Option<String>),
    Reply { thread: String, text: String },
    Approve { thread: String, request: String, decision: String },
    Answer { thread: String, request: String, answers: Value },
    Stop { thread: String },
    RefreshLimits,
}

#[derive(Debug, Clone)]
pub struct Credentials {
    pub base_url: String,
    pub token: String,
}

/// Called on the network thread when a pairing succeeds or ends, to save it.
pub type OnCredentials = Box<dyn Fn(Option<&Credentials>) + std::marker::Send>;
/// Called whenever the shared state changed, so the window can redraw.
pub type OnChange = Box<dyn Fn() + std::marker::Send>;

#[derive(Clone)]
pub struct Client {
    state: Arc<Mutex<State>>,
    commands: UnboundedSender<Cmd>,
}

impl Client {
    #[allow(deprecated)] // `ring` builds without extra tools on every target; that matters more here.
    pub fn start(saved: Option<Credentials>, on_credentials: OnCredentials, on_change: OnChange) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let state = Arc::new(Mutex::new(State::default()));
        let (commands, inbox) = unbounded_channel();
        let worker = Worker {
            state: state.clone(),
            http: http_client(),
            on_credentials,
            on_change,
            inbox,
        };
        std::thread::Builder::new()
            .name("t3-connection".into())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("network runtime")
                    .block_on(worker.run(saved))
            })
            .expect("network thread");
        Self { state, commands }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn send(&self, cmd: Cmd) {
        // Mark it in flight at once so the button that sent it can't be pressed twice.
        let mut s = self.state();
        match &cmd {
            Cmd::Pair(_) => {
                s.link = Link::Pairing;
                s.pair_error = None;
            }
            Cmd::Open(thread) => {
                if s.open != *thread {
                    s.detail = None;
                    s.detail_error = None;
                }
                s.open = thread.clone();
            }
            Cmd::Reply { thread, .. } => {
                s.replies.insert(thread.clone(), Send::Sending);
            }
            Cmd::Approve { request, .. } | Cmd::Answer { request, .. } => {
                s.answering.insert(request.clone());
            }
            Cmd::Stop { thread } => {
                s.stopping.insert(thread.clone());
            }
            Cmd::Unpair | Cmd::RefreshLimits => {}
        }
        drop(s);
        let _ = self.commands.send(cmd);
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent(concat!("t3-overlay/", env!("CARGO_PKG_VERSION")))
        // The bearer token must never follow a redirect to another place.
        .redirect(reqwest::redirect::Policy::none())
        .tls_backend_rustls()
        .build()
        .expect("HTTP client")
}

enum End {
    /// The server no longer accepts the token.
    Rejected,
    Retry(String),
    Switch(Option<Credentials>),
    Closed,
}

struct Pending {
    cmd: Cmd,
    sent: Instant,
}

struct Worker {
    state: Arc<Mutex<State>>,
    http: reqwest::Client,
    on_credentials: OnCredentials,
    on_change: OnChange,
    inbox: UnboundedReceiver<Cmd>,
}

fn unreachable(base: &str) -> String {
    format!("Can't reach T3 Code at {}. Is it running?", base.trim_end_matches('/'))
}

impl Worker {
    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
        (self.on_change)();
    }

    async fn run(mut self, mut creds: Option<Credentials>) {
        let mut failures = 0u32;
        loop {
            let Some(current) = creds.clone() else {
                match self.inbox.recv().await {
                    Some(Cmd::Pair(link)) => creds = self.pair(&link).await,
                    Some(cmd) => self.fail(&cmd, "Connect to T3 Code first."),
                    None => return,
                }
                failures = 0;
                continue;
            };
            self.update(|s| {
                if !matches!(s.link, Link::Offline(_)) {
                    s.link = Link::Connecting;
                }
            });
            let mut connected = false;
            match self.session(&current, &mut connected).await {
                End::Closed => return,
                End::Switch(next) => {
                    creds = next;
                    failures = 0;
                }
                End::Rejected => {
                    creds = None;
                    (self.on_credentials)(None);
                    self.update(|s| {
                        *s = State {
                            pair_error: Some("T3 Code signed this overlay out. Pair it again.".into()),
                            ..State::default()
                        }
                    });
                }
                End::Retry(why) => {
                    failures = if connected { 0 } else { (failures + 1).min(4) };
                    self.update(|s| {
                        s.link = Link::Offline(why);
                        s.loaded = false;
                    });
                    let wait = sleep(Duration::from_secs(1 << failures));
                    tokio::pin!(wait);
                    loop {
                        tokio::select! {
                            _ = &mut wait => break,
                            cmd = self.inbox.recv() => match cmd {
                                None => return,
                                Some(Cmd::Unpair) => { creds = self.unpair(); break }
                                Some(Cmd::Pair(link)) => {
                                    if let Some(new) = self.pair(&link).await { creds = Some(new) }
                                    break
                                }
                                Some(cmd) => self.fail(&cmd, "Not connected to T3 Code right now."),
                            }
                        }
                    }
                }
            }
        }
    }

    fn unpair(&self) -> Option<Credentials> {
        (self.on_credentials)(None);
        self.update(|s| *s = State::default());
        None
    }

    async fn pair(&self, link: &str) -> Option<Credentials> {
        match self.exchange(link).await {
            Ok(creds) => {
                (self.on_credentials)(Some(&creds));
                self.update(|s| *s = State { link: Link::Connecting, ..State::default() });
                Some(creds)
            }
            Err(why) => {
                self.update(|s| {
                    s.link = Link::Unpaired;
                    s.pair_error = Some(why);
                });
                None
            }
        }
    }

    async fn exchange(&self, link: &str) -> Result<Credentials, String> {
        let target = pairing::parse(link)?;
        let form = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"),
            ("subject_token", &target.credential),
            ("subject_token_type", "urn:t3:params:oauth:token-type:environment-bootstrap"),
            ("requested_token_type", "urn:ietf:params:oauth:token-type:access_token"),
            ("scope", SCOPES),
            ("client_label", "T3 Overlay"),
            ("client_device_type", "desktop"),
            ("client_os", std::env::consts::OS),
        ];
        let response = self
            .http
            .post(format!("{}oauth/token", target.base_url))
            .form(&form)
            .send()
            .await
            .map_err(|_| unreachable(&target.base_url))?;
        let status = response.status();
        if status.is_client_error() {
            return Err("T3 Code didn't accept that code. Codes work once and expire after a few minutes, so make a new link.".into());
        }
        if !status.is_success() {
            return Err(format!("T3 Code answered with an error ({status})."));
        }
        let body: Value = response.json().await.map_err(|_| "That address isn't a T3 Code server.")?;
        let token = model::text(&body, "access_token").ok_or("That address isn't a T3 Code server.")?;
        Ok(Credentials { base_url: target.base_url, token: token.into() })
    }

    /// Undo the in-flight mark of a command that didn't go through, and say why.
    fn fail(&self, cmd: &Cmd, why: &str) {
        self.update(|s| match cmd {
            Cmd::Reply { thread, .. } => {
                s.replies.insert(thread.clone(), Send::Failed(why.into()));
            }
            Cmd::Approve { request, .. } | Cmd::Answer { request, .. } => {
                s.answering.remove(request);
                s.notice = Some(why.into());
            }
            Cmd::Stop { thread } => {
                s.stopping.remove(thread);
                s.notice = Some(why.into());
            }
            Cmd::Pair(_) | Cmd::Unpair | Cmd::Open(_) | Cmd::RefreshLimits => {}
        });
    }

    async fn ticket(&self, creds: &Credentials) -> Result<String, End> {
        // Servers from before ticket audiences only have the bare path.
        for path in ["api/auth/websocket-ticket/rpc", "api/auth/websocket-ticket"] {
            let response = self
                .http
                .post(format!("{}{path}", creds.base_url))
                .bearer_auth(&creds.token)
                .send()
                .await
                .map_err(|_| End::Retry(unreachable(&creds.base_url)))?;
            match response.status().as_u16() {
                401 | 403 => return Err(End::Rejected),
                404 => continue,
                200..=299 => {
                    let body: Value = response.json().await.unwrap_or_default();
                    if let Some(ticket) = model::text(&body, "ticket") {
                        return Ok(ticket.into());
                    }
                }
                code => return Err(End::Retry(format!("T3 Code answered with an error ({code})."))),
            }
        }
        Err(End::Retry("That address isn't answering like a T3 Code server.".into()))
    }

    async fn session(&mut self, creds: &Credentials, connected: &mut bool) -> End {
        let ticket = match self.ticket(creds).await {
            Ok(t) => t,
            Err(end) => return end,
        };
        let mut url = url::Url::parse(&creds.base_url.replacen("http", "ws", 1)).expect("saved URL");
        url.set_path("/ws");
        url.query_pairs_mut()
            .append_pair("orchestrationProtocol", PROTOCOL)
            .append_pair("wsTicket", &ticket);
        let socket = match timeout(HTTP_TIMEOUT, tokio_tungstenite::connect_async(url.as_str())).await {
            Ok(Ok((socket, _))) => socket,
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r))) if r.status().as_u16() == 426 => {
                return End::Retry("This T3 Code version needs a newer overlay.".into());
            }
            _ => return End::Retry(unreachable(&creds.base_url)),
        };
        let (mut out, mut incoming) = socket.split();
        let mut next_id = 1u64;
        let shell_id = next_id.to_string();
        if out.send(request(&shell_id, "orchestration.subscribeShell", json!({}))).await.is_err() {
            return End::Retry(unreachable(&creds.base_url));
        }
        // Provider status carries the plan limits. The agents work without it, so a failure is ignored.
        next_id += 1;
        let config_id = next_id.to_string();
        let options = json!({"omitKeybindings":true,"usageLimitSources":true,"workspaceSnapshotsOnDemand":true,"providerCatalogsOnDemand":true});
        let _ = out.send(request(&config_id, "subscribeServerConfig", options)).await;
        let mut limits = Limits::default();
        let mut limits_asked: Option<Instant> = None;

        let mut shell = Shell::default();
        let mut pending: HashMap<String, Pending> = HashMap::new();
        let mut last_frame = Instant::now();
        let mut tick = interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut refresh = interval(Duration::from_millis(700));
        refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut stale = true;
        let (details_tx, mut details) = unbounded_channel::<(String, Result<Detail, String>)>();
        let mut fetching = false;
        let mut end = None;

        while end.is_none() {
            tokio::select! {
                frame = incoming.next() => {
                    last_frame = Instant::now();
                    let text = match frame {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                            end = Some(End::Retry("Lost the connection to T3 Code. Reconnecting…".into()));
                            continue;
                        }
                        Some(Ok(_)) => continue,
                    };
                    let Ok(body) = serde_json::from_str::<Value>(&text) else { continue };
                    let messages = match body { Value::Array(all) => all, one => vec![one] };
                    for message in messages {
                        let id = match &message["requestId"] {
                            Value::String(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            _ => String::new(),
                        };
                        match model::text(&message, "_tag") {
                            Some("Chunk") => {
                                let ack = json!({"_tag":"Ack","requestId":id}).to_string();
                                let _ = out.send(Message::text(ack)).await;
                                if id == config_id {
                                    let mut changed = false;
                                    for event in message["values"].as_array().into_iter().flatten() {
                                        changed |= limits.apply(event);
                                    }
                                    if changed {
                                        let accounts = limits.accounts();
                                        self.update(|s| s.limits = accounts);
                                    }
                                }
                                if id != shell_id { continue }
                                for item in message["values"].as_array().into_iter().flatten() {
                                    shell.apply(item);
                                }
                                *connected = true;
                                stale = true;
                                let agents = shell.agents();
                                self.update(|s| {
                                    let waiting: HashSet<&String> = agents.iter().filter_map(|a| a.request_id.as_ref()).collect();
                                    // The open thread's own refresh clears requests the list doesn't name.
                                    let listed: HashSet<String> = s.detail.iter().flat_map(|d| &d.requests).map(|r| r.id().to_string()).collect();
                                    s.answering.retain(|r| waiting.contains(r) || listed.contains(r));
                                    s.stopping.retain(|t| agents.iter().any(|a| &a.id == t && (a.phase == model::Phase::Working || a.phase.needs_you())));
                                    s.link = Link::Connected;
                                    s.loaded = true;
                                    s.agents = agents;
                                });
                            }
                            Some("Exit") if id == shell_id => {
                                let why = failure(&message["exit"]).unwrap_or_else(|| "T3 Code closed the thread list.".into());
                                end = Some(End::Retry(why));
                            }
                            Some("Exit") => {
                                let Some(done) = pending.remove(&id) else { continue };
                                stale = true;
                                match failure(&message["exit"]) {
                                    Some(why) => self.fail(&done.cmd, &why),
                                    None => if let Cmd::Reply { thread, .. } = done.cmd {
                                        self.update(|s| { s.replies.insert(thread, Send::Sent); });
                                    }
                                }
                            }
                            Some("Defect") => end = Some(End::Retry("T3 Code reported an internal error. Reconnecting…".into())),
                            _ => {}
                        }
                    }
                }
                cmd = self.inbox.recv() => {
                    let payload = match &cmd {
                        None => { end = Some(End::Closed); continue }
                        Some(Cmd::Unpair) => { end = Some(End::Switch(self.unpair())); continue }
                        Some(Cmd::Pair(link)) => {
                            let next = self.pair(link).await.or_else(|| Some(creds.clone()));
                            end = Some(End::Switch(next));
                            continue
                        }
                        Some(Cmd::RefreshLimits) => {
                            if limits_asked.is_none_or(|at| at.elapsed() > LIMITS_AGE) {
                                limits_asked = Some(Instant::now());
                                next_id += 1;
                                // The answer arrives on the config stream.
                                let _ = out.send(request(&next_id.to_string(), "server.refreshProviders", json!({"limitsOnly":true}))).await;
                            }
                            continue
                        }
                        Some(Cmd::Open(thread)) => {
                            stale = true;
                            refresh.reset_immediately();
                            let Some(thread) = thread else { continue };
                            json!({"type":"thread.visit","threadId":thread,"visitedAt":now(),"opened":true})
                        }
                        Some(Cmd::Reply { thread, text }) => json!({
                            "type":"message.dispatch","createdBy":"user","creationSource":"web","threadId":thread,
                            "messageId":new_id(),"text":text,"attachments":[],"deliveryIntent":"auto",
                            "dispatchMode":{"type":"start_immediately"}}),
                        Some(Cmd::Approve { thread, request, decision }) => json!({
                            "type":"runtime-request.respond","threadId":thread,"requestId":request,"decision":decision}),
                        Some(Cmd::Answer { thread, request, answers }) => json!({
                            "type":"runtime-request.respond","threadId":thread,"requestId":request,"answers":answers}),
                        Some(Cmd::Stop { thread }) => json!({"type":"thread.stop","threadId":thread}),
                    };
                    let mut payload = payload;
                    payload["commandId"] = json!(new_id());
                    next_id += 1;
                    let id = next_id.to_string();
                    pending.insert(id.clone(), Pending { cmd: cmd.unwrap(), sent: Instant::now() });
                    if out.send(request(&id, "orchestration.dispatchCommand", payload)).await.is_err() {
                        end = Some(End::Retry("Lost the connection to T3 Code. Reconnecting…".into()));
                    }
                }
                Some((thread, result)) = details.recv() => {
                    fetching = false;
                    self.update(|s| {
                        if s.open.as_ref() != Some(&thread) { return }
                        match result {
                            Ok(detail) => {
                                s.detail = Some(detail);
                                s.detail_error = None;
                            }
                            Err(why) => s.detail_error = Some(why),
                        }
                    });
                }
                _ = refresh.tick() => {
                    let open = {
                        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        s.open.clone().map(|id| {
                            let working = s.agents.iter().any(|a| a.id == id && a.phase == model::Phase::Working);
                            (id, working)
                        })
                    };
                    // The list only changes at milestones, so follow a working thread's text by re-reading it.
                    if let Some((thread, working)) = open && (stale || working) && !fetching {
                        stale = false;
                        fetching = true;
                        let (http, creds, tx) = (self.http.clone(), creds.clone(), details_tx.clone());
                        tokio::spawn(async move {
                            let result = fetch_detail(&http, &creds, &thread).await;
                            let _ = tx.send((thread, result));
                        });
                    }
                }
                _ = tick.tick() => {
                    if last_frame.elapsed() > SILENCE_LIMIT {
                        end = Some(End::Retry("T3 Code stopped responding. Reconnecting…".into()));
                        continue;
                    }
                    let _ = out.send(Message::text(r#"{"_tag":"Ping"}"#)).await;
                    let late: Vec<String> = pending.iter().filter(|(_, p)| p.sent.elapsed() > COMMAND_TIMEOUT).map(|(id, _)| id.clone()).collect();
                    for id in late {
                        let p = pending.remove(&id).unwrap();
                        self.fail(&p.cmd, "T3 Code didn't confirm this in time. Check the thread before trying again.");
                    }
                }
            }
        }
        for p in pending.values() {
            self.fail(&p.cmd, "The connection dropped before T3 Code confirmed this. Check the thread before trying again.");
        }
        let _ = timeout(Duration::from_secs(1), out.close()).await;
        end.unwrap()
    }
}

async fn fetch_detail(http: &reqwest::Client, creds: &Credentials, thread: &str) -> Result<Detail, String> {
    let mut url = url::Url::parse(&creds.base_url).map_err(|e| e.to_string())?;
    url.path_segments_mut()
        .map_err(|_| "Bad server address")?
        .clear()
        .extend(["api", "orchestration", "threads", thread, "bounded"]);
    let response = http
        .get(url)
        .bearer_auth(&creds.token)
        .header("x-t3-orchestration-protocol", PROTOCOL)
        .send()
        .await
        .map_err(|_| "Couldn't load this thread.")?;
    if !response.status().is_success() {
        return Err(format!("Couldn't load this thread ({}).", response.status().as_u16()));
    }
    let body: Value = response.json().await.map_err(|_| "Couldn't read this thread.")?;
    Ok(model::detail(&body))
}

fn request(id: &str, method: &str, payload: Value) -> Message {
    Message::text(json!({"_tag":"Request","id":id,"tag":method,"payload":payload,"headers":[]}).to_string())
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn now() -> String {
    // T3 Code reads millisecond timestamps.
    format!("{:.3}", jiff::Timestamp::now())
}

/// The reason in a failed RPC exit, or None when it succeeded.
fn failure(exit: &Value) -> Option<String> {
    if model::text(exit, "_tag") == Some("Success") {
        return None;
    }
    let message = exit["cause"].as_array().into_iter().flatten().find_map(|c| {
        model::text(&c["error"], "message").or_else(|| model::text(&c["defect"], "message")).map(String::from)
    });
    Some(message.unwrap_or_else(|| "T3 Code refused this.".into()))
}
