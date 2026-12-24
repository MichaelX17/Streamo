//! Integración con XDG Desktop Portal (`org.freedesktop.portal.ScreenCast`) vía `ashpd`.
//!
//! Funciona tanto en Wayland como en X11 cuando `xdg-desktop-portal` está activo.

use ashpd::desktop::camera::Camera as PortalCamera;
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
    pub restore_token: Option<String>,
    pub session: PortalSession,
}

/// Abre una sesión ScreenCast en XDG Desktop Portal y devuelve el fd PipeWire + node_id
/// junto con el `restore_token` (persistido con `ExplicitlyRevoked`) si el portal lo devuelve.
pub(crate) fn open_screencast(
    is_window: bool,
    show_cursor: bool,
    restore_token: Option<&str>,
) -> Result<PortalStream, PortalError> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(OwnedFd, u32, Option<String>), PortalError>>(1);
    let (close_tx, close_rx) = mpsc::channel::<()>();
    let token_owned = restore_token.filter(|t| !t.is_empty()).map(str::to_string);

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
                let opts = SelectSourcesOptions::default()
                    .set_sources(source)
                    .set_cursor_mode(cursor)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::ExplicitlyRevoked)
                    .set_restore_token(token_owned.as_deref());
                proxy
                    .select_sources(&session, opts)
                    .await
                    .map_err(map_ashpd_err)?;

                let response = proxy
                    .start(&session, None, Default::default())
                    .await
                    .map_err(map_ashpd_err)?
                    .response()
                    .map_err(map_ashpd_err)?;

                let new_token = response.restore_token().map(str::to_string);
                let stream = response
                    .streams()
                    .first()
                    .ok_or_else(|| PortalError::Unavailable("el portal no devolvió ningún stream".into()))?;
                let node_id = stream.pipe_wire_node_id();
                log::info!(
                    "Portal ScreenCast abierto: is_window={is_window}, node_id={node_id}, has_restore_token={}",
                    new_token.is_some()
                );
                let pw_fd = proxy
                    .open_pipe_wire_remote(&session, Default::default())
                    .await
                    .map_err(map_ashpd_err)?;

                Ok((session, pw_fd, node_id, new_token))
            });

            match outcome {
                Ok((session, pw_fd, node_id, new_token)) => {
                    if ready_tx.send(Ok((pw_fd, node_id, new_token))).is_ok() {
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
        Ok(Ok((pw_fd, node_id, restore_token))) => Ok(PortalStream {
            pw_fd,
            node_id,
            restore_token,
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

/// Solicita acceso al XDG Camera Portal (`org.freedesktop.portal.Camera`) y devuelve
/// el descriptor `OwnedFd` del servidor PipeWire para capturar vídeo de cámara (BETA).
pub(crate) fn open_camera() -> Result<OwnedFd, PortalError> {
    let (tx, rx) = mpsc::sync_channel::<Result<OwnedFd, PortalError>>(1);
    let thread = std::thread::Builder::new()
        .name("streamo-cam-portal".into())
        .spawn(move || {
            let outcome = pollster::block_on(async move {
                let proxy = PortalCamera::new().await.map_err(map_ashpd_err)?;
                if !proxy.is_present().await.unwrap_or(false) {
                    return Err(PortalError::Unavailable("ninguna cámara detectada por el portal".into()));
                }
                proxy.request_access(Default::default()).await.map_err(map_ashpd_err)?;
                let fd = proxy.open_pipe_wire_remote(Default::default()).await.map_err(map_ashpd_err)?;
                Ok(fd)
            });
            let _ = tx.send(outcome);
        })
        .map_err(|e| PortalError::Unavailable(format!("no se pudo iniciar el hilo de Camera Portal: {e}")))?;
    let res = rx
        .recv()
        .unwrap_or_else(|_| Err(PortalError::Unavailable("el hilo de Camera Portal terminó sin respuesta".into())));
    let _ = thread.join();
    res
}
