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
