//! Why a provider did not answer, as far as the user can do something about it.

use serde_json::Value;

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
        {
            TroubleKind::SignedOut
        } else if error.starts_with("OAuth refresh failed") {
            // Without a network, it may still be good.
            if status(error).is_none_or(|s| !(400..=403).contains(&s)) {
                return None;
            }
            TroubleKind::Expired
        } else if status(error) == Some(401) || is_about_the_key(error) {
            TroubleKind::Refused(readable(error))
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

    /// `connected` is when the user last connected this provider.
    pub fn is_mended(&self, connected: Option<u64>) -> bool {
        connected.is_some_and(|at| at > self.at)
    }

    /// What the button says that puts it right.
    pub fn remedy(&self) -> &'static str {
        match self.kind {
            TroubleKind::Refused(_) => "Replace key",
            _ => "Sign in again",
        }
    }
}

/// Gemini calls a wrong key a bad request.
fn is_about_the_key(error: &str) -> bool {
    let error = error.to_lowercase();
    ["api key not valid", "invalid api key", "incorrect api key"]
        .iter()
        .any(|says| error.contains(says))
}

/// The first number in an error that can be an HTTP status of a refusal.
fn status(error: &str) -> Option<u16> {
    let mut words = error.split(|c: char| !c.is_ascii_alphanumeric());
    words.find_map(|w| w.parse().ok().filter(|s| (400..600).contains(s)))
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
            (
                r#"403 {"error":{"message":"This organization has been disabled."}}"#,
                None,
            ),
            (
                r#"400 {"error":{"message":"Your credit balance is too low"}}"#,
                None,
            ),
            ("429 slow down", None),
        ] {
            assert_eq!(trouble(error), kind, "{error}");
        }
        let fine = json!({"provider": "anthropic", "stopReason": "aborted",
            "errorMessage": "401"});
        assert_eq!(Trouble::new(&fine), None);
    }

    #[test]
    fn errors_are_readable() {
        assert_eq!(readable("No route; stack=Error: at x"), "No route");
        assert_eq!(readable("529 {broken"), "529 {broken");
        let said = r#"400 {"error":{"message":"Too low"}}"#;
        assert_eq!(readable(said), "Too low");
    }
}
