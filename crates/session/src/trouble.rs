//! Why a provider did not answer, as far as the user can do something about it.

use std::time::{SystemTime, UNIX_EPOCH};

use pi_session_protocol::{Provider, ProviderFrom, ProviderState};
use serde_json::Value;

use crate::chat::Chat;
use crate::providers::{Intent, way_to_mend};

/// A run ended because the provider does not take the user's sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub provider: String,
    pub kind: TroubleKind,
    /// When, as Unix time in milliseconds.
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TroubleKind {
    /// Pi has no sign-in for it any more.
    SignedOut,
    /// What the provider said about the key.
    Refused(String),
    /// The sign-in with an account could not be renewed.
    Expired,
}

impl Trouble {
    /// `message` is one of the model's, that ended with an error.
    pub fn new(message: &Value) -> Option<Self> {
        if message["stopReason"] != "error" {
            return None;
        }
        let error = message["errorMessage"].as_str()?;
        let kind = if error.starts_with("Provider is not configured")
            || error.starts_with("No API key found")
            || error.starts_with("No API key for provider")
        {
            TroubleKind::SignedOut
        } else if error.starts_with("OAuth refresh failed") {
            // Without a network, it may still be good.
            if status(error).is_none_or(|s| !(400..=403).contains(&s)) {
                return None;
            }
            TroubleKind::Expired
        } else if status(error) == Some(401) || is_about_the_key(error) {
            let why = readable(error);
            let said = why.strip_prefix("401 ");
            let said = said.filter(|s| !s.starts_with("status code"));
            let why = said.unwrap_or(&why);
            TroubleKind::Refused(why.to_owned())
        } else {
            return None;
        };
        Some(Self {
            provider: message["provider"].as_str()?.to_owned(),
            kind,
            at: message["timestamp"].as_u64().unwrap_or(0),
        })
    }

    pub fn text(&self) -> String {
        let name = provider_name(&self.provider);
        match &self.kind {
            TroubleKind::SignedOut => format!("Signed out of {name}."),
            TroubleKind::Refused(why) => format!("{name} does not accept your sign-in: {why}"),
            TroubleKind::Expired => format!("Your sign-in for {name} has ended."),
        }
    }

    /// Whether the provider has another sign-in since. `looked` is when it
    /// was found to be as given.
    pub fn is_mended(&self, provider: &Provider, looked: u64) -> bool {
        // One that is refused is there all the same, so that says nothing.
        let is_back = self.kind == TroubleKind::SignedOut && looked > self.at;
        let is_new = provider.changed_at.is_some_and(|at| at > self.at);
        provider.state == ProviderState::Connected && (is_new || is_back)
    }
}

/// What the window knows of the user's sign-ins, to tell what a chat needs.
/// All times are Unix time in milliseconds.
#[derive(Debug, Default)]
pub struct SignIns {
    providers: Vec<Provider>,
    looked: u64,
    /// When the host was last asked, also if it did not answer.
    asked: u64,
}

impl SignIns {
    pub fn asking(&mut self, now: u64) {
        self.asked = now;
    }

    pub fn take_in(&mut self, providers: &[Provider], now: u64) {
        self.providers = providers.to_vec();
        self.looked = now;
    }

    /// Whether Pi can go on where this has stopped it.
    pub fn have_mended(&self, trouble: &Trouble) -> bool {
        let mut all = self.providers.iter();
        let provider = all.find(|p| p.id == trouble.provider);
        provider.is_some_and(|p| trouble.is_mended(p, self.looked))
    }

    /// What the button says that puts it right. It opens what
    /// [`way_to_mend`] says.
    pub fn remedy(&self, trouble: &Trouble) -> &'static str {
        let provider = self.providers.iter().find(|p| p.id == trouble.provider);
        let Some(provider) = provider else {
            return "Connect again";
        };
        match (way_to_mend(provider), provider.from) {
            // There is no sign-in any more.
            (_, None) => "Sign in again",
            (Some(Intent::Connect), Some(ProviderFrom::Account)) => "Use an API key",
            (Some(Intent::Connect), _) => "Replace key",
            (Some(_), _) => "Sign in again",
            (None, _) => "Show providers",
        }
    }

    /// Whether the host has to be asked, so that the chat says what is true.
    /// `is_back` is when the user comes back to the window: they may have
    /// signed in elsewhere.
    pub fn are_wanted(&self, chat: &Chat, is_back: bool) -> bool {
        if chat.is_working() {
            return false;
        }
        match &chat.trouble {
            Some(trouble) => !self.have_mended(trouble) && (is_back || self.asked <= trouble.at),
            None => is_back && chat.needs_model,
        }
    }
}

/// Gemini calls a wrong key a bad request, and a leaked one forbidden.
fn is_about_the_key(error: &str) -> bool {
    let error = error.to_lowercase();
    let says = [
        "api key not valid",
        "invalid api key",
        "incorrect api key",
        "api key expired",
        "api key was reported as leaked",
        "authentication token has been invalidated",
    ];
    says.iter().any(|says| error.contains(says))
}

/// The HTTP status of a refusal, where providers and Pi write it: first, or
/// after a word for it. Any other number can count anything.
fn status(error: &str) -> Option<u16> {
    let error = error.to_ascii_lowercase();
    // What follows is an error of its own.
    let renewal = error.strip_prefix("oauth refresh failed for ");
    let error = match renewal.and_then(|e| e.split_once(": ")) {
        Some((_, why)) => why,
        None => &error,
    };
    let is_part = |c: char| c.is_ascii_alphanumeric();
    error.match_indices(['4', '5']).find_map(|(at, _)| {
        let (before, rest) = error.split_at(at);
        let number = rest.split(|c| !is_part(c)).next()?;
        if number.len() != 3 || before.ends_with(is_part) {
            return None;
        }
        let before = before.trim_end_matches([' ', ':', '=']);
        let after = &rest[3..];
        let is_named = [
            "status",
            "status code",
            "http",
            "http/1.1",
            "http/2",
            "error",
        ]
        .iter()
        .any(|word| before.ends_with(word));
        let is_status = before.is_empty()
            || is_named
            || before.ends_with('(') && (after.starts_with(')') || after.starts_with(" unauth"));
        number.parse().ok().filter(|_| is_status)
    })
}

/// What a provider means by `400 {"error": {"message": "…"}}`, without the
/// places in Pi's own code where it was noticed.
pub(crate) fn readable(error: &str) -> String {
    let json = error.find('{').and_then(|at| {
        let json: Value = serde_json::from_str(&error[at..]).ok()?;
        let said = &json["error"]["message"];
        Some(said.as_str().or(json["message"].as_str())?.to_owned())
    });
    json.unwrap_or_else(|| {
        let end = error.find("; stack=").unwrap_or(error.len());
        error[..end].to_owned()
    })
}

/// Unix time in milliseconds.
pub fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_millis() as u64)
}

/// For a provider that the host was not asked about.
pub fn provider_name(id: &str) -> &str {
    match id {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "openai-codex" => "OpenAI Codex",
        "github-copilot" => "GitHub Copilot",
        "google" => "Google",
        "openrouter" => "OpenRouter",
        _ => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn trouble(error: &str) -> Option<TroubleKind> {
        let message = json!({"role": "assistant", "provider": "anthropic", "timestamp": 5,
            "stopReason": "error", "errorMessage": error});
        Trouble::new(&message).map(|t| t.kind)
    }

    /// As Pi 1.10.0 says it.
    #[test]
    fn only_what_a_new_sign_in_can_mend_is_one() {
        use TroubleKind::*;
        let refused = |why: &str| Some(Refused(why.into()));
        let long = "OAuth refresh failed for anthropic: request failed. details=";
        for (error, kind) in [
            ("Provider is not configured: anthropic", Some(SignedOut)),
            (
                "No API key found for anthropic.\n\nUse /login",
                Some(SignedOut),
            ),
            (
                r#"401 {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
                refused("invalid x-api-key"),
            ),
            (
                r#"{"error":{"code":400,"message":"API key not valid. Please pass a valid API key."}}"#,
                refused("API key not valid. Please pass a valid API key."),
            ),
            (
                &format!("{long}HTTP request failed. status=400; body=x"),
                Some(Expired),
            ),
            (
                &format!("{long}TypeError: fetch failed; stack=a:1638:16"),
                None,
            ),
            (&format!("{long}HTTP request failed. status=503"), None),
            // GitHub Copilot's.
            (
                "OAuth refresh failed for github-copilot: 401 Unauthorized: {}",
                Some(Expired),
            ),
            (
                "OAuth refresh failed for github-copilot: 403 Forbidden: no",
                Some(Expired),
            ),
            (
                "OAuth refresh failed for github-copilot: 502 Bad Gateway: 401",
                None,
            ),
            (
                "401 status code (no body)",
                refused("401 status code (no body)"),
            ),
            (
                r#"403 {"error":{"message":"This organization has been disabled."}}"#,
                None,
            ),
            (
                r#"400 {"error":{"message":"Your credit balance is too low"}}"#,
                None,
            ),
            ("429 slow down", None),
            (
                "401 Incorrect API key provided: sk-ab**cd.",
                refused("Incorrect API key provided: sk-ab**cd."),
            ),
            ("Request failed (401)", refused("Request failed (401)")),
            (
                r#"403 {"error":{"message":"Your API key was reported as leaked."}}"#,
                refused("Your API key was reported as leaked."),
            ),
            (
                r#"400 {"error":{"message":"API key expired. Please renew the API key."}}"#,
                refused("API key expired. Please renew the API key."),
            ),
            (
                "Your authentication token has been invalidated.",
                refused("Your authentication token has been invalidated."),
            ),
            ("No API key for provider: anthropic", Some(SignedOut)),
            ("Request timed out after 401 ms", None),
            ("prompt is too long: 401 tokens", None),
            ("prompt is too long (401 tokens)", None),
            ("500 after 401 ms", None),
        ] {
            assert_eq!(trouble(error), kind, "{error}");
        }
        let fine = json!({"provider": "anthropic", "stopReason": "aborted",
            "errorMessage": "401"});
        assert_eq!(Trouble::new(&fine), None);
    }

    fn provider(state: &str, changed: Option<u64>) -> Provider {
        let mut p = json!({"id": "anthropic", "name": "Anthropic", "takesKey": true,
            "state": state, "from": "key"});
        if let Some(at) = changed {
            p["changedAt"] = json!(at);
        }
        serde_json::from_value(p).unwrap()
    }

    /// A window that was opened later knows only what the host tells.
    #[test]
    fn a_trouble_is_over_with_another_sign_in() {
        let of = |kind| Trouble {
            provider: "anthropic".into(),
            kind,
            at: 100,
        };
        let refused = || of(TroubleKind::Refused("no".into()));
        for (trouble, state, changed, looked, over) in [
            (refused(), "connected", Some(101), 200, true),
            // The one that was refused.
            (refused(), "connected", Some(99), 200, false),
            (refused(), "connected", None, 200, false),
            (refused(), "unreadable", Some(101), 200, false),
            (of(TroubleKind::Expired), "connected", Some(99), 200, false),
            (of(TroubleKind::Expired), "connected", Some(101), 200, true),
            // Such as a key in the environment, which has no time.
            (of(TroubleKind::SignedOut), "connected", None, 200, true),
            (
                of(TroubleKind::SignedOut),
                "connected",
                Some(99),
                100,
                false,
            ),
            (
                of(TroubleKind::SignedOut),
                "notConnected",
                Some(101),
                200,
                false,
            ),
        ] {
            let mut sign_ins = SignIns::default();
            assert!(!sign_ins.have_mended(&trouble));
            sign_ins.take_in(&[provider(state, changed)], looked);
            assert_eq!(
                sign_ins.have_mended(&trouble),
                over,
                "{trouble:?} {state} {changed:?}"
            );
        }
    }

    #[test]
    fn the_button_says_what_it_opens() {
        let trouble = Trouble {
            provider: "x".into(),
            kind: TroubleKind::Refused("no".into()),
            at: 1,
        };
        assert_eq!(SignIns::default().remedy(&trouble), "Connect again");
        for (from, account, key, says) in [
            (None, true, true, "Sign in again"),
            (Some("account"), true, true, "Sign in again"),
            (Some("account"), false, true, "Use an API key"),
            (Some("key"), true, true, "Replace key"),
            (Some("environment"), true, true, "Replace key"),
            (Some("environment"), true, false, "Sign in again"),
            (Some("environment"), false, false, "Show providers"),
        ] {
            let mut p = json!({"id": "x", "name": "X", "takesKey": key,
                "state": "connected"});
            if let Some(from) = from {
                p["from"] = json!(from);
            }
            if account {
                p["accountSignIn"] = json!("Sign in with X");
            }
            let mut sign_ins = SignIns::default();
            sign_ins.take_in(&[serde_json::from_value(p).unwrap()], 2);
            assert_eq!(sign_ins.remedy(&trouble), says, "{from:?} {account} {key}");
        }
    }

    #[test]
    fn the_host_is_asked_once_and_when_the_user_comes_back() {
        let mut chat = Chat::new();
        let mut sign_ins = SignIns::default();
        assert!(!sign_ins.are_wanted(&chat, true));
        chat.needs_model = true;
        assert!(sign_ins.are_wanted(&chat, true) && !sign_ins.are_wanted(&chat, false));
        chat.needs_model = false;
        chat.trouble = Some(Trouble {
            provider: "anthropic".into(),
            kind: TroubleKind::Expired,
            at: 100,
        });
        assert!(sign_ins.are_wanted(&chat, false));
        // Also if there is no answer.
        sign_ins.asking(150);
        assert!(!sign_ins.are_wanted(&chat, false) && sign_ins.are_wanted(&chat, true));
        sign_ins.take_in(&[provider("connected", Some(160))], 170);
        assert!(!sign_ins.are_wanted(&chat, true));
    }

    #[test]
    fn errors_are_readable() {
        assert_eq!(readable("No route; stack=Error: at x"), "No route");
        assert_eq!(readable("529 {broken"), "529 {broken");
        let said = r#"400 {"error":{"message":"Too low"}}"#;
        assert_eq!(readable(said), "Too low");
    }
}
