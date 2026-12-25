//! Adds one accepted task, with the archived note it came from, to the shared
//! notes document. Vesey's speech hub runs it (from `~/.local/bin`) when a
//! voice capture is sent to Beamer.
//!
//! Reads one line of JSON on stdin, `{"id","title","date"?,"note"}`, and joins
//! `sync_server` as any other peer, so it never touches a file the server or a
//! running Beamer owns. The id names both entries, and nothing is written if
//! the task is already there, so a repeated job can't undo a tick.
//!
//! The note is required: `flush::prune_orphan_rows` drops a task without one.
//!
//! ```text
//! echo '{"id":"x","title":"Order paper","note":"..."}' | beamer-add-task [--url ws://127.0.0.1:8081]
//! beamer-add-task --check    # can we reach the server? writes nothing
//! ```

// Whole-module includes pull in items this binary never calls.
#![allow(dead_code)]

#[path = "../notes/doc_notes.rs"]
mod doc_notes;
#[path = "../notes/doc_tasks.rs"]
mod doc_tasks;
#[path = "../notes/model.rs"]
mod model;
#[path = "../notes/sync_doc/mod.rs"]
mod sync_doc;
#[path = "../notes/task.rs"]
mod task;

use std::time::Duration;

use anyhow::{bail, Context, Result};
use automerge::sync::{Message as SyncMessage, State as SyncState, SyncDoc as _};
use automerge::{AutoCommit, ChangeHash, ObjId, ReadDoc, ROOT};
use chrono::{Local, NaiveDate};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use model::{Note, NoteColor, NoteKind, NoteOrigin, StageState};
use sync_doc::{NOTES_KEY, TASKS_KEY};
use task::{Task, TaskKind, TaskStatus};

const DEFAULT_URL: &str = "ws://127.0.0.1:8081";
/// The hub gives up on us after 60 s.
const DEADLINE: Duration = Duration::from_secs(45);

#[derive(Deserialize)]
struct Request {
    id: String,
    title: String,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    note: String,
}

impl Request {
    fn check(&self) -> Result<()> {
        if self.id.trim().is_empty() || self.title.trim().is_empty() {
            bail!("a task needs an id and a title");
        }
        if let Some(date) = &self.date {
            NaiveDate::parse_from_str(date, "%Y-%m-%d")
                .with_context(|| format!("{date:?} isn't a date"))?;
        }
        Ok(())
    }

    fn note(&self, now: &str) -> Note {
        let text = match self.note.trim() {
            "" => self.title.trim(),
            text => text,
        };
        Note {
            id: self.id.clone(),
            created: now.to_string(),
            modified: now.to_string(),
            raw: text.to_string(),
            body: text.to_string(),
            // Never extract from it: the task it holds has already been decided.
            extract_state: StageState::Skipped,
            origin: NoteOrigin::Dictated,
            kind: NoteKind::Note,
            color: NoteColor::random(),
            archived: true,
        }
    }

    fn task(&self, now: &str) -> Task {
        let title = self.title.trim().to_string();
        Task {
            id: self.id.clone(),
            note_id: self.id.clone(),
            text: title.clone(),
            evidence: title,
            confidence: 1.0,
            status: TaskStatus::Accepted,
            done: false,
            completed: None,
            created: now.to_string(),
            decided: Some(now.to_string()),
            due: self.date.clone(),
            due_all_day: self.date.is_some(),
            due_phrase: None,
            kind: TaskKind::Todo,
        }
    }
}

struct Args {
    url: String,
    check: bool,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args> {
    let (mut url, mut check) = (None, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--url" => url = Some(args.next().context("--url needs a value")?),
            "--check" => check = true,
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok(Args { url: url.unwrap_or_else(configured_url), check })
}

/// The server this machine's Beamer syncs with, else loopback.
fn configured_url() -> String {
    let configured = dirs::config_dir()
        .map(|dir| dir.join("Beamer").join("config.toml"))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|config| Some(config.get("sync")?.get("url")?.as_str()?.trim().to_string()))
        .filter(|url| !url.is_empty());
    configured.unwrap_or_else(|| DEFAULT_URL.to_string())
}

fn root(doc: &AutoCommit, key: &str) -> Result<ObjId> {
    match doc.get(ROOT, key)? {
        Some((_, id)) => Ok(id),
        None => bail!("the shared document has no {key} map"),
    }
}

/// Writes the note and task. `false` if the task was there already.
fn insert(doc: &mut AutoCommit, request: &Request) -> Result<bool> {
    let tasks = root(doc, TASKS_KEY)?;
    if doc.get(&tasks, request.id.as_str())?.is_some() {
        return Ok(false);
    }
    let notes = root(doc, NOTES_KEY)?;
    let now = Local::now().to_rfc3339();
    doc_notes::put(doc, &notes, &request.note(&now))?;
    doc_tasks::put(doc, &tasks, &request.task(&now))?;
    Ok(true)
}

fn same_heads(theirs: Option<&[ChangeHash]>, ours: &[ChangeHash]) -> bool {
    theirs.is_some_and(|theirs| {
        theirs.len() == ours.len() && theirs.iter().all(|h| ours.contains(h))
    })
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Exchanges sync messages until the server and we hold the same changes. The
/// server saves before it answers, so matching heads mean ours are on disk.
async fn converge(socket: &mut Socket, doc: &mut AutoCommit, state: &mut SyncState) -> Result<()> {
    loop {
        if let Some(message) = doc.sync().generate_sync_message(state) {
            socket.send(WsMessage::Binary(message.encode().into())).await?;
        }
        if same_heads(state.their_heads.as_deref(), &doc.get_heads()) {
            return Ok(());
        }
        match socket.next().await {
            Some(Ok(WsMessage::Binary(bytes))) => {
                let message = SyncMessage::decode(&bytes).context("unreadable sync message")?;
                doc.sync().receive_sync_message(state, message)?;
            }
            Some(Ok(WsMessage::Close(_))) | None => bail!("the sync server closed the connection"),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e.into()),
        }
    }
}

/// Pulls the shared document, then adds `request`'s task to it, if given.
async fn add(url: &str, request: Option<&Request>) -> Result<()> {
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .with_context(|| format!("connecting to {url}"))?;
    let mut doc = sync_doc::new_document();
    let mut state = SyncState::new();
    converge(&mut socket, &mut doc, &mut state).await?;
    if let Some(request) = request {
        if insert(&mut doc, request)? {
            converge(&mut socket, &mut doc, &mut state).await?;
        }
    }
    let _ = socket.close(None).await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = parse_args(std::env::args().skip(1))?;
    let request = if args.check {
        None
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).context("reading the request")?;
        let request: Request = serde_json::from_str(&line).context("the request isn't readable")?;
        request.check()?;
        Some(request)
    };
    tokio::time::timeout(DEADLINE, add(&args.url, request.as_ref()))
        .await
        .context("the sync server didn't answer in time")??;
    if args.check {
        println!("reached {}", args.url);
    }
    Ok(())
}
