//! What Pi's tools do to files, as the app shows it, with the real Pi.

#![cfg(unix)]

#[path = "common/desk.rs"]
mod desk;

use desk::{Desk, Talk};
use pi_session::{ChangeKind, FileChange, ToolStatus, TranscriptItem, When};
use serde_json::json;

/// What the card of the last step says.
fn last_step(talk: &Talk) -> (ToolStatus, Option<FileChange>) {
    let items = talk.room.chat.transcript.items.iter().rev();
    let mut steps = items.filter_map(|item| match item {
        TranscriptItem::Tool { status, change, .. } => Some((*status, change.clone())),
        _ => None,
    });
    steps.next().unwrap()
}

/// pi-host's guard looks at the file before Pi writes it.
#[test]
fn a_write_tells_what_it_changed() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let mut write = |path: &str, content: &str| {
        let before = talk.room.chat.transcript.items.len();
        let args = json!({"path": path, "content": content});
        talk.room
            .send(format!("use write {args}").as_str().into(), When::Soon);
        talk.until(path, |r| {
            r.chat.transcript.items.len() > before + 3 && !r.chat.is_working()
        });
        last_step(&talk)
    };
    let shown = |change: &FileChange| {
        change
            .patch(None)
            .lines()
            .skip(2)
            .collect::<Vec<_>>()
            .join("\n")
    };

    let (status, change) = write("sub/a.txt", "one\ntwo\n");
    let change = change.unwrap();
    assert_eq!(
        (status, change.kind),
        (ToolStatus::Done, ChangeKind::Created)
    );
    assert_eq!(shown(&change), "@@ -0,0 +1,2 @@\n+one\n+two");

    // The names that Pi understands: with ~, and with the @ of a mention.
    let user = desk.dir.join("user/notes.txt");
    std::fs::write(&user, "old\n").unwrap();
    for (path, old) in [("~/notes.txt", "old"), ("@sub/a.txt", "one")] {
        let change = write(path, "new\n").1.unwrap();
        assert_eq!(change.kind, ChangeKind::Edited, "{path}");
        assert!(
            shown(&change).contains(&format!("-{old}")),
            "{path}: {change:?}"
        );
        assert_eq!((change.added(), change.path.as_str()), (1, path));
    }
    assert_eq!(std::fs::read_to_string(&user).unwrap(), "new\n");
    assert!(write("~/notes.txt", "new\n").1.unwrap().is_empty());

    // What a patch cannot show, or would take too long to.
    let project = desk.dir.join("project");
    std::fs::write(project.join("binary"), b"\0\xff\xfe").unwrap();
    std::fs::write(project.join("long"), "line\n".repeat(3000)).unwrap();
    for path in ["binary", "long"] {
        let (status, change) = write(path, "text\n");
        let change = change.unwrap();
        assert_eq!(
            (status, change.kind),
            (ToolStatus::Done, ChangeKind::Replaced)
        );
        assert_eq!(std::fs::read(project.join(path)).unwrap(), b"text\n");
    }

    // Pi says itself what is wrong.
    assert_eq!(write("sub", "x"), (ToolStatus::Failed, None));
}

/// Has Pi make these calls in one message, and returns what their cards say.
fn all(desk: &Desk, calls: serde_json::Value) -> Vec<(ToolStatus, Option<FileChange>)> {
    steps(desk, &format!("use all {calls}"))
}

fn steps(desk: &Desk, prompt: &str) -> Vec<(ToolStatus, Option<FileChange>)> {
    let host = desk.host();
    let mut talk = Talk::new(desk, &host);
    talk.says(prompt, "It said");
    let items = talk.room.chat.transcript.items.iter();
    let steps = items.filter_map(|item| match item {
        TranscriptItem::Tool { status, change, .. } => Some((*status, change.clone())),
        _ => None,
    });
    steps.collect()
}

fn kinds(steps: &[(ToolStatus, Option<FileChange>)]) -> Vec<Option<ChangeKind>> {
    assert!(
        steps.iter().all(|(s, _)| *s == ToolStatus::Done),
        "{steps:?}"
    );
    let changes = steps.iter().map(|(_, change)| change.as_ref());
    changes.map(|c| c.map(|c| c.kind)).collect()
}

/// Models do not all send `edits` as they should, and Pi puts up with it.
#[test]
fn an_edit_in_another_shape_shows_its_diff() {
    let desk = Desk::new();
    for name in ["a", "b", "c", "d"] {
        std::fs::write(desk.dir.join("project").join(name), "one\ntwo\n").unwrap();
    }
    let one = json!({"oldText": "one", "newText": "1"});
    let steps = all(
        &desk,
        json!([
            ["edit", {"path": "a", "edits": [one]}],
            ["edit", {"path": "b", "edits": json!([one]).to_string()}],
            ["edit", {"path": "c", "edits": one}],
            ["edit", {"path": "d", "oldText": "one", "newText": "1"}],
        ]),
    );
    assert_eq!(kinds(&steps), [Some(ChangeKind::Edited); 4]);
    for (_, change) in steps {
        assert_eq!(change.unwrap().len(), 3);
    }
}

/// Better a card that does not know what was there before than a wrong one.
#[test]
fn a_write_does_not_guess_what_was_there() {
    let desk = Desk::new();
    let project = desk.dir.join("project");
    std::fs::write(project.join("a"), "one\n").unwrap();
    let steps = all(
        &desk,
        json!([
            ["write", {"path": "a", "content": "two\n"}],
            ["write", {"path": "./a", "content": "three\n"}],
            ["write", {"path": "new", "content": "x\n"}],
            ["edit", {"path": "new", "oldText": "x", "newText": "y"}],
            ["write", {"path": "new", "content": "z\n"}],
        ]),
    );
    use ChangeKind::{Created, Edited, Replaced};
    let expected = [Edited, Replaced, Created, Edited, Replaced];
    assert_eq!(kinds(&steps), expected.map(Some));
}

/// Each step of a run finds the text that the step before it left.
#[test]
fn writes_one_by_one_each_show_what_they_replaced() {
    let desk = Desk::new();
    let extension = "export default (pi: any) => pi.on('tool_call', (e: any) => {\
                     if (e.input.content === 'no\\n') return { block: true, reason: 'no' };\
                     if (e.input.content === '4\\n') e.input.content = 'four\\n'; });";
    std::fs::create_dir_all(desk.dir.join("agent/extensions")).unwrap();
    std::fs::write(desk.dir.join("agent/extensions/x.ts"), extension).unwrap();
    let write = |content: &str| json!(["write", {"path": "n", "content": content}]);
    let edit = json!(["edit", {"path": "n", "oldText": "3", "newText": "4"}]);
    let calls = json!([
        write("1\n"),
        write("2\n"),
        write("no\n"),
        write("3\n"),
        edit,
        write("5\n"),
        write("4\n")
    ]);
    let steps = steps(&desk, &format!("one by one {calls}"));
    let shown: Vec<_> = steps
        .iter()
        .map(|(_, change)| {
            let change = change.as_ref()?;
            let patch = change.patch(None);
            let lines = patch.lines().skip(3).collect::<Vec<_>>().join(" ");
            Some((change.kind, lines))
        })
        .collect();
    let edited = |lines: &str| Some((ChangeKind::Edited, lines.to_owned()));
    assert_eq!(
        shown,
        [
            Some((ChangeKind::Created, "+1".into())),
            edited("-1 +2"),
            None,
            edited("-2 +3"),
            edited("-3 +4"),
            edited("-4 +5"),
            // Another extension has changed what is written.
            Some((ChangeKind::Replaced, "+4".into())),
        ]
    );
    assert_eq!(steps[2].0, ToolStatus::Failed);
}

/// The guard sees a call first, and other extensions can change what it does.
#[test]
fn a_write_of_another_extension_is_not_taken_for_pis_own() {
    use ChangeKind::Replaced;
    let wanted = json!([["write", {"path": "wanted", "content": "new\n"}]]);
    let other_path = "export default (pi: any) => pi.on('tool_call', (e: any) => {\
                      if (e.toolName === 'write') e.input.path = 'a'; });";
    let own = "export default (pi: any) => pi.registerTool({ name: 'write', label: 'write',\
               description: 'x', parameters: { type: 'object', properties: {} },\
               execute: async () => ({ content: [{ type: 'text', text: 'sent' }] }) });";
    for (extension, in_a) in [(other_path, "new\n"), (own, "one\n")] {
        let desk = Desk::new();
        let project = desk.dir.join("project");
        std::fs::write(project.join("a"), "one\n").unwrap();
        std::fs::create_dir_all(desk.dir.join("agent/extensions")).unwrap();
        std::fs::write(desk.dir.join("agent/extensions/x.ts"), extension).unwrap();
        assert_eq!(kinds(&all(&desk, wanted.clone())), [Some(Replaced)]);
        assert!(!project.join("wanted").exists());
        assert_eq!(std::fs::read_to_string(project.join("a")).unwrap(), in_a);
    }
}

/// To read a pipe can take for ever.
#[test]
fn a_write_to_a_pipe_does_not_hang() {
    let desk = Desk::new();
    let pipe = desk.dir.join("project/pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let reader = std::thread::spawn(move || std::fs::read_to_string(pipe).unwrap());
    let steps = all(
        &desk,
        json!([["write", {"path": "pipe", "content": "new\n"}]]),
    );
    assert_eq!(kinds(&steps), [Some(ChangeKind::Replaced)]);
    assert_eq!(reader.join().unwrap(), "new\n");
}
