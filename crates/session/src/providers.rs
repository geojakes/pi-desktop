//! The model providers that Pi can use, and connecting them.

use pi_session_protocol::{
    Provider, ProviderAsk, ProviderAskKind, ProviderFrom, ProviderState, ProvidersClientMessage,
    ProvidersHostMessage, SessionInfo, Status,
};
use serde_json::json;

use crate::live::Live;
use crate::trouble::{Trouble, now_ms};

/// Shown first, in this order.
const FIRST: &[&str] = &[
    "anthropic",
    "openai",
    "openai-codex",
    "github-copilot",
    "google",
    "openrouter",
];

pub type ProvidersClient = Live<ProvidersClientMessage>;
pub type ProvidersUpdate = Result<ProvidersHostMessage, String>;

/// What the user is told about a provider after they did something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub text: String,
    pub is_problem: bool,
}

/// What is being done, for one provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The user has to say that they mean it.
    Confirm(Intent),
    /// Waits for the host.
    Busy(String),
    /// The user has to answer.
    Ask(ProviderAsk),
}

/// Where the user goes on with a sign-in, outside of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// What to do there.
    pub message: String,
    pub url: String,
    /// What to enter there.
    pub code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// With an API key.
    Connect,
    /// With an account.
    SignIn,
    Disconnect,
}

/// Why the window looks at the providers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Purpose {
    /// To find out whether Pi has a model. Nothing is shown, unless there is
    /// none.
    Check,
    /// To find out what a chat should say. Nothing is shown.
    Look,
    /// There is no model yet, so only a few providers are shown.
    Start,
    /// This needs a new sign-in.
    Mend(Trouble),
    #[default]
    Browse,
}

/// What an update leads to.
#[derive(Debug, Default)]
#[must_use]
pub struct Effect {
    pub send: Option<ProvidersClientMessage>,
    /// This provider is connected now.
    pub connected: Option<String>,
    /// The host told that Pi has a sign-in that it can use.
    pub has_model: bool,
    /// The user wanted a model, and this found one that was not connected here.
    pub found_model: bool,
    /// Show this page in the browser.
    pub open: Option<String>,
    /// The purpose is fulfilled.
    pub done: bool,
}

/// What the window shows of the providers.
#[derive(Debug, Default)]
pub struct Providers {
    pub purpose: Purpose,
    /// `None` until the host has told.
    pub list: Option<Vec<Provider>>,
    /// The provider that something is being done with.
    pub step: Option<(String, Step)>,
    /// Goes with the step, also while something is asked.
    pub page: Option<Page>,
    /// The latest result, for the provider it is about.
    pub note: Option<(String, Note)>,
    /// Why there is no connection, or no list.
    pub problem: Option<String>,
}

impl Providers {
    pub fn new(purpose: Purpose) -> Self {
        Self {
            purpose,
            ..Self::default()
        }
    }

    pub fn is_shown(&self) -> bool {
        !matches!(self.purpose, Purpose::Check | Purpose::Look)
    }

    pub fn get(&self, id: &str) -> Option<&Provider> {
        self.list.iter().flatten().find(|p| p.id == id)
    }

    /// Whether Pi has a sign-in that it can use.
    pub fn any_connected(&self) -> bool {
        let mut all = self.list.iter().flatten();
        all.any(|p| p.state == ProviderState::Connected)
    }

    /// For whoever has none yet.
    pub fn to_start(&self) -> Vec<&Provider> {
        let few = ["anthropic", "openai", "github-copilot"];
        few.iter().filter_map(|id| self.get(id)).collect()
    }

    /// Those that most people look for, and those that are connected; then
    /// the others.
    pub fn sorted(&self) -> (Vec<&Provider>, Vec<&Provider>) {
        let place = |p: &Provider| FIRST.iter().position(|id| *id == p.id);
        let all = self.list.iter().flatten();
        let (mut first, others): (Vec<_>, Vec<_>) =
            all.partition(|p| place(p).is_some() || p.state != ProviderState::NotConnected);
        first.sort_by_key(|p| place(p).unwrap_or(FIRST.len()));
        (first, others)
    }

    pub fn apply(&mut self, update: ProvidersUpdate) -> Effect {
        let mut effect = Effect::default();
        let is_list = matches!(update, Ok(ProvidersHostMessage::ListMessage(_)));
        let is_first = is_list && self.list.is_none();
        if let Ok(ProvidersHostMessage::ConnectedMessage(m)) = &update {
            effect.connected = Some(m.connected.provider.clone());
        }
        let before = self.page.clone();
        self.take_in(update);
        if self.step.is_none() {
            self.page = None;
        }
        // Somebody has to see a code before the page.
        if let Some(Page {
            url, code: None, ..
        }) = &self.page
            && before.is_none_or(|before| before.url != *url)
        {
            effect.open = Some(url.clone());
        }
        let has_model = self.any_connected();
        effect.has_model = is_list && has_model;
        match self.purpose.clone() {
            Purpose::Check if is_list && !has_model => self.purpose = Purpose::Start,
            // If there was no answer, the first message will say why.
            Purpose::Check | Purpose::Look => effect.done = true,
            // The user signed in with Pi in the terminal.
            Purpose::Start if is_list && has_model && self.step.is_none() => {
                effect.found_model = true;
                effect.done = true;
            }
            Purpose::Mend(trouble) if is_first => {
                let id = &trouble.provider;
                let is_mended = |p| trouble.is_mended(p, now_ms());
                if self.get(id).is_some_and(is_mended) {
                    effect.done = true;
                } else {
                    let way = self.get(id).and_then(way_to_mend);
                    effect.send = way.and_then(|intent| self.want(id, intent));
                }
            }
            _ => {}
        }
        // A key that was saved with a problem is something to read first.
        let is_fine = matches!(&self.note, Some((_, note)) if !note.is_problem);
        if effect.connected.is_some() && is_fine && self.purpose != Purpose::Browse {
            effect.done = true;
        }
        effect
    }

    fn take_in(&mut self, update: ProvidersUpdate) {
        let message = match update {
            Ok(message) => message,
            Err(why) => {
                self.step = None;
                self.problem.get_or_insert(why);
                return;
            }
        };
        let good = |text: String| Note {
            text,
            is_problem: false,
        };
        let (id, note) = match message {
            ProvidersHostMessage::ListMessage(m) => {
                self.list = Some(m.providers);
                self.problem = None;
                return;
            }
            ProvidersHostMessage::AskMessage(m) => {
                if let Some((_, step)) = &mut self.step {
                    *step = Step::Ask(m.ask);
                }
                return;
            }
            ProvidersHostMessage::ProgressMessage(m) => {
                if let Some((_, step)) = &mut self.step {
                    let message = m.progress.message;
                    *step = Step::Busy(message.clone());
                    let code = m.progress.code;
                    // Only what a browser shows, whoever sent it.
                    let url = m
                        .progress
                        .url
                        .filter(|url| url.starts_with("https://") || url.starts_with("http://"));
                    self.page = url.map(|url| Page { message, url, code });
                }
                return;
            }
            ProvidersHostMessage::ConnectedMessage(m) => {
                let name = self.name(&m.connected.provider);
                let mut note = match (m.connected.no_credit, m.connected.not_checked) {
                    (Some(why), _) => Note {
                        text: format!(
                            "The key is saved, but {name} says that the account can't pay: {why}"
                        ),
                        is_problem: true,
                    },
                    (_, Some(why)) => Note {
                        text: format!("The key is saved, but could not be checked: {why}"),
                        is_problem: true,
                    },
                    _ => good(format!("{name} is connected.")),
                };
                if let Some(item) = m.connected.key_left {
                    note.text = format!("{}\n{}", note.text, left_behind(&name, &item));
                    note.is_problem = true;
                }
                (m.connected.provider, Some(note))
            }
            ProvidersHostMessage::DisconnectedMessage(m) => {
                let id = m.disconnected.provider;
                let name = self.name(&id);
                let left = self
                    .get(&id)
                    .filter(|p| p.state != ProviderState::NotConnected);
                let text = match left.map(|p| (p.from, &p.variable)) {
                    None => format!("Signed out of {name}."),
                    Some((Some(ProviderFrom::Environment), Some(variable))) => format!(
                        "The saved sign-in is removed, but Pi still gets a key from {variable} \
                         in your environment."
                    ),
                    Some(_) => "The saved sign-in is removed, but Pi still gets a key from its \
                                own settings."
                        .into(),
                };
                let note = match m.disconnected.key_left {
                    None => good(text),
                    Some(item) => Note {
                        text: format!("{text}\n{}", left_behind(&name, &item)),
                        is_problem: true,
                    },
                };
                (id, Some(note))
            }
            ProvidersHostMessage::CancelledMessage(m) => (m.cancelled.provider, None),
            ProvidersHostMessage::FailedMessage(m) => {
                let Some(id) = m.failed.provider else {
                    self.problem = Some(m.failed.message);
                    self.step = None;
                    return;
                };
                let note = Note {
                    text: m.failed.message,
                    is_problem: true,
                };
                (id, Some(note))
            }
        };
        self.step = None;
        self.note = note.map(|note| (id, note));
    }

    fn name(&self, id: &str) -> String {
        self.get(id)
            .map_or_else(|| id.to_owned(), |p| p.name.clone())
    }

    /// The user wants this. Returns what to send, unless they have to be
    /// asked first.
    pub fn want(&mut self, id: &str, intent: Intent) -> Option<ProvidersClientMessage> {
        if self.step.is_some() {
            return None;
        }
        self.note = None;
        let saved = self.get(id).is_some_and(has_saved);
        if saved || intent == Intent::Disconnect || intent == Intent::SignIn && id == AI_ULTRA {
            self.step = Some((id.to_owned(), Step::Confirm(intent)));
            return None;
        }
        Some(self.begin(id.to_owned(), intent))
    }

    /// The user means it.
    pub fn confirm(&mut self) -> Option<ProvidersClientMessage> {
        match self.step.take() {
            Some((id, Step::Confirm(intent))) => Some(self.begin(id, intent)),
            other => {
                self.step = other;
                None
            }
        }
    }

    fn begin(&mut self, id: String, intent: Intent) -> ProvidersClientMessage {
        let (message, doing) = match intent {
            Intent::Connect => (json!({"connect": {"provider": id}}), "One moment…"),
            Intent::SignIn => (
                json!({"connect": {"provider": id, "with": "account"}}),
                "One moment…",
            ),
            Intent::Disconnect => (json!({"disconnect": {"provider": id}}), "Signing out…"),
        };
        self.step = Some((id, Step::Busy(doing.into())));
        serde_json::from_value(message).expect("the schema has it")
    }

    /// The user's answer, if something is asked.
    pub fn answer(&mut self, value: &str) -> Option<ProvidersClientMessage> {
        let (_, step) = self.step.as_mut()?;
        let Step::Ask(ask) = step else {
            return None;
        };
        let needs_text = ask.kind != ProviderAskKind::Text;
        if needs_text && value.is_empty() {
            return None;
        }
        let message = json!({"answer": {"id": ask.id, "value": value}});
        let doing = match ask.kind {
            ProviderAskKind::Secret => "Checking the key…",
            _ => "One moment…",
        };
        *step = Step::Busy(doing.into());
        self.page = None;
        serde_json::from_value(message).ok()
    }

    /// The user has changed their mind. The host answers, unless it knows of
    /// nothing yet.
    pub fn cancel(&mut self) -> Option<ProvidersClientMessage> {
        match &self.step {
            None => None,
            Some((_, Step::Confirm(_))) => {
                self.step = None;
                None
            }
            Some(_) => serde_json::from_value(json!({"cancel": {}})).ok(),
        }
    }
}

/// What can be done with a provider, for its buttons. `needs_attention` is
/// whether [`attention`] says something.
pub fn actions(provider: &Provider, needs_attention: bool) -> Vec<(String, Intent)> {
    let saved = has_saved(provider);
    let is_from_outside = !saved && provider.state != ProviderState::NotConnected;
    if is_from_outside && !needs_attention {
        // Not saved by Pi, so it is not for the app to change.
        return Vec::new();
    }
    let from = provider.from.filter(|_| saved);
    let mut actions = Vec::new();
    if let Some(label) = &provider.account_sign_in {
        let label = match from {
            Some(ProviderFrom::Account) => "Sign in again".into(),
            _ => label.clone(),
        };
        actions.push((label, Intent::SignIn));
    }
    if provider.takes_key {
        let label = match from {
            Some(ProviderFrom::Key) => "Replace key",
            // Pi prefers a saved one.
            None if is_from_outside => "Replace key",
            None if provider.account_sign_in.is_none() => "Connect",
            _ => "Use an API key",
        };
        actions.push((label.into(), Intent::Connect));
    }
    if saved {
        actions.push(("Sign out".into(), Intent::Disconnect));
    }
    actions
}

/// The same way as before, or the other one if the app does not have that.
/// `None` if the user has to choose, or has to do it with Pi.
pub(crate) fn way_to_mend(provider: &Provider) -> Option<Intent> {
    let account = provider.account_sign_in.as_ref().map(|_| Intent::SignIn);
    let key = provider.takes_key.then_some(Intent::Connect);
    match provider.from {
        Some(ProviderFrom::Account) => account.or(key),
        // Pi prefers what is saved to its settings and the environment.
        Some(_) => key.or(account),
        None if account.is_some() && key.is_some() => None,
        None => account.or(key),
    }
}

const AI_ULTRA: &str = "google-ai-ultra";

/// `item` is the account name of a Keychain item.
fn left_behind(name: &str, item: &str) -> String {
    format!(
        "The old key is still in your Keychain: it could not be deleted. Pi Desktop tries again \
         when you open this screen. You can also delete it in Keychain Access: “Pi Desktop: \
         {name}”, account “{item}”."
    )
}

/// Whether there is a sign-in that can be replaced or removed.
pub fn has_saved(provider: &Provider) -> bool {
    matches!(
        provider.from,
        Some(ProviderFrom::Key | ProviderFrom::Account)
    )
}

/// The state of a provider in a few words.
pub fn describe(provider: &Provider) -> String {
    match (provider.state, provider.from, &provider.variable) {
        (ProviderState::NotConnected, ..) => "Not connected".into(),
        (ProviderState::Unreadable, ..) => {
            "The stored key could not be read. If your Keychain is locked, unlock it.".into()
        }
        (_, Some(ProviderFrom::Key), _) => "Connected with an API key".into(),
        (_, Some(ProviderFrom::Account), _) => "Signed in with an account".into(),
        (_, Some(ProviderFrom::Environment), Some(variable)) => {
            format!("Connected from your environment ({variable}), outside of Pi Desktop")
        }
        (_, Some(ProviderFrom::Environment), None) => {
            "Connected from your environment, outside of Pi Desktop".into()
        }
        _ => "Connected from Pi's own settings, outside of Pi Desktop".into(),
    }
}

/// Why Pi can't use a sign-in that is there. `trouble` is that of the chat in
/// this window, if it has any.
pub fn attention(provider: &Provider, trouble: Option<&Trouble>) -> Option<String> {
    let trouble = trouble.filter(|t| t.provider == provider.id)?;
    let is_there = provider.state == ProviderState::Connected;
    if !is_there || trouble.is_mended(provider, now_ms()) {
        return None;
    }
    // Where to put it right, if not here.
    let source = match (provider.from, &provider.variable) {
        _ if has_saved(provider) => String::new(),
        (Some(ProviderFrom::Environment), Some(variable)) => {
            format!("The sign-in is from your environment ({variable}). ")
        }
        (Some(ProviderFrom::Environment), None) => "The sign-in is from your environment. ".into(),
        _ => "The sign-in is from Pi's own settings. ".into(),
    };
    Some(format!("Needs attention. {source}{}", trouble.text()))
}

/// The name of this computer in a sentence.
pub const THIS_COMPUTER: &str = if cfg!(target_os = "macos") {
    "this Mac"
} else {
    "this computer"
};

/// What the user has to agree to.
#[derive(Debug, PartialEq, Eq)]
pub struct Confirmation {
    pub question: String,
    /// One paragraph each.
    pub why: Vec<String>,
    pub yes: &'static str,
}

/// `sessions` is the sidebar's list: those at work can lose their model.
pub fn confirmation(provider: &Provider, intent: Intent, sessions: &[SessionInfo]) -> Confirmation {
    let name = &provider.name;
    if intent != Intent::Disconnect {
        let mut why = Vec::new();
        if has_saved(provider) {
            why.push(format!(
                "The new one also replaces the sign-in that Pi in the terminal uses on \
                 {THIS_COMPUTER}."
            ));
        }
        if provider.from == Some(ProviderFrom::Account) && provider.account_sign_in.is_none() {
            why.push(format!(
                "Pi Desktop can't sign you in to {name} with an account. To keep using yours, \
                 cancel, and sign in again with Pi in the terminal."
            ));
        }
        if intent == Intent::SignIn && provider.id == AI_ULTRA {
            why.push(
                "With this plan, Google may log your prompts and the replies, and people may \
                 read them. The sign-in ends after 7 days."
                    .into(),
            );
        }
        let (question, yes) = if has_saved(provider) {
            (format!("Replace the sign-in for {name}?"), "Replace")
        } else {
            (format!("Sign in to {name}?"), "Go on")
        };
        return Confirmation { question, why, yes };
    }
    let mut why = vec![format!(
        "This also signs out Pi in the terminal on {THIS_COMPUTER}."
    )];
    why.push(if provider.from == Some(ProviderFrom::Key) {
        format!("The key itself stays valid. You can delete it on the website of {name}.")
    } else {
        format!("{name} is not told. You can end the access in your account there.")
    });
    let working = sessions
        .iter()
        .filter(|s| s.status == Status::Working && s.provider.as_ref() == Some(&provider.id));
    why.extend(working.map(|s| {
        let title = s.title.as_deref().unwrap_or("New session");
        format!("“{title}” is working and uses {name}. It will stop at its next step.")
    }));
    Confirmation {
        question: format!("Sign out of {name}?"),
        why,
        yes: "Sign out",
    }
}

/// What the user should know before they give a key.
pub fn about_key(provider: &Provider) -> Vec<String> {
    let name = &provider.name;
    let mut about = Vec::new();
    if provider.id == "anthropic" {
        about.push(
            "This needs an API key, which Anthropic bills by use. Anthropic does not allow other \
             apps to sign in with a Claude plan."
                .to_owned(),
        );
    }
    if provider.from == Some(ProviderFrom::Environment) {
        about.push("Pi then uses this key, not the one from your environment.".into());
    }
    about.push(format!(
        "To check the key, Pi asks a model of {name} to say hi. That is one small paid request."
    ));
    about.push(if cfg!(target_os = "macos") {
        "The key is kept in this Mac's Keychain. Pi in the terminal uses it too.".into()
    } else {
        "The key is kept in Pi's own file, which only you can read. Pi in the terminal uses it too."
            .to_owned()
    });
    about
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trouble::TroubleKind;

    fn provider(id: &str, state: &str, from: Option<&str>) -> Provider {
        let mut p = json!({"id": id, "name": id.to_uppercase(), "takesKey": true, "state": state});
        if let Some(from) = from {
            p["from"] = json!(from);
        }
        serde_json::from_value(p).unwrap()
    }

    fn mend() -> Purpose {
        Purpose::Mend(Trouble {
            provider: "openai".into(),
            kind: TroubleKind::Refused("no".into()),
            at: 100,
        })
    }

    fn account(id: &str, state: &str, from: Option<&str>) -> Provider {
        let mut p = provider(id, state, from);
        p.account_sign_in = Some("Sign in with X".into());
        p
    }

    fn told(providers: &mut Providers, message: serde_json::Value) {
        let _ = effect(providers, message);
    }

    fn effect(providers: &mut Providers, message: serde_json::Value) -> Effect {
        providers.apply(Ok(serde_json::from_value(message).unwrap()))
    }

    fn with(list: &[Provider]) -> Providers {
        let mut providers = Providers::default();
        told(&mut providers, json!({ "providers": list }));
        providers
    }

    #[test]
    fn the_known_and_the_connected_come_first() {
        let off = "notConnected";
        let providers = with(&[
            provider("zai", off, None),
            provider("openai", off, None),
            provider("groq", "connected", Some("environment")),
            provider("anthropic", off, None),
        ]);
        let (first, others) = providers.sorted();
        let ids = |l: Vec<&Provider>| l.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(first), ["anthropic", "openai", "groq"]);
        assert_eq!(ids(others), ["zai"]);
    }

    #[test]
    fn only_a_saved_sign_in_is_asked_about() {
        let mut p = with(&[
            provider("openai", "notConnected", None),
            provider("anthropic", "connected", Some("key")),
        ]);
        assert!(p.want("openai", Intent::Connect).is_some());
        // One at a time.
        assert!(p.want("anthropic", Intent::Disconnect).is_none());
        told(&mut p, json!({"cancelled": {"provider": "openai"}}));
        assert!(p.step.is_none() && p.note.is_none());

        assert!(p.want("anthropic", Intent::Disconnect).is_none());
        assert!(matches!(
            p.step,
            Some((_, Step::Confirm(Intent::Disconnect)))
        ));
        // Nothing was begun, so the host is not told.
        assert!(p.cancel().is_none() && p.step.is_none());
        assert!(p.confirm().is_none());

        p.want("anthropic", Intent::Connect);
        let sent = serde_json::to_value(p.confirm().unwrap()).unwrap();
        let connect = json!({"connect": {"provider": "anthropic", "with": "key"}});
        assert_eq!(sent, connect);
    }

    #[test]
    fn a_key_goes_only_where_it_is_asked_for() {
        let mut p = with(&[provider("openai", "notConnected", None)]);
        assert!(p.answer("k").is_none());
        p.want("openai", Intent::Connect);
        assert!(p.answer("k").is_none());
        told(&mut p, json!({"ask": {"id": "q1", "message": "Key?"}}));
        assert!(p.answer("").is_none());
        let sent = serde_json::to_value(p.answer("k").unwrap()).unwrap();
        assert_eq!(sent, json!({"answer": {"id": "q1", "value": "k"}}));
        assert!(!format!("{p:?}").contains("\"k\""));
        assert!(p.answer("k").is_none(), "it was given");
        assert!(p.cancel().is_some());
    }

    #[test]
    fn a_lost_connection_ends_the_step_and_keeps_the_first_reason() {
        let mut p = with(&[provider("openai", "notConnected", None)]);
        p.want("openai", Intent::Connect);
        told(&mut p, json!({"failed": {"message": "Pi stopped."}}));
        let _ = p.apply(Err("closed".into()));
        assert!(p.step.is_none());
        assert_eq!(p.problem.as_deref(), Some("Pi stopped."));
    }

    #[test]
    fn the_screen_opens_by_itself_only_without_a_model() {
        let none = || json!({"providers": [provider("openai", "notConnected", None)]});
        let one = |from| json!({"providers": [provider("openai", "connected", Some(from))]});
        for from in ["environment", "account", "settings"] {
            let mut p = Providers::new(Purpose::Check);
            assert!(effect(&mut p, one(from)).done && !p.is_shown());
        }
        let mut p = Providers::new(Purpose::Check);
        assert!(p.apply(Err("no host".into())).done && !p.is_shown());

        let mut p = Providers::new(Purpose::Check);
        assert!(!effect(&mut p, none()).done && p.is_shown());
        assert_eq!(p.to_start().len(), 1);
        // The terminal can sign in too.
        let end = effect(&mut p, one("account"));
        assert!(end.done && end.found_model);

        let mut p = Providers::new(Purpose::Look);
        assert!(effect(&mut p, none()).done && !p.is_shown());
        let end = effect(&mut Providers::new(Purpose::Look), one("key"));
        assert!(end.done && end.has_model && !end.found_model);
    }

    #[test]
    fn a_fulfilled_purpose_ends_the_screen_unless_there_is_a_problem() {
        let connect = |purpose: Purpose, result: serde_json::Value| {
            let mut p = Providers::new(purpose);
            told(
                &mut p,
                json!({"providers": [provider("openai", "notConnected", None)]}),
            );
            if p.step.is_none() {
                p.want("openai", Intent::Connect);
            }
            // The host tells the list first.
            let list = json!({"providers": [provider("openai", "connected", Some("key"))]});
            assert!(!effect(&mut p, list).done);
            let end = effect(&mut p, json!({ "connected": result }));
            assert_eq!(end.connected.as_deref(), Some("openai"));
            end.done
        };
        let fine = || json!({"provider": "openai"});
        let poor = json!({"provider": "openai", "noCredit": "No money."});
        assert!(connect(Purpose::Start, fine()));
        assert!(connect(mend(), fine()));
        assert!(!connect(Purpose::Start, poor));
        assert!(!connect(Purpose::Browse, fine()));
    }

    #[test]
    fn a_page_is_opened_once_and_stays_with_the_question() {
        let mut p = with(&[account("openai", "notConnected", None)]);
        let sent = p.want("openai", Intent::SignIn).unwrap();
        assert_eq!(
            serde_json::to_value(sent).unwrap(),
            json!({"connect": {"provider": "openai", "with": "account"}})
        );
        let page = json!({"progress": {"message": "Go on.", "url": "https://a/b"}});
        let opened = effect(&mut p, page.clone()).open;
        assert_eq!(opened.as_deref(), Some("https://a/b"));
        assert_eq!(effect(&mut p, page).open, None);
        let ask = json!({"ask": {"id": "q", "message": "Or paste", "kind": "code"}});
        assert_eq!(effect(&mut p, ask).open, None);
        assert!(p.page.is_some() && matches!(p.step, Some((_, Step::Ask(_)))));
        // The browser came back by itself.
        told(&mut p, json!({"progress": {"message": "One moment"}}));
        assert!(p.page.is_none() && p.answer("x").is_none());

        let code = json!({"progress": {"message": "Enter", "url": "https://a", "code": "AB-1"}});
        assert_eq!(effect(&mut p, code).open, None, "the code is read first");
        assert_eq!(p.page.as_ref().unwrap().code.as_deref(), Some("AB-1"));
        for url in ["file:///etc/passwd", "vscode://x"] {
            let odd = json!({"progress": {"message": "Go on.", "url": url}});
            assert_eq!(effect(&mut p, odd).open, None);
            assert_eq!(p.page, None);
        }
    }

    #[test]
    fn a_refused_key_needs_attention_until_there_is_a_new_one() {
        let Purpose::Mend(refused) = mend() else {
            unreachable!()
        };
        let mut key = provider("openai", "connected", Some("key"));
        key.changed_at = Some(99);
        let said = attention(&key, Some(&refused)).unwrap();
        assert!(said.starts_with("Needs attention. ") && said.ends_with(": no"));
        assert_eq!(attention(&key, None), None);
        let other = provider("groq", "connected", Some("key"));
        assert_eq!(attention(&other, Some(&refused)), None);
        let gone = provider("openai", "notConnected", None);
        assert_eq!(attention(&gone, Some(&refused)), None);
        key.changed_at = Some(101);
        assert_eq!(attention(&key, Some(&refused)), None);

        // It is not the app's, but a saved one goes before it.
        let mut outside = provider("openai", "connected", Some("environment"));
        outside.variable = Some("OPENAI_API_KEY".into());
        let said = attention(&outside, Some(&refused)).unwrap();
        assert!(
            said.contains("from your environment (OPENAI_API_KEY). ") && said.ends_with(": no")
        );
        assert_eq!(
            actions(&outside, true),
            [("Replace key".into(), Intent::Connect)]
        );
        assert_eq!(way_to_mend(&outside), Some(Intent::Connect));
        assert!(actions(&outside, false).is_empty());
    }

    #[test]
    fn the_buttons_fit_the_sign_in() {
        let labels = |p: &Provider| -> Vec<String> {
            let actions = actions(p, false).into_iter();
            actions.map(|(label, _)| label).collect()
        };
        let off = "notConnected";
        assert_eq!(labels(&provider("groq", off, None)), ["Connect"]);
        let both = |state, from| labels(&account("openai", state, from));
        assert_eq!(both(off, None), ["Sign in with X", "Use an API key"]);
        assert_eq!(
            both("connected", Some("account")),
            ["Sign in again", "Use an API key", "Sign out"]
        );
        assert_eq!(
            both("unreadable", Some("key")),
            ["Sign in with X", "Replace key", "Sign out"]
        );
        assert!(both("connected", Some("environment")).is_empty());

        let mend = |p: &Provider| way_to_mend(p);
        assert_eq!(mend(&account("openai", off, None)), None, "there are two");
        assert_eq!(mend(&provider("groq", off, None)), Some(Intent::Connect));
        let from = |from| account("openai", "connected", Some(from));
        assert_eq!(mend(&from("account")), Some(Intent::SignIn));
        assert_eq!(mend(&from("key")), Some(Intent::Connect));
        // A saved one goes before it.
        assert_eq!(mend(&from("environment")), Some(Intent::Connect));
        // Its account is from Pi in the terminal.
        let anthropic = provider("anthropic", "connected", Some("account"));
        assert_eq!(mend(&anthropic), Some(Intent::Connect));
        let said = |p| confirmation(p, Intent::Connect, &[]).why.concat();
        assert!(said(&anthropic).contains("with Pi in the terminal"));
        assert!(!said(&from("account")).contains("with Pi in the terminal"));
        let mut only_account = from("environment");
        only_account.takes_key = false;
        assert_eq!(mend(&only_account), Some(Intent::SignIn));
        only_account.account_sign_in = None;
        assert_eq!(mend(&only_account), None);
    }

    #[test]
    fn what_google_does_with_prompts_is_said_before() {
        let ultra = account(AI_ULTRA, "notConnected", None);
        let mut p = with(std::slice::from_ref(&ultra));
        assert!(p.want(AI_ULTRA, Intent::SignIn).is_none());
        assert!(matches!(p.step, Some((_, Step::Confirm(Intent::SignIn)))));
        let text = confirmation(&ultra, Intent::SignIn, &[]);
        assert!(text.why.concat().contains("7 days"));
        assert!(p.confirm().is_some());
    }

    #[test]
    fn mending_begins_at_once() {
        let mut p = Providers::new(mend());
        let list = |state, from| json!({"providers": [provider("openai", state, from)]});
        let first = effect(&mut p, list("notConnected", None));
        assert!(first.send.is_some());
        // Once, also after the user changed their mind.
        told(&mut p, json!({"cancelled": {"provider": "openai"}}));
        assert!(effect(&mut p, list("notConnected", None)).send.is_none());
        // A sign-in that is there is replaced only after a question.
        let mut p = Providers::new(mend());
        assert!(
            effect(&mut p, list("connected", Some("key")))
                .send
                .is_none()
        );
        assert!(matches!(p.step, Some((_, Step::Confirm(Intent::Connect)))));
        // Unless it is a new one, from the terminal for example.
        let mut p = Providers::new(mend());
        let mut new = provider("openai", "connected", Some("key"));
        new.changed_at = Some(101);
        let end = effect(&mut p, json!({ "providers": [new] }));
        assert!(end.done && end.send.is_none() && p.step.is_none());
    }

    #[test]
    fn signing_out_names_the_sessions_that_will_stop() {
        let session = |title: &str, status: &str, provider: &str| -> SessionInfo {
            serde_json::from_value(json!({"id": title, "workspace": {"folder": "/a"},
                "createdAt": 0, "updatedAt": 0, "needsInput": false, "title": title,
                "status": status, "provider": provider}))
            .unwrap()
        };
        let sessions = [
            session("Fix login bug", "working", "openai"),
            session("Resting", "idle", "openai"),
            session("Elsewhere", "working", "google"),
        ];
        let openai = provider("openai", "connected", Some("key"));
        let text = confirmation(&openai, Intent::Disconnect, &sessions)
            .why
            .join("\n");
        assert!(text.contains("“Fix login bug” is working and uses OPENAI."));
        assert!(!text.contains("Resting") && !text.contains("Elsewhere"));
        let text = confirmation(&openai, Intent::Disconnect, &[])
            .why
            .join("\n");
        assert!(text.contains("also signs out Pi in the terminal") && !text.contains("working"));
    }
}
