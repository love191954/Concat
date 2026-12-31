// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Live mode: the project the window has open, edited by a caller outside
//! the window (an MCP agent, a script, the assistant) with the same API
//! requests and reply types as any other project.
//!
//! The API server runs on its own thread; the editor lives on the event
//! loop. A project-scoped request is offered to [`handler`] first, which
//! hands it to the event loop with `slint::invoke_from_event_loop`, runs it
//! against the Studio's own session, publishes the result to the window and
//! sends the reply back. A request naming another folder answers `None`, so
//! the server keeps handling it as before.
//!
//! Every edit goes through `Studio::apply_remote`: one command or one batch
//! is one undo step, the same step Ctrl+Z takes back. Methods that are not
//! edits (exports, transcription, previews...) stay on the server's own API
//! for now; live mode answers them with a refusal that says so.

use std::sync::mpsc;
use std::time::Duration;

use concat_api::{ApiError, ErrorCode, Reply, Request, Response};
use concat_host::Session;

use crate::host::Shell;
use crate::studio::Studio;

/// How long a caller waits for the window to take a request before giving
/// up. Live requests are edits that finish on the event loop, never long
/// jobs.
const PATIENCE: Duration = Duration::from_secs(30);

/// The handler the API server is given (see [`crate::live`]).
pub fn handler() -> concat_api::LiveHandler {
    std::sync::Arc::new(handle)
}

/// Offers `request` to the window's open project. `None` when the window is
/// gone or has another project open, so the request goes on to the API.
fn handle(request: Request) -> Option<Response> {
    let path = requested_path(&request)?;
    let (answer, reply) = mpsc::channel();
    let sent = slint::invoke_from_event_loop(move || {
        let outcome = in_window(&request, &path);
        let _ = answer.send(outcome);
    });
    if sent.is_err() {
        return Some(error("the window is closing"));
    }
    match reply.recv_timeout(PATIENCE) {
        Ok(outcome) => outcome,
        Err(_) => Some(error("the window did not answer in time")),
    }
}

/// The project folder a request names, read from its JSON form (every
/// method that touches a project carries it in `path`).
fn requested_path(request: &Request) -> Option<String> {
    serde_json::to_value(request).ok().and_then(|value| {
        value
            .get("path")
            .and_then(serde_json::Value::as_str)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    })
}

fn error(message: &str) -> Response {
    Response::Error(ApiError::new(ErrorCode::Refused, message))
}

/// Whether two folder spellings name the same project: case, slashes and a
/// trailing separator do not matter on Windows.
fn same_project(open: &str, asked: &str) -> bool {
    let norm = |path: &str| {
        path.replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    norm(open) == norm(asked)
}

/// Runs `request` on the event loop against the window's open project, and
/// refreshes the window afterwards.
fn in_window(request: &Request, path: &str) -> Option<Response> {
    let mut out: Option<Response> = None;
    Shell::with(|shell, app| {
        let mut studio = shell.studio.borrow_mut();
        let belongs = studio
            .session
            .as_ref()
            .is_some_and(|session| same_project(session.path(), path));
        if !belongs {
            return;
        }
        let response = act(&mut studio, request);
        studio.publish(&app, &shell.models);
        out = Some(response);
    });
    out
}

/// What live mode can do to the project on screen today: read it, apply one
/// command or a batch as one undo step, undo and redo. Anything else is
/// refused with a sentence that says it is not live yet.
fn act(studio: &mut Studio, request: &Request) -> Response {
    if studio.session.is_none() {
        return error("no project is open in the window");
    }
    match request {
        Request::ProjectGet { .. } => view(studio.session.as_ref(), None),
        Request::EditApply { command, .. } => {
            if let concat_api::wire::Command::AutoSfx { style, max_count } = &**command {
                let style_word = style.as_deref().unwrap_or("standard");
                let Some(style) = concat_host::autosfx::Style::parse(style_word) else {
                    return Response::Error(ApiError::invalid(format!(
                        "Unknown SFX style: {style_word} (subtle, standard, energetic)"
                    )));
                };
                return match studio.auto_sfx(Some(style), max_count.map(|n| n as usize)) {
                    Ok(_) => view(studio.session.as_ref(), None),
                    Err(why) => Response::Error(ApiError::new(ErrorCode::Refused, why)),
                };
            }
            let converted = {
                let document = studio.committed();
                concat_api::wire::to_doc(document, command)
            };
            match converted {
                Err(why) => Response::Error(ApiError::invalid(why)),
                Ok(command) => match studio.apply_remote(command) {
                    Ok(created) => view(studio.session.as_ref(), created),
                    Err(why) => Response::Error(ApiError::new(ErrorCode::Refused, why)),
                },
            }
        }
        Request::EditUndo { .. } => {
            studio.undo();
            view(studio.session.as_ref(), None)
        }
        Request::EditRedo { .. } => {
            studio.redo();
            view(studio.session.as_ref(), None)
        }
        _ => Response::Error(ApiError::new(
            ErrorCode::Refused,
            "this method is not available in live mode yet",
        )),
    }
}

fn view(session: Option<&Session>, created: Option<concat_doc::AnyId>) -> Response {
    match session {
        Some(session) => Response::Result(Reply::View(Box::new(concat_api::live_view(
            session, created,
        )))),
        None => error("no project is open in the window"),
    }
}

#[cfg(test)]
mod tests {
    use super::same_project;

    #[test]
    fn folder_spellings_match_across_slashes_and_case() {
        assert!(same_project("D:\\Videos\\Demo", "d:/videos/demo/"));
        assert!(same_project("D:\\Videos\\Demo\\", "D:\\Videos\\Demo"));
        assert!(!same_project("D:\\Videos\\Demo", "D:\\Videos\\Other"));
    }
}
