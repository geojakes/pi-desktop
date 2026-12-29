//! What a window shows of the MCP servers that the user's Pi has.

use std::collections::HashMap;

use pi_session_protocol::{
    McpClientMessage, McpHostMessage, McpServer, McpServerState, NewMcpServer, SessionInfo, Status,
};
use serde_json::json;

use crate::live::Live;
use crate::providers::{Confirmation, Note, THIS_COMPUTER};

pub type McpClient = Live<McpClientMessage>;
pub type McpUpdate = Result<McpHostMessage, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpIntent {
    Add(Box<NewMcpServer>),
    Remove,
    Turn(bool),
    SignIn,
    SignOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpStep {
    /// The user has to say yes first.
    Confirm(McpIntent),
    /// Waits for the host.
    Busy(McpIntent),
    /// The user signs in on this page.
    Browser(String),
}

#[derive(Debug, Default)]
pub struct McpServers {
    /// `None` until the host has told.
    pub list: Option<Vec<McpServer>>,
    /// What Pi cannot use in its settings.
    pub problems: Vec<String>,
    /// The server that something is being done with.
    pub step: Option<(String, McpStep)>,
    /// The latest result, for the server that it is about.
    pub note: Option<(String, Note)>,
    /// Why there is no connection, or no list.
    pub problem: Option<String>,
    doing: Option<McpIntent>,
}

impl McpServers {
    /// The first message, and the one to look again. With the folder of the
    /// session that the window shows.
    pub fn look(folder: Option<&str>) -> McpClientMessage {
        let list = folder.map_or(json!({}), |f| json!({ "folder": f }));
        message(json!({ "list": list }))
    }

    pub fn apply(&mut self, update: McpUpdate) {
        let (name, text, is_problem) = match update {
            Err(why) => {
                self.step = None;
                self.problem = Some(why);
                return;
            }
            Ok(McpHostMessage::ServersMessage(m)) => {
                self.list = Some(m.servers);
                self.problems = m.problems;
                self.problem = None;
                return;
            }
            Ok(McpHostMessage::ProgressMessage(m)) => {
                let url = m.progress.url;
                let is_page = url.starts_with("https://") || url.starts_with("http://");
                if let Some((_, step)) = self.step.as_mut().filter(|_| is_page) {
                    *step = McpStep::Browser(url);
                }
                return;
            }
            Ok(McpHostMessage::CancelledMessage(_)) => {
                self.step = None;
                return;
            }
            Ok(McpHostMessage::FailedMessage(m)) => match m.failed.name {
                Some(name) => (name, m.failed.message, true),
                None => {
                    self.problem = Some(m.failed.message);
                    return;
                }
            },
            Ok(McpHostMessage::DoneMessage(m)) => {
                let name = m.done.name;
                let text = match &self.doing {
                    Some(McpIntent::Add(_)) => format!("Added {name}."),
                    Some(McpIntent::Remove) => format!("Removed {name}."),
                    Some(McpIntent::Turn(true)) => format!("Turned on {name}."),
                    Some(McpIntent::Turn(false)) => format!("Turned off {name}."),
                    Some(McpIntent::SignIn) => format!("Signed in to {name}."),
                    Some(McpIntent::SignOut) => format!("Signed out of {name}."),
                    None => return,
                };
                (name, text, false)
            }
        };
        self.step = None;
        self.note = Some((name, Note { text, is_problem }));
    }

    /// Returns what to send, unless the user has to say yes first.
    pub fn want(&mut self, name: &str, intent: McpIntent) -> Option<McpClientMessage> {
        if self.step.is_some() {
            return None;
        }
        self.note = None;
        let runs_a_program = matches!(&intent, McpIntent::Add(new) if new.command.is_some());
        if runs_a_program || matches!(intent, McpIntent::Remove | McpIntent::SignOut) {
            self.step = Some((name.to_owned(), McpStep::Confirm(intent)));
            return None;
        }
        Some(self.begin(name.to_owned(), intent))
    }

    /// The user said yes.
    pub fn confirm(&mut self) -> Option<McpClientMessage> {
        match self.step.take() {
            Some((name, McpStep::Confirm(intent))) => Some(self.begin(name, intent)),
            other => {
                self.step = other;
                None
            }
        }
    }

    fn begin(&mut self, name: String, intent: McpIntent) -> McpClientMessage {
        let sent = message(match &intent {
            McpIntent::Add(new) => json!({ "add": new }),
            McpIntent::Remove => json!({"remove": {"name": name}}),
            McpIntent::Turn(on) => json!({"turn": {"name": name, "on": on}}),
            McpIntent::SignIn => json!({"signIn": {"name": name}}),
            McpIntent::SignOut => json!({"signOut": {"name": name}}),
        });
        self.doing = Some(intent.clone());
        self.step = Some((name, McpStep::Busy(intent)));
        sent
    }

    /// Returns what to send, if the host has begun already.
    pub fn cancel(&mut self) -> Option<McpClientMessage> {
        if let Some((_, McpStep::Confirm(_))) = self.step {
            self.step = None;
            return None;
        }
        self.step.is_some().then(|| message(json!({"cancel": {}})))
    }

    /// Goes with the result of a change: a Pi at work keeps the servers that
    /// it has started with.
    pub fn still_without(&self, sessions: &[SessionInfo]) -> Option<String> {
        let changed = matches!(
            self.doing,
            Some(McpIntent::Add(_) | McpIntent::Remove | McpIntent::Turn(_))
        );
        let done = matches!(&self.note, Some((_, note)) if !note.is_problem);
        let working = sessions.iter().filter(|s| s.status == Status::Working);
        let names: Vec<_> = working
            .map(|s| format!("“{}”", s.title.as_deref().unwrap_or("New session")))
            .collect();
        (changed && done && !names.is_empty()).then(|| {
            let who = names.join(", ");
            let verb = if names.len() == 1 { "is" } else { "are" };
            format!("{who} {verb} at work. The change counts there from your next message.")
        })
    }
}

fn message(value: serde_json::Value) -> McpClientMessage {
    serde_json::from_value(value).expect("the schema has it")
}

/// The state of a server, for people to read.
pub fn describe_server(server: &McpServer) -> String {
    let state = match server.state {
        McpServerState::Checking => "Checking…".to_owned(),
        McpServerState::Connected => match server.tools.len() {
            1 => "Connected, 1 tool".into(),
            n => format!("Connected, {n} tools"),
        },
        McpServerState::NeedsSignIn => "Needs you to sign in".into(),
        McpServerState::Failed => "Not connected".into(),
        McpServerState::Off => "Off".into(),
        McpServerState::Unknown => String::new(),
    };
    match (server.from_project, state.is_empty()) {
        (false, _) => state,
        (true, true) => "From this project. Its sessions connect to it.".into(),
        (true, false) => format!("{state}. From this project."),
    }
}

/// What can be done with a server, for its buttons.
pub fn server_actions(server: &McpServer) -> Vec<(&'static str, McpIntent)> {
    if server.from_project {
        return Vec::new();
    }
    let mut actions = Vec::new();
    if server.state == McpServerState::NeedsSignIn {
        actions.push(("Sign in", McpIntent::SignIn));
    }
    if server.signed_in {
        actions.push(("Sign out", McpIntent::SignOut));
    }
    actions.push(match server.state {
        McpServerState::Off => ("Turn on", McpIntent::Turn(true)),
        _ => ("Turn off", McpIntent::Turn(false)),
    });
    actions.push(("Remove", McpIntent::Remove));
    actions
}

/// What the user has to agree to.
pub fn server_confirmation(name: &str, intent: &McpIntent) -> Confirmation {
    let everywhere = format!("Pi in the terminal on {THIS_COMPUTER} uses the same servers.");
    match intent {
        McpIntent::Add(new) => Confirmation {
            question: format!("Run this program on {THIS_COMPUTER}?"),
            why: vec![
                written(new),
                format!(
                    "Pi starts it in every session, also in the terminal. It can do on \
                     {THIS_COMPUTER} what you can do."
                ),
                about_variables(new),
            ],
            yes: "Add and run",
        },
        McpIntent::SignOut => Confirmation {
            question: format!("Sign out of {name}?"),
            why: vec![everywhere],
            yes: "Sign out",
        },
        _ => Confirmation {
            question: format!("Remove {name}?"),
            why: vec![everywhere],
            yes: "Remove",
        },
    }
}

/// What the user typed for a new server.
#[derive(Default)]
pub struct Typed {
    pub name: String,
    /// A URL or a command.
    pub target: String,
    /// For a URL.
    pub token: String,
    /// More headers of a URL, or the variables of a command. The values are
    /// secrets.
    pub more: Vec<(String, String)>,
}

/// Whether this will be an address, not a command. The form shows other
/// fields then.
pub fn is_address(target: &str) -> bool {
    let target = target.trim();
    target.contains("://") && !target.contains(char::is_whitespace)
}

pub fn new_server(typed: &Typed) -> Result<NewMcpServer, String> {
    let (name, target) = (typed.name.trim().to_owned(), typed.target.trim());
    if name.is_empty() {
        return Err("Give the server a name.".into());
    }
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !name.chars().all(allowed) {
        return Err("The name can have only letters, digits, - and _ in it.".into());
    }
    if name.starts_with('-') {
        return Err("The name can't begin with -.".into());
    }
    let mut new = NewMcpServer {
        name,
        url: None,
        token: None,
        headers: HashMap::new(),
        command: None,
        args: Vec::new(),
        env: HashMap::new(),
    };
    let mut more = HashMap::new();
    for (name, value) in &typed.more {
        let (name, value) = (name.trim(), value.trim());
        match (name.is_empty(), value.is_empty()) {
            (true, true) => {}
            (false, false) => drop(more.insert(name.to_owned(), value.to_owned())),
            (true, false) => return Err("A value has no name.".into()),
            (false, true) => return Err(format!("{name} has no value.")),
        }
    }
    if is_address(target) {
        if !target.starts_with("https://") && !target.starts_with("http://") {
            return Err("The address must begin with https:// or http://.".into());
        }
        // As people copy it from the documentation of a server.
        let token = typed.token.trim();
        let token = token.strip_prefix("Bearer ").unwrap_or(token).trim();
        if (!token.is_empty() || !more.is_empty()) && !is_safe(target) {
            return Err("A key is sent only to an address that begins with https://.".into());
        }
        new.url = Some(target.to_owned());
        new.token = (!token.is_empty()).then(|| token.to_owned());
        new.headers = more;
        return Ok(new);
    }
    let mut words = words(target, cfg!(windows))?.into_iter().peekable();
    // As in a shell. The values can be keys.
    while let Some((variable, value)) = words.peek().and_then(|w| w.split_once('='))
        && !variable.contains('/')
    {
        more.insert(variable.to_owned(), value.to_owned());
        words.next();
    }
    let Some(command) = words.next() else {
        return Err("Enter the address of the server, or the command that starts it.".into());
    };
    new.command = Some(command);
    new.args = words.collect();
    new.env = more;
    Ok(new)
}

/// Whether nobody on the way can read what is sent there.
fn is_safe(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return true;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // "localhost:x@example.com" is a user name for another computer.
    let is_port = |rest: &str| {
        let port = rest.strip_prefix(':');
        rest.is_empty() || port.is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()))
    };
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .any(|own| host.strip_prefix(own).is_some_and(is_port))
}

/// Splits a command as a shell does. What only a shell can do is refused,
/// because Pi does not use one. Pi itself puts the home folder in place of a
/// `~` at the start of a word.
///
/// On Windows, a \ is a part of a path and nothing else.
fn words(text: &str, windows: bool) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (_, '\\') if !windows => {
                let next = chars.next().ok_or("The command ends with a \\.")?;
                let word = word.get_or_insert_default();
                if quote.is_some() && !matches!(next, '"' | '\\' | '$' | '`') {
                    word.push('\\');
                }
                word.push(next);
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None | Some('"'), '$')
                if chars
                    .clone()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || "_{(".contains(c)) =>
            {
                return Err(
                    "Pi starts the program without a shell, so nothing takes the place of the $ \
                     part. Write out what it stands for, or put it in single quotes if you mean \
                     it as it is."
                        .into(),
                );
            }
            (None, '*') => {
                return Err(
                    "Pi starts the program without a shell, so * does not find files. Put it in \
                     quotes if you mean it as it is."
                        .into(),
                );
            }
            (None, '|' | ';' | '&' | '<' | '>') | (_, '`') => {
                return Err(format!(
                    "Pi starts one program without a shell, so {c} does not work here. Put it in \
                     quotes if it is a part of an argument."
                ));
            }
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("A quote is not closed.".into());
    }
    words.extend(word);
    Ok(words)
}

fn about_variables(new: &NewMcpServer) -> String {
    let mut names: Vec<_> = new.env.keys().map(String::as_str).collect();
    if names.is_empty() {
        return "The command is saved as plain text. A key belongs in a variable, not in it."
            .into();
    }
    names.sort();
    let names = names.join(", ");
    let place = if cfg!(target_os = "macos") {
        "in your Keychain"
    } else {
        "in Pi's settings, which only you can read"
    };
    format!("It gets {names}, kept {place}. The command itself is saved as plain text.")
}

/// The command, so that every argument can be told from the next.
fn written(new: &NewMcpServer) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_./:=@%+,~".contains(c);
    let word = |w: &String| {
        if !w.is_empty() && w.chars().all(plain) {
            w.clone()
        } else {
            format!("'{}'", w.replace('\'', r#"'"'"'"#))
        }
    };
    let all = new.command.iter().chain(&new.args);
    all.map(word).collect::<Vec<_>>().join(" ")
}

/// What Pi tells the user, in the words of the app. Pi says how to put MCP
/// servers right in the terminal, and names the whole command that could not
/// read a key.
pub(crate) fn pi_notice(text: &str) -> String {
    let servers = text
        .strip_prefix("MCP servers need attention:\n")
        .and_then(|t| t.strip_suffix("\nRun /mcp to fix."));
    let Some(servers) = servers else {
        return text.to_owned();
    };
    let lines = servers.lines().map(|line| match line.split_once(": failed: ") {
        Some((name, why))
            if why.contains("from shell command: ") && why.contains(" find-generic-password ") =>
        {
            format!(
                "{name}: The stored key could not be read. If your Keychain is locked, unlock it."
            )
        }
        _ => line.to_owned(),
    });
    let lines: Vec<_> = lines.collect();
    format!(
        "MCP servers need attention:\n{}\nOpen \"MCP servers\" at the bottom left to put this right.",
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pis_advice_for_the_terminal_is_not_shown() {
        let said = "MCP servers need attention:\n  a: needs sign-in\n  b: failed: No header from \
                    shell command: /usr/bin/security find-generic-password -s 'x' -w\nRun /mcp to fix.";
        let shown = pi_notice(said);
        assert!(shown.contains("\n  a: needs sign-in\n  b: The stored key could not be read."));
        assert!(
            !shown.contains("/mcp") && !shown.contains("security"),
            "{shown}"
        );
        assert_eq!(pi_notice("Run /mcp to fix."), "Run /mcp to fix.");
    }

    fn new_server(name: &str, target: &str) -> Result<NewMcpServer, String> {
        super::new_server(&Typed {
            name: name.into(),
            target: target.into(),
            ..Typed::default()
        })
    }

    fn said(servers: &mut McpServers, message: serde_json::Value) {
        servers.apply(Ok(serde_json::from_value(message).unwrap()));
    }

    fn sent(message: Option<McpClientMessage>) -> serde_json::Value {
        serde_json::to_value(message.unwrap()).unwrap()
    }

    fn server(state: &str) -> McpServer {
        serde_json::from_value(json!({"name": "docs", "target": "x", "state": state})).unwrap()
    }

    #[test]
    fn a_command_is_split_as_in_a_shell_or_refused() {
        let parts = |text: &str| {
            // Nothing here is a variable.
            words(text, false)
        };
        let is = |text: &str, expected: &[&str]| assert_eq!(parts(text).unwrap(), expected);
        is(
            "npx -y  @scope/server .",
            &["npx", "-y", "@scope/server", "."],
        );
        is(
            r#"run "a b" 'c "d" $E' f\ g "" "\n""#,
            &["run", "a b", "c \"d\" $E", "f g", "", "\\n"],
        );
        is("run a='x;y' https://z", &["run", "a=x;y", "https://z"]);
        is(
            r#"run ~/x '*.md' "*" "\$A" '$B' 5$ https://z?a=[1]"#,
            &[
                "run",
                "~/x",
                "*.md",
                "*",
                "$A",
                "$B",
                "5$",
                "https://z?a=[1]",
            ],
        );
        let on_windows = r#"C:\tools\node.exe "C:\My files\x.js" ~\y 'C:\' "C:\""#;
        assert_eq!(
            words(on_windows, true).unwrap(),
            [
                r"C:\tools\node.exe",
                r"C:\My files\x.js",
                r"~\y",
                r"C:\",
                r"C:\"
            ]
        );
        for text in [
            "a | b",
            "a; b",
            "a && b",
            "a > b",
            "a `b`",
            "a \"`b`\"",
            "a $HOME/x",
            "a \"${HOME}\"",
            "a $(b)",
            "a *.md",
            "a 'b",
            "a \\",
        ] {
            assert!(parts(text).is_err(), "{text}");
        }
        for text in ["", "KEY=x"] {
            assert!(new_server("a", text).is_err(), "{text}");
        }
    }

    #[test]
    fn what_is_agreed_to_is_what_is_sent() {
        for text in [
            "npx -y server .",
            r#"run "a b" 'it'"'"'s' "" '$(x)' '*' ünï"#,
        ] {
            let new = new_server("a", text).unwrap();
            let mut servers = McpServers::default();
            assert_eq!(
                servers.want("a", McpIntent::Add(Box::new(new.clone()))),
                None
            );
            let Some((_, McpStep::Confirm(intent))) = &servers.step else {
                panic!("no question");
            };
            let shown = server_confirmation("a", intent).why.swap_remove(0);
            assert_eq!(new_server("a", &shown).unwrap(), new, "{shown}");
            let sent = sent(servers.confirm());
            assert_eq!(sent, json!({ "add": new }));
        }
        let shown = written(&new_server("a", "rm 'a b'").unwrap());
        assert_eq!(shown, "rm 'a b'");
    }

    #[test]
    fn an_address_needs_no_question() {
        let new = new_server(" docs ", " https://example.com/mcp ").unwrap();
        let mut servers = McpServers::default();
        let sent = sent(servers.want("docs", McpIntent::Add(Box::new(new))));
        let expected = json!({"add": {"name": "docs", "url": "https://example.com/mcp"}});
        assert_eq!(sent["add"]["url"], expected["add"]["url"]);
        assert_eq!(sent["add"]["name"], expected["add"]["name"]);
        assert!(new_server("docs", "file:///etc/passwd").is_err());
        assert!(new_server("my docs", "https://example.com").is_err());
        assert!(new_server("", "https://example.com").is_err());
        assert!(new_server("-x", "https://example.com").is_err());
    }

    #[test]
    fn keys_go_where_they_are_not_shown() {
        let more = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
        let new = super::new_server(&Typed {
            name: "a".into(),
            target: "A=secret-1 'B=secret 2' run --x=y".into(),
            more: more(" C ", " secret-3 "),
            ..Typed::default()
        });
        let new = new.unwrap();
        assert_eq!(
            (new.command.as_deref(), &new.args[..]),
            (Some("run"), &["--x=y".to_owned()][..])
        );
        assert_eq!(
            (&*new.env["A"], &*new.env["B"], &*new.env["C"]),
            ("secret-1", "secret 2", "secret-3")
        );
        let shown = server_confirmation("a", &McpIntent::Add(Box::new(new)))
            .why
            .join("\n");
        assert!(
            shown.contains("It gets A, B, C") && !shown.contains("secret"),
            "{shown}"
        );

        let web = |target: &str, token: &str| {
            super::new_server(&Typed {
                name: "a".into(),
                target: target.into(),
                token: token.into(),
                more: more("X-Key", "k"),
            })
        };
        let new = web("https://a/mcp", " Bearer t ").unwrap();
        assert_eq!(new.token.as_deref(), Some("t"));
        assert_eq!(new.headers["X-Key"], "k");
        for local in [
            "http://localhost:1/x",
            "http://127.0.0.1/",
            "http://[::1]:3",
        ] {
            assert!(web(local, "t").is_ok(), "{local}");
        }
        for open in [
            "http://a/mcp",
            "http://localhost.evil/x",
            "http://127.0.0.1@evil/",
            "http://localhost:x@evil/",
            "http://localhost:1@evil/",
        ] {
            assert!(web(open, "").is_err(), "{open}");
        }
        let half = |name: &str, value: &str| {
            super::new_server(&Typed {
                name: "a".into(),
                target: "run".into(),
                more: more(name, value),
                ..Typed::default()
            })
        };
        assert!(half("A", "").is_err() && half("", "x").is_err() && half("", " ").is_ok());
    }

    #[test]
    fn a_sign_in_shows_its_page_and_its_result() {
        let mut servers = McpServers::default();
        servers.want("docs", McpIntent::SignIn).unwrap();
        assert!(
            servers.want("other", McpIntent::SignIn).is_none(),
            "one at a time"
        );
        said(&mut servers, json!({"progress": {"url": "file:///x"}}));
        assert!(matches!(servers.step, Some((_, McpStep::Busy(_)))));
        said(&mut servers, json!({"progress": {"url": "https://x/"}}));
        let page = McpStep::Browser("https://x/".into());
        assert_eq!(servers.step, Some(("docs".into(), page)));
        assert_eq!(sent(servers.cancel()), json!({"cancel": {}}));
        said(&mut servers, json!({"cancelled": {"name": "docs"}}));
        assert_eq!((&servers.step, &servers.note), (&None, &None));
        servers.want("docs", McpIntent::SignIn).unwrap();
        said(
            &mut servers,
            json!({"failed": {"name": "docs", "message": "no"}}),
        );
        assert!(servers.note.as_ref().unwrap().1.is_problem && servers.step.is_none());
        servers.want("docs", McpIntent::SignIn).unwrap();
        said(&mut servers, json!({"done": {"name": "docs"}}));
        assert_eq!(servers.note.unwrap().1.text, "Signed in to docs.");
    }

    #[test]
    fn a_session_at_work_is_named_after_a_change() {
        let session = |status: &str| -> SessionInfo {
            serde_json::from_value(json!({"id": status, "workspace": {"folder": "/a"},
                "status": status, "title": "Fix it", "createdAt": 1, "updatedAt": 1, "needsInput": false}))
            .unwrap()
        };
        let sessions = [session("working"), session("idle")];
        let mut servers = McpServers::default();
        servers.want("docs", McpIntent::Turn(false)).unwrap();
        assert_eq!(servers.still_without(&sessions), None);
        said(&mut servers, json!({"done": {"name": "docs"}}));
        let text = servers.still_without(&sessions).unwrap();
        assert!(text.starts_with("“Fix it” is at work."), "{text}");
        assert_eq!(servers.still_without(&sessions[1..]), None);
        // Pi takes a new sign-in without a restart.
        servers.want("docs", McpIntent::SignIn).unwrap();
        said(&mut servers, json!({"done": {"name": "docs"}}));
        assert_eq!(servers.still_without(&sessions), None);
    }

    #[test]
    fn the_buttons_fit_the_state() {
        let labels = |server: &McpServer| -> Vec<_> {
            server_actions(server).into_iter().map(|(l, _)| l).collect()
        };
        assert_eq!(
            labels(&server("needsSignIn")),
            ["Sign in", "Turn off", "Remove"]
        );
        assert_eq!(labels(&server("off")), ["Turn on", "Remove"]);
        let mut signed_in = server("connected");
        signed_in.signed_in = true;
        assert_eq!(labels(&signed_in), ["Sign out", "Turn off", "Remove"]);
        let mut theirs = server("unknown");
        theirs.from_project = true;
        assert!(labels(&theirs).is_empty());
        assert!(describe_server(&theirs).starts_with("From this project"));
    }
}
