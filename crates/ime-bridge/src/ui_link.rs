//! The bridge's end of the UI connection: a Unix socket the helper process
//! connects to, and the helper process itself.
//!
//! The bridge listens; `remozc-candidates <socket>` connects. An accept thread
//! keeps the newest connection. Sends happen on the main thread with a short
//! write timeout, so a stuck helper never stalls typing. A message sent while
//! no helper is connected is dropped: every key resends the full state.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ime_protocol::{FromUi, ToUi, read_frame, write_frame};

const WRITE_TIMEOUT: Duration = Duration::from_millis(50);

pub struct UiLink {
    socket_path: PathBuf,
    helper_path: Option<PathBuf>,
    stream: Arc<Mutex<Option<UnixStream>>>,
    helper: Mutex<Option<Child>>,
}

impl UiLink {
    /// Binds the socket (private to this user) and starts accepting. The
    /// helper is started on the first message that shows something.
    pub fn start(helper_path: Option<PathBuf>) -> io::Result<Self> {
        let socket_path = std::env::temp_dir().join(format!("remozc-ui-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;

        let stream: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));
        let slot = stream.clone();
        std::thread::Builder::new().name("ui-accept".into()).spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let _ = conn.set_write_timeout(Some(WRITE_TIMEOUT));
                if let Ok(reader) = conn.try_clone() {
                    std::thread::Builder::new()
                        .name("ui-read".into())
                        .spawn(move || drain_clicks(reader))
                        .ok();
                }
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(conn);
                }
            }
        })?;

        Ok(UiLink { socket_path, helper_path, stream, helper: Mutex::new(None) })
    }

    /// Sends `msg` to the helper, starting the helper first when `msg` shows
    /// something and no helper is running.
    pub fn send(&self, msg: &ToUi) {
        if !matches!(msg, ToUi::Hide) {
            self.ensure_helper();
        }
        let Ok(mut guard) = self.stream.lock() else { return };
        if let Some(conn) = guard.as_mut()
            && write_frame(conn, msg).is_err()
        {
            *guard = None;
        }
    }

    /// Starts the helper now, so the first candidate window does not wait for
    /// it to launch (GPUI start-up and shader compilation take a while).
    pub fn warm_up(&self) {
        self.ensure_helper();
    }

    fn ensure_helper(&self) {
        let Some(path) = &self.helper_path else { return };
        let Ok(mut helper) = self.helper.lock() else { return };
        let running = match helper.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        };
        if running {
            return;
        }
        *helper = Command::new(path)
            .arg(&self.socket_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }
}

impl Drop for UiLink {
    fn drop(&mut self) {
        if let Ok(mut helper) = self.helper.lock()
            && let Some(child) = helper.as_mut()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Reads the helper's frames and hands candidate clicks to the main thread,
/// where the active controller applies them.
fn drain_clicks(mut reader: UnixStream) {
    while let Ok(Some(FromUi::CandidateClicked { index })) = read_frame::<_, FromUi>(&mut reader) {
        crate::main_queue::run_on_main(move || crate::controller::candidate_clicked(index));
    }
}
