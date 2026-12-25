//! What the user can set and call in a session: the model, how much it
//! thinks, and slash commands.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub provider: String,
    pub id: String,
    pub name: String,
    /// `None` if Pi has not said.
    pub sees_pictures: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// Without the slash.
    pub name: String,
    pub description: String,
}

/// Each is `None` until Pi has told. The lists are Pi's own of this moment,
/// so they go when it stops.
#[derive(Debug, Clone, Default)]
pub struct Controls {
    pub model: Option<Model>,
    pub level: Option<String>,
    pub models: Option<Vec<Model>>,
    pub levels: Option<Vec<String>>,
    pub commands: Option<Vec<SlashCommand>>,
}

/// The commands of Pi's terminal. Pi does not run them for an app: it would
/// send them to the model.
const TERMINAL_COMMANDS: &[&str] = &[
    "settings",
    "model",
    "tree",
    "thinking",
    "scoped-models",
    "export",
    "import",
    "share",
    "bug",
    "copy",
    "name",
    "session",
    "changelog",
    "hotkeys",
    "fork",
    "clone",
    "trust",
    "login",
    "logout",
    "new",
    "compact",
    "resume",
    "reload",
    "quit",
];

impl Model {
    fn new(model: &Value) -> Option<Self> {
        let text = |key: &str| Some(model[key].as_str()?.to_owned());
        let id = text("id")?;
        // What Pi says when it has none.
        if id == "unknown" {
            return None;
        }
        let sees = |kinds: &Vec<Value>| kinds.iter().any(|k| k == "image");
        Some(Self {
            provider: text("provider")?,
            name: text("name").unwrap_or_else(|| id.clone()),
            sees_pictures: model["input"].as_array().map(sees),
            id,
        })
    }
}

impl Controls {
    /// Takes in a response that is no refusal, whoever asked.
    pub(crate) fn response(&mut self, command: &str, data: &Value) {
        let list = |key: &str| data[key].as_array().map(Vec::as_slice).unwrap_or_default();
        match command {
            "get_state" => {
                self.model = Model::new(&data["model"]);
                self.level(&data["thinkingLevel"]);
            }
            "set_model" => {
                self.model = Model::new(data);
                self.levels = None;
            }
            "get_available_models" => {
                self.models = Some(list("models").iter().filter_map(Model::new).collect());
            }
            "get_available_thinking_levels" => {
                let levels = list("levels").iter();
                self.levels = Some(levels.filter_map(|l| Some(l.as_str()?.into())).collect());
            }
            "get_commands" => {
                let commands = list("commands").iter().filter_map(|c| {
                    Some(SlashCommand {
                        name: c["name"].as_str()?.into(),
                        description: c["description"].as_str().unwrap_or_default().into(),
                    })
                });
                self.commands = Some(commands.collect());
            }
            _ => {}
        }
    }

    pub(crate) fn level(&mut self, level: &Value) {
        if let Some(level) = level.as_str() {
            self.level = Some(level.into());
        }
    }

    /// Pi has stopped. The next one keeps the session's model.
    pub(crate) fn stopped(&mut self) {
        self.models = None;
        self.levels = None;
        self.commands = None;
    }

    /// The command of Pi's terminal that a message begins with, if Pi has no
    /// other by that name.
    pub fn only_in_terminal<'a>(&self, message: &'a str) -> Option<&'a str> {
        let name = message.strip_prefix('/')?;
        let name = name
            .split_whitespace()
            .next()
            .filter(|n| name.starts_with(n))?;
        let known = self.commands.iter().flatten().any(|c| c.name == name);
        (TERMINAL_COMMANDS.contains(&name) && !known).then_some(name)
    }
}
