//! `beamer-add-task` against a real `sync_server` on a scratch document.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use automerge::{AutoCommit, ReadDoc, ROOT};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(dir: &Path) -> (Server, String) {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let child = Command::new(env!("CARGO_BIN_EXE_sync_server"))
        .args(["--bind", &format!("127.0.0.1:{port}"), "--config-dir"])
        .arg(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Server(child);
    for _ in 0..200 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return (server, format!("ws://127.0.0.1:{port}"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("sync_server didn't start");
}

fn add(url: &str, request: &str) -> bool {
    let mut child = Command::new(env!("CARGO_BIN_EXE_beamer-add-task"))
        .args(["--url", url])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    child.wait().unwrap().success()
}

/// `root[id][key]` as text, or "" when any step is missing.
fn field(doc: &AutoCommit, root: &str, id: &str, key: &str) -> String {
    let get = || {
        let (_, root) = doc.get(ROOT, root).ok()??;
        let (_, entry) = doc.get(&root, id).ok()??;
        let (value, at) = doc.get(&entry, key).ok()??;
        value.to_str().map(str::to_string).or_else(|| value.to_bool().map(|b| b.to_string())).or_else(|| doc.text(&at).ok())
    };
    get().unwrap_or_default()
}

#[test]
fn a_task_arrives_with_its_note_and_is_only_added_once() {
    let dir = std::env::temp_dir().join(format!("beamer-add-task-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (_server, url) = start(&dir);

    assert!(add(&url, r#"{"id":"a-todo","title":"Order paper","date":"2026-12-28","note":"Order paper.\nThe heavy kind."}"#));
    assert!(add(&url, r#"{"id":"b-todo","title":"Ring the printer","note":""}"#));
    // The same job again, with other words: nothing changes.
    assert!(add(&url, r#"{"id":"a-todo","title":"Something else","note":"x"}"#));

    let bytes = std::fs::read(dir.join("sync").join("notes.automerge")).unwrap();
    let doc = AutoCommit::load(&bytes).unwrap();
    assert_eq!(field(&doc, "tasks", "a-todo", "text"), "Order paper");
    assert_eq!(field(&doc, "tasks", "a-todo", "status"), "accepted");
    assert_eq!(field(&doc, "tasks", "a-todo", "done"), "false");
    assert_eq!(field(&doc, "tasks", "a-todo", "note_id"), "a-todo");
    assert_eq!(field(&doc, "tasks", "a-todo", "due"), "2026-12-28");
    assert_eq!(field(&doc, "tasks", "a-todo", "due_all_day"), "true");
    assert_eq!(field(&doc, "notes", "a-todo", "body"), "Order paper.\nThe heavy kind.");
    assert_eq!(field(&doc, "notes", "a-todo", "archived"), "true");
    assert_eq!(field(&doc, "notes", "a-todo", "extract_state"), "skipped");
    // The second task didn't prune the first, and got a body from its title.
    assert_eq!(field(&doc, "tasks", "b-todo", "text"), "Ring the printer");
    assert_eq!(field(&doc, "notes", "b-todo", "body"), "Ring the printer");

    assert!(!add(&url, r#"{"id":"c","title":"  "}"#), "a title is required");
    assert!(!add(&url, r#"{"id":"c","title":"t","date":"tomorrow"}"#), "dates are YYYY-MM-DD");
    let _ = std::fs::remove_dir_all(&dir);
}
