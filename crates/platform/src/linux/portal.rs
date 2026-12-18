//! Integración con XDG Desktop Portal (`org.freedesktop.portal.ScreenCast`) vía `ashpd`.
//!
//! Funciona tanto en Wayland como en X11 cuando `xdg-desktop-portal` está activo.

use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError};
use std::os::fd::OwnedFd;
use std::sync::mpsc;
use std::thread::JoinHandle;

#[derive(Debug)]
pub(crate) enum PortalError {
    UserCancelled,
    Unavailable(String),
}

pub(crate) struct PortalSession {
    close_tx: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        self.close_tx.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) struct PortalStream {
    pub pw_fd: OwnedFd,
    pub node_id: u32,
    pub session: PortalSession,
}

/// Abre una sesión ScreenCast en XDG Desktop Portal y devuelve el fd PipeWire + node_id.
pub(crate) fn open_screencast(is_window: bool, show_cursor: bool) -> Result<PortalStream, PortalError> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(OwnedFd, u32), PortalError>>(1);
    let (close_tx, close_rx) = mpsc::channel::<()>();

    let thread = std::thread::Builder::new()
        .name("streamo-portal".into())
        .spawn(move || {
            let outcome = pollster::block_on(async move {
                let proxy = Screencast::new().await.map_err(map_ashpd_err)?;
                let session = proxy
                    .create_session(Default::default())
                    .await
                    .map_err(map_ashpd_err)?;
                let source = ashpd::enumflags2::BitFlags::from(if is_window {
                    SourceType::Window
                } else {
                    SourceType::Monitor
                });
                let cursor = if show_cursor { CursorMode::Embedded } else { CursorMode::Hidden };
                proxy
                    .select_sources(
                        &session,
                        SelectSourcesOptions::default()
                            .set_sources(source)
                            .set_cursor_mode(cursor)
                            .set_multiple(false)
                            .set_persist_mode(PersistMode::DoNot),
                    )
                    .await
                    .map_err(map_ashpd_err)?;

                let response = proxy
                    .start(&session, None, Default::default())
                    .await
                    .map_err(map_ashpd_err)?
                    .response()
                    .map_err(map_ashpd_err)?;

                let stream = response
                    .streams()
                    .first()
                    .ok_or_else(|| PortalError::Unavailable("el portal no devolvió ningún stream".into()))?;
                let node_id = stream.pipe_wire_node_id();
                let pw_fd = proxy
                    .open_pipe_wire_remote(&session, Default::default())
                    .await
                    .map_err(map_ashpd_err)?;

                Ok((session, pw_fd, node_id))
            });

            match outcome {
                Ok((session, pw_fd, node_id)) => {
                    if ready_tx.send(Ok((pw_fd, node_id))).is_ok() {
                        // Mantener viva la sesión del portal hasta que se suelte `PortalSession`.
                        let _ = close_rx.recv();
                    }
                    let _ = pollster::block_on(session.close());
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            }
        })
        .map_err(|e| PortalError::Unavailable(format!("no se pudo iniciar el hilo del portal: {e}")))?;

    match ready_rx.recv() {
        Ok(Ok((pw_fd, node_id))) => Ok(PortalStream {
            pw_fd,
            node_id,
            session: PortalSession { close_tx: Some(close_tx), thread: Some(thread) },
        }),
        Ok(Err(err)) => {
            let _ = thread.join();
            Err(err)
        }
        Err(_) => {
            let _ = thread.join();
            Err(PortalError::Unavailable("el hilo del portal terminó sin respuesta".into()))
        }
    }
}

fn map_ashpd_err(err: ashpd::Error) -> PortalError {
    match err {
        ashpd::Error::Response(ResponseError::Cancelled) => PortalError::UserCancelled,
        other => PortalError::Unavailable(other.to_string()),
    }
}
