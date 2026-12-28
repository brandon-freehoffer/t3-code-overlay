//! Plan limits: how much of each provider subscription is left, as T3 Code reports it.
use crate::model::{flag, list, millis, text};
use serde_json::Value;

/// At or below this much left, the strip says so.
const LOW: f64 = 20.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub label: String,
    /// Percent of the allowance still available.
    pub left: f64,
    pub resets_at: Option<i64>,
    /// Running out of this one stops the agent, so it is worth a warning.
    blocks: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub name: String,
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    /// Why there are no windows to show.
    pub note: Option<String>,
    /// The same login can be reported more than once.
    login: Option<String>,
}

/// The accounts behind the agents, kept current from the `subscribeServerConfig` stream.
#[derive(Default)]
pub struct Limits {
    providers: Vec<Account>,
    sources: Vec<Account>,
}

impl Limits {
    /// Returns whether the event was about limits.
    pub fn apply(&mut self, event: &Value) -> bool {
        match text(event, "type") {
            Some("snapshot") => self.providers = providers(&event["config"]),
            Some("providerStatuses") => self.providers = providers(&event["payload"]),
            Some("usageLimitSourcesUpdated") => {
                self.sources = list(&event["payload"], "sources").iter().flat_map(source).collect()
            }
            _ => return false,
        }
        true
    }

    pub fn accounts(&self) -> Vec<Account> {
        let mut out: Vec<Account> = Vec::new();
        for account in self.providers.iter().chain(&self.sources) {
            let same = out.iter_mut().find(|a| a.login.is_some() && a.login == account.login);
            match same {
                // One report can fail while another has the numbers.
                Some(known) if known.windows.is_empty() && !account.windows.is_empty() => *known = account.clone(),
                Some(_) => {}
                None => out.push(account.clone()),
            }
        }
        out
    }
}

fn providers(config: &Value) -> Vec<Account> {
    list(config, "providers")
        .iter()
        .filter(|p| flag(p, "enabled") && flag(p, "installed") && text(p, "availability") != Some("unavailable"))
        .filter_map(|p| {
            let auth = &p["auth"];
            let name = text(p, "displayName").or_else(|| text(p, "instanceId"))?;
            account(name, text(auth, "label"), text(auth, "email"), text(p, "driver")?, p.get("usageLimits")?)
        })
        .collect()
}

/// Accounts read through a usage hub the user added in T3 Code.
fn source(source: &Value) -> Vec<Account> {
    let hub = list(source, "accounts").iter().filter_map(|a| {
        let name = text(a, "email").or_else(|| text(a, "id"))?;
        account(name, text(a, "plan"), text(a, "email"), text(a, "driver")?, a.get("usageLimits")?)
    });
    let quota = list(source, "quotaAccounts").iter().filter_map(|a| account(text(a, "label")?, None, None, "", a));
    hub.chain(quota).collect()
}

fn account(name: &str, plan: Option<&str>, email: Option<&str>, driver: &str, limits: &Value) -> Option<Account> {
    let windows = windows(driver, list(limits, "windows"));
    let note = if !windows.is_empty() {
        None
    } else if flag(limits, "needsUsageAccess") {
        Some("Allow usage access in T3 Code to see this.".to_string())
    } else {
        // Accounts without a plan, such as API keys, have nothing to show.
        let why = &limits["unavailable"];
        (text(why, "reason") == Some("probeFailed"))
            .then(|| text(why, "message").unwrap_or("T3 Code couldn't read this.").to_string())
    };
    if windows.is_empty() && note.is_none() {
        return None;
    }
    let login = email.or_else(|| text(limits, "credentialFingerprint")).map(|l| format!("{driver}:{}", l.to_lowercase()));
    Some(Account { name: name.into(), plan: plan.map(String::from), windows, note, login })
}

/// Drops the windows T3 Code itself leaves out because another one already covers them.
fn windows(driver: &str, all: &[Value]) -> Vec<Window> {
    let has = |id: &str| all.iter().any(|w| text(w, "id") == Some(id));
    let codex_plan = driver == "codex" && (has("primary") || has("secondary"));
    let claude_plan = driver == "claudeAgent" && (has("five_hour") || has("seven_day"));
    let cursor_split = driver == "cursor" && has("autoPercentUsed") && has("apiPercentUsed");
    all.iter()
        .filter_map(|w| {
            let id = text(w, "id")?;
            if (codex_plan && id == "individual") || (cursor_split && id == "totalPercentUsed") {
                return None;
            }
            Some(Window {
                label: text(w, "label")?.into(),
                left: (100.0 - w["usedPercent"].as_f64()?).clamp(0.0, 100.0),
                resets_at: millis(w, "resetsAt"),
                // On a Claude plan, monthly spend only pays for use beyond the plan.
                blocks: !flag(w, "overageAllowed") && !(claude_plan && id == "monthly_spend"),
            })
        })
        .collect()
}

impl Window {
    /// Whole percent, never rounded down to nothing while some is left.
    pub fn percent(&self) -> u32 {
        if self.left > 0.0 { self.left.round().max(1.0) as u32 } else { 0 }
    }

    pub fn is_low(&self) -> bool {
        self.left <= LOW
    }

    pub fn resets(&self, now: i64) -> Option<String> {
        let minutes = (self.resets_at? - now).div_euclid(60_000);
        Some(match minutes {
            ..0 => "resets now".into(),
            0..60 => format!("resets in {}m", minutes.max(1)),
            60..1440 => format!("resets in {}h {}m", minutes / 60, minutes % 60),
            _ => format!("resets in {}d {}h", minutes / 1440, minutes % 1440 / 60),
        })
    }
}

impl Account {
    /// The window closest to running out, if it is close enough to mention over the game.
    pub fn running_low(&self, now: i64) -> Option<&Window> {
        self.windows
            .iter()
            .filter(|w| w.blocks && w.is_low() && w.resets_at.is_none_or(|at| at > now))
            .min_by(|a, b| a.left.total_cmp(&b.left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn provider(driver: &str, email: &str, limits: Value) -> Value {
        json!({"instanceId":driver,"driver":driver,"displayName":driver,"enabled":true,"installed":true,
            "auth":{"status":"authenticated","email":email,"label":"Max"},"usageLimits":limits})
    }

    fn window(id: &str, used: f64) -> Value {
        json!({"id":id,"kind":"other","label":id,"usedPercent":used,"resetsAt":"2026-12-28T12:00:00.000Z"})
    }

    #[test]
    fn reads_accounts_and_skips_those_without_a_plan() {
        let mut limits = Limits::default();
        let mut off = provider("grok", "x", json!({"windows":[window("weekly", 5.0)]}));
        off["enabled"] = json!(false);
        assert!(limits.apply(&json!({"type":"snapshot","config":{"providers":[
            provider("claudeAgent", "me@x", json!({"windows":[window("five_hour", 90.0), window("monthly_spend", 100.0)]})),
            provider("codex", "me@x", json!({"windows":[window("primary", 10.0), window("individual", 100.0)]})),
            provider("cursor", "c", json!({"windows":[],"unavailable":{"reason":"unsupported"}})),
            provider("opencode", "o", json!({"windows":[],"unavailable":{"reason":"probeFailed"}})),
            off,
            {"instanceId":"fake","driver":"fake","enabled":true,"installed":true,"auth":{}},
        ]}})));
        let accounts = limits.accounts();
        let names: Vec<_> = accounts.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["claudeAgent", "codex", "opencode"]);
        assert_eq!(accounts[1].windows.len(), 1);
        assert!(accounts[2].note.is_some());

        let before = accounts[0].windows[0].resets_at.unwrap() - 125 * 60_000;
        // The spent monthly budget is only for extra use, so the session is what matters.
        let low = accounts[0].running_low(before).unwrap();
        assert_eq!((low.label.as_str(), low.percent()), ("five_hour", 10));
        assert_eq!(low.resets(before).as_deref(), Some("resets in 2h 5m"));
        assert_eq!(accounts[0].running_low(low.resets_at.unwrap()), None);
        assert_eq!(accounts[1].running_low(before), None);
    }

    #[test]
    fn one_login_shows_once() {
        let mut limits = Limits::default();
        limits.apply(&json!({"type":"providerStatuses","payload":{"providers":[
            provider("codex", "Me@x", json!({"windows":[],"unavailable":{"reason":"probeFailed"}}))]}}));
        limits.apply(&json!({"type":"usageLimitSourcesUpdated","payload":{"sources":[{
            "accounts":[{"id":"a","driver":"codex","email":"me@x","usageLimits":{"windows":[window("primary", 99.8)]}}],
            "quotaAccounts":[{"id":"q","label":"Team","windows":[window("m", 100.0)]}]}]}}));
        let accounts = limits.accounts();
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].windows[0].percent(), 1);
        assert_eq!((accounts[1].name.as_str(), accounts[1].windows[0].percent()), ("Team", 0));
        assert!(!limits.apply(&json!({"type":"settingsUpdated","payload":{}})));
    }
}
