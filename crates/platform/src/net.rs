//! Utilidades de red y despertadores de sockets entre hilos.

use std::net::TcpStream;
use std::time::Duration;

#[cfg(unix)]
mod imp {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    /// Extremo que despierta al hilo que espera en [`WakeReceiver::wait_readable`].
    pub struct WakeSender(UnixStream);

    /// Extremo que espera junto a un `TcpStream` a que lleguen datos o un aviso.
    pub struct WakeReceiver(UnixStream);

    /// Crea un par despertador no bloqueante. Devuelve `None` si el sistema no
    /// puede abrir sockets locales (el llamador caerá al plazo de lectura).
    pub fn socket_waker() -> Option<(WakeSender, WakeReceiver)> {
        let (tx, rx) = UnixStream::pair().ok()?;
        tx.set_nonblocking(true).ok()?;
        rx.set_nonblocking(true).ok()?;
        Some((WakeSender(tx), WakeReceiver(rx)))
    }

    impl WakeSender {
        /// Despierta al receptor. No bloquea aunque el buffer ya tenga bytes pendientes.
        pub fn wake(&self) {
            let mut stream = &self.0;
            let _ = stream.write(&[1]);
        }
    }

    impl WakeReceiver {
        fn drain(&self) {
            let mut buf = [0u8; 64];
            let mut stream = &self.0;
            while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
        }

        /// Espera a que `sock` tenga datos (o se cierre), a que se llame a
        /// [`WakeSender::wake`] o a que pase `timeout`. Devuelve `true` sólo si
        /// hay algo que leer en `sock`.
        pub fn wait_readable(&self, sock: &TcpStream, timeout: Duration) -> bool {
            let mut fds = [
                libc::pollfd { fd: sock.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            // Redondeo hacia arriba al milisegundo para no volver antes de tiempo.
            let millis = timeout.as_millis().min((i32::MAX - 1) as u128) as libc::c_int + 1;
            // SAFETY: `fds` apunta a 2 entradas válidas de `libc::pollfd` que viven
            // durante toda la llamada, y los descriptores pertenecen a `sock` y `self.0`.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
            if fds[1].revents != 0 {
                self.drain();
            }
            ready > 0 && fds[0].revents != 0
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use std::net::TcpStream;
    use std::time::Duration;

    /// Extremo despertador (sin socket local en sistemas no Unix; el hilo usa el
    /// plazo de lectura del `TcpStream`).
    pub struct WakeSender;

    /// Extremo receptor (sin socket local en sistemas no Unix).
    pub struct WakeReceiver;

    pub fn socket_waker() -> Option<(WakeSender, WakeReceiver)> {
        None
    }

    impl WakeSender {
        pub fn wake(&self) {}
    }

    impl WakeReceiver {
        pub fn wait_readable(&self, _sock: &TcpStream, _timeout: Duration) -> bool {
            true
        }
    }
}

pub use imp::{WakeReceiver, WakeSender, socket_waker};

/// Comprueba de forma portátil si `sock` está listo para lectura usando `wake`
/// si existe; si `wake` es `None`, devuelve `true` para que `read()` use su
/// propio timeout.
pub fn wait_readable_or_timeout(sock: &TcpStream, wake: Option<&WakeReceiver>, timeout: Duration) -> bool {
    match wake {
        Some(rx) => rx.wait_readable(sock, timeout),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    #[cfg(unix)]
    fn waker_interrupts_wait_and_detects_socket_data() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        let (tx, rx) = socket_waker().expect("socket_waker en Unix");

        // Sin datos, vence el timeout rápido.
        assert!(!rx.wait_readable(&server, Duration::from_millis(10)));

        // El despertador devuelve `false` sin esperar el timeout largo.
        tx.wake();
        assert!(!rx.wait_readable(&server, Duration::from_secs(2)));

        // Con datos en el socket, devuelve `true`.
        client.write_all(b"ping").unwrap();
        assert!(rx.wait_readable(&server, Duration::from_secs(2)));
    }
}
