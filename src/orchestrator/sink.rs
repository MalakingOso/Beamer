//! Last step of a dictation: send the finished transcript to injection or a
//! sticky note.
//!
//! `deliver` is the single place the inject-vs-note decision is made; every
//! finished transcript funnels through it.

use dioxus::prelude::*;

use super::notify::{clipboard_only_fallback, show_notification};
use crate::config::Config;
use crate::hotkey::CaptureMode;
use crate::injection;
use crate::notes::pipeline::PipelineRequest;
use crate::notes::task_store::TaskStore;
use crate::notes::{NoteColor, NoteOrigin, NoteStore};
use crate::ui::history::TranscriptionHistory;
use crate::ui::status_log::{log_status, LogLevel, StatusLog};

/// Whether a transcript is worth persisting. A recording that produced only
/// silence should not leave an empty sticky note on the desktop.
pub(super) fn should_create_note(text: &str) -> bool {
    !text.trim().is_empty()
}

/// Log a finished transcript as a Done-list line. Flushes immediately, like
/// `do_note_capture`: the audio is already gone. No model pass is requested;
/// an accomplishment is the user's own words, never extracted from.
pub(super) fn do_done_capture(
    text: &str,
    notes: &mut Signal<NoteStore>,
    tasks: &mut Signal<TaskStore>,
    status_log: &mut Signal<StatusLog>,
) -> Option<String> {
    if !should_create_note(text) {
        log_status(status_log, LogLevel::Info, "Nothing captured — nothing logged");
        return None;
    }
    let id = notes.write().log_accomplishment(text)?;
    crate::notes::flush_stores(&mut notes.write(), &mut tasks.write());
    log_status(status_log, LogLevel::Info, format!("Logged to Done ({} chars)", text.trim().len()));
    Some(id)
}

/// Whether this mode's transcript goes to the injection chain.
pub(super) fn sink_injects(mode: CaptureMode) -> bool {
    matches!(mode, CaptureMode::Inject)
}

/// Create a sticky note from a finished transcript. Returns the new note's id,
/// or `None` when there was nothing worth keeping.
///
/// Flushes via `flush_stores` immediately — not `flush_if_dirty`, which only
/// writes the derived `notes.json` export — so a crash can't lose a note whose
/// audio is already gone.
pub(super) async fn do_note_capture(
    text: &str,
    notes: &mut Signal<NoteStore>,
    tasks: &mut Signal<TaskStore>,
    config: &Signal<Config>,
    status_log: &mut Signal<StatusLog>,
    note_passes: Coroutine<PipelineRequest>,
) -> Option<String> {
    if !should_create_note(text) {
        log_status(status_log, LogLevel::Info, "Nothing captured — no note created");
        return None;
    }

    // The configured default color, honoring "random" (the default) and any
    // explicit color; a bad value falls back to purple in `from_config_name`.
    let color = NoteColor::from_config_name(&config.peek().notes.default_color);
    let id = notes
        .write()
        .create(text.to_string(), color, NoteOrigin::Dictated);
    crate::notes::flush::flush_stores_async(*notes, *tasks, false).await;

    log_status(
        status_log,
        LogLevel::Info,
        format!("Note created ({} chars)", text.trim().len()),
    );

    // Request model passes only after the flush, so no downstream failure can
    // cost the user words. This is the only site that triggers a pass, and it
    // is reachable only from dictation — typed notes are never rewritten unasked.
    note_passes.send(PipelineRequest::new(&id));

    Some(id)
}

/// Write a finished transcript as an idea file in the Vesey library's
/// `inbox/`. The audio is already gone, so a failed write must not lose the
/// words: it is reported (status log + notification) and the transcript
/// lands on a sticky note instead.
pub(super) async fn do_idea_capture(
    text: &str,
    notes: &mut Signal<NoteStore>,
    tasks: &mut Signal<TaskStore>,
    config: &Signal<Config>,
    status_log: &mut Signal<StatusLog>,
    note_passes: Coroutine<PipelineRequest>,
) {
    if !should_create_note(text) {
        log_status(status_log, LogLevel::Info, "Nothing captured — no idea written");
        return;
    }
    match crate::vesey::write_idea(text) {
        Ok(path) => {
            log_status(
                status_log,
                LogLevel::Info,
                format!("Idea saved to Vesey inbox ({} chars)", text.trim().len()),
            );
            tracing::info!("idea written to {}", path.display());
        }
        Err(e) => {
            tracing::error!("writing Vesey idea failed: {e:#}");
            log_status(
                status_log,
                LogLevel::Error,
                format!("Couldn't save idea to Vesey inbox: {e} — saved as a note instead"),
            );
            show_notification(
                "Beamer",
                "Couldn't save the idea to Vesey — saved as a sticky note instead.",
            );
            do_note_capture(text, notes, tasks, config, status_log, note_passes).await;
        }
    }
}

/// Route one finished transcript to the sink its capture mode selects.
#[allow(clippy::too_many_arguments)]
pub(super) async fn deliver(
    text: &str,
    capture_mode: CaptureMode,
    backends: &[String],
    paste_shortcut: &str,
    last_injection: &mut Signal<String>,
    history: &mut Signal<TranscriptionHistory>,
    status_log: &mut Signal<StatusLog>,
    notes: &mut Signal<NoteStore>,
    tasks: &mut Signal<TaskStore>,
    config: &Signal<Config>,
    note_passes: Coroutine<PipelineRequest>,
) {
    if capture_mode == CaptureMode::Done {
        do_done_capture(text, notes, tasks, status_log);
    } else if capture_mode == CaptureMode::Idea {
        do_idea_capture(text, notes, tasks, config, status_log, note_passes).await;
    } else if sink_injects(capture_mode) {
        do_injection(text, backends, paste_shortcut, last_injection, history, status_log).await;
    } else if let Some(id) =
        do_note_capture(text, notes, tasks, config, status_log, note_passes).await
    {
        // Window opening/placement belongs to the `ui::sticky_windows` reconciler.
        tracing::info!("note {} created", id);
    }
}

/// Inject transcribed text into the focused window using the configured fallback chain.
async fn do_injection(
    text: &str,
    backends: &[String],
    paste_shortcut: &str,
    last_injection: &mut Signal<String>,
    history: &mut Signal<TranscriptionHistory>,
    status_log: &mut Signal<StatusLog>,
) {
    // A blank transcript injects nothing: running it through the chain would
    // log a success for zero output, and the clipboard fallback would wipe
    // the user's clipboard with an empty string.
    if text.trim().is_empty() {
        tracing::info!("Blank transcript: nothing to inject");
        log_status(status_log, LogLevel::Info, "Blank transcript: nothing injected".to_string());
        last_injection.set("Blank transcript: nothing injected".to_string());
        return;
    }
    match injection::inject_text(text, backends, paste_shortcut).await {
        Ok(result) => {
            let status = format!("{}: {}", result.method, result.target_info);
            tracing::info!("Injected via {}", status);
            log_status(status_log, LogLevel::Info, format!("Injected via {}", status));
            last_injection.set(status);
        }
        Err(e) => {
            tracing::error!("Injection failed: {}, trying clipboard-only fallback", e);
            match clipboard_only_fallback(text).await {
                Ok(()) => {
                    let msg = "Copied to clipboard — press Ctrl+V to paste";
                    tracing::info!("{}", msg);
                    log_status(status_log, LogLevel::Info, msg.to_string());
                    last_injection.set(msg.to_string());
                    show_notification("Beamer", msg);
                }
                Err(cb_err) => {
                    tracing::error!("Clipboard fallback also failed: {}", cb_err);
                    log_status(status_log, LogLevel::Error, format!("Injection failed: {}", e));
                    last_injection.set(format!("Failed: {}", e));
                }
            }
        }
    }

    let snapshot = history.write().append_in_memory(text.to_string());
    let _ = tokio::task::spawn_blocking(move || {
        if let Err(e) = snapshot.save() {
            tracing::error!("Failed to save transcription history: {}", e);
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_transcripts_do_not_create_notes() {
        assert!(!should_create_note(""));
        assert!(!should_create_note("   "));
        assert!(!should_create_note("\n\t "));
        assert!(
            should_create_note("call the vet"),
            "real speech must always produce a note"
        );
    }
}
