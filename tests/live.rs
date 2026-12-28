//! Runs against a real T3 Code server. Skipped unless T3_TEST_PAIRING_URL and T3_TEST_SETUP are set;
//! T3_TEST_SETUP names JSON holding thread ids from the fake agent: {"approve","question","long","echo"}.
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use t3_overlay::{
    client::{Client, Cmd, Link, Send},
    model::{Entry, Phase, Request},
};

fn wait<T>(what: &str, client: &Client, mut f: impl FnMut(&t3_overlay::client::State) -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f(&client.state()) {
            return v;
        }
        if start.elapsed() > Duration::from_secs(6) {
            let s = client.state();
            panic!("timed out: {what}\nlink {:?}\nnotice {:?}\nerr {:?}\nagents {:#?}\ndetail {:#?}", s.link, s.notice, s.detail_error, s.agents, s.detail);
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn drives_real_threads() {
    let (Ok(link), Ok(setup)) = (std::env::var("T3_TEST_PAIRING_URL"), std::env::var("T3_TEST_SETUP")) else { return };
    let ids: Value = serde_json::from_str(&setup).unwrap();
    let id = |k: &str| ids[k].as_str().unwrap().to_string();
    let client = Client::start(None, Box::new(|_| {}), Box::new(|| {}));

    client.send(Cmd::Pair("http://127.0.0.1:3773/pair#token=WRONGWRONG22".into()));
    wait("bad code is refused", &client, |s| (s.link == Link::Unpaired).then(|| s.pair_error.clone()).flatten());
    client.send(Cmd::Pair(link));
    wait("connected", &client, |s| (s.link == Link::Connected && s.loaded).then_some(()));
    let phase = |t: &str, p: Phase| {
        wait(&format!("{t} is {p:?}"), &client, |s| s.agents.iter().any(|a| a.id == t && a.phase == p).then_some(()))
    };

    // Approval
    let t = id("approve");
    phase(&t, Phase::NeedsApproval);
    client.send(Cmd::Open(Some(t.clone())));
    let (request, prompt, options) = wait("approval card", &client, |s| match s.detail.as_ref()?.requests.first()? {
        Request::Approval { id, prompt, options, .. } => Some((id.clone(), prompt.clone(), options.clone())),
        _ => None,
    });
    println!("approval: {prompt:?} {options:?}");
    assert!(prompt.contains("db:migrate"));
    client.send(Cmd::Approve { thread: t.clone(), request: request.clone(), decision: "accept".into() });
    wait("approved text", &client, |s| s.detail.as_ref()?.entries.iter().any(|e| matches!(e, Entry::Agent(t) if t.contains("allow-once"))).then_some(()));
    wait("answer mark clears", &client, |s| (!s.answering.contains(&request)).then_some(()));
    // Answering twice must surface an error or be harmless, never hang.
    client.send(Cmd::Approve { thread: t.clone(), request, decision: "decline".into() });
    wait("second answer settles", &client, |s| s.answering.is_empty().then_some(()));

    // Question
    let t = id("question");
    phase(&t, Phase::NeedsAnswer);
    client.send(Cmd::Open(Some(t.clone())));
    let (request, qs) = wait("question card", &client, |s| match s.detail.as_ref()?.requests.first()? {
        Request::Questions { id, questions } => Some((id.clone(), questions.clone())),
        _ => None,
    });
    println!("question: {qs:?}");
    client.send(Cmd::Answer { thread: t.clone(), request, answers: json!({ &qs[0].id: qs[0].choices[1].value }) });
    wait("answer text", &client, |s| s.detail.as_ref()?.entries.iter().any(|e| matches!(e, Entry::Agent(t) if t.contains("Stay flexible"))).then_some(()));

    // Reply
    let t = id("echo");
    client.send(Cmd::Open(Some(t.clone())));
    client.send(Cmd::Reply { thread: t.clone(), text: "ping from overlay".into() });
    wait("reply sent", &client, |s| (s.replies.get(&t) == Some(&Send::Sent)).then_some(()));
    wait("echo", &client, |s| s.detail.as_ref()?.entries.iter().any(|e| matches!(e, Entry::Agent(t) if t.contains("ping from overlay"))).then_some(()));

    // Streaming text and stop
    let t = id("long");
    phase(&t, Phase::Working);
    client.send(Cmd::Open(Some(t.clone())));
    wait("streamed text", &client, |s| s.detail.as_ref()?.entries.iter().any(|e| matches!(e, Entry::Agent(t) if t.contains("Step"))).then_some(()));
    client.send(Cmd::Stop { thread: t.clone() });
    phase(&t, Phase::Idle);
    wait("stop mark clears", &client, |s| s.stopping.is_empty().then_some(()));

    client.send(Cmd::Reply { thread: "no-such-thread".into(), text: "x".into() });
    let why = wait("unknown thread fails", &client, |s| match s.replies.get("no-such-thread") {
        Some(Send::Failed(why)) => Some(why.clone()),
        _ => None,
    });
    println!("unknown thread: {why}");
}
